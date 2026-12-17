//! Webhooks (E12.1, E12.2): management, permissions, selection, delivery with signatures, retries, redelivery.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use cove_store::ids::{DeliveryId, RepoId};

use super::repos::{Fixture, token, user};
use crate::actor::Actor;
use crate::code_write::{self, CommitFiles, CommitOutcome, ExpectedFile, FileData, FileOp};
use crate::feed::{self, ReadFeed};
use crate::hooks::{
    self, BoxFuture, ContentType, CreateHook, DeliveryState, HookTarget, UpdateHook, WebhookError,
    WebhookRequest, WebhookResponse, WebhookSender, signature,
};
use crate::issues::{self, CreateIssue};
use crate::jobs::{self, JobQuery};
use crate::repos::{RepoRef, Visibility};
use crate::{Error, PageRequest};

/// A sender that records the requests and answers from a script (200 when it is empty).
#[derive(Default)]
struct Fake {
    sent: Mutex<Vec<WebhookRequest>>,
    script: Mutex<VecDeque<Result<WebhookResponse, WebhookError>>>,
}

impl Fake {
    fn answer(&self, status: u16) {
        self.script.lock().unwrap().push_back(Ok(WebhookResponse {
            status,
            headers: vec![("X-Test".into(), "yes".into())],
            body: format!("status {status}"),
        }));
    }
    fn fail(&self, error: WebhookError) {
        self.script.lock().unwrap().push_back(Err(error));
    }
    fn sent(&self) -> Vec<WebhookRequest> {
        self.sent.lock().unwrap().clone()
    }
}

impl WebhookSender for Fake {
    fn send(&self, request: WebhookRequest) -> BoxFuture<'_, Result<WebhookResponse, WebhookError>> {
        self.sent.lock().unwrap().push(request);
        let next = self.script.lock().unwrap().pop_front();
        Box::pin(async move {
            next.unwrap_or(Ok(WebhookResponse {
                status: 200,
                headers: Vec::new(),
                body: "ok".into(),
            }))
        })
    }
    fn check_url(&self, url: &url::Url) -> Result<(), String> {
        match url.host_str() {
            Some("10.0.0.1") => Err("private".into()),
            _ => Ok(()),
        }
    }
}

async fn setup() -> (Fixture, Arc<Fake>, RepoId) {
    let fake = Arc::new(Fake::default());
    let f = Fixture::with_sender(fake.clone()).await;
    let repo = f.create(f.alice, "app", Visibility::Private).await.id;
    (f, fake, repo)
}

fn hook(repo: RepoId, events: &[&str]) -> CreateHook {
    CreateHook {
        target: HookTarget::Repository(repo.into()),
        name: Some("ci".into()),
        url: "https://ci.example.org/hook".into(),
        content_type: None,
        secret: Some("s3cret".into()),
        authorization_header: Some("Bearer t0ken".into()),
        events: events.iter().map(|s| (*s).to_owned()).collect(),
        branch_filter: None,
        active: None,
        format: None,
    }
}

async fn commit(f: &Fixture, repo: RepoId, branch: &str, create: bool, text: &str) {
    match code_write::commit_files(
        f.ctx(),
        &Actor::System,
        CommitFiles {
            repo: RepoRef::Id(repo),
            branch: branch.to_owned(),
            create_branch: create,
            start: None,
            expected_tip: None,
            files: vec![FileOp::Write {
                path: "a.txt".into(),
                content: FileData::Text(text.to_owned()),
                mode: None,
                expect: ExpectedFile::Any,
            }],
            message: text.to_owned(),
            signoff: false,
            allow_empty: false,
        },
    )
    .await
    .unwrap()
    {
        CommitOutcome::Committed(_) => {}
        other => panic!("{other:?}"),
    }
}

/// Runs the dispatch job of every feed entry.
async fn dispatch_all(f: &Fixture) {
    let admin = user(f.admin, true);
    let batch = feed::list_events(f.ctx(), &admin, ReadFeed::default())
        .await
        .unwrap();
    for item in batch.items {
        hooks::run_dispatch_job(f.ctx(), &format!("{{\"seq\":{}}}", item.seq))
            .await
            .unwrap();
    }
}

async fn deliveries(f: &Fixture, repo: RepoId, hook: cove_store::ids::WebhookId) -> Vec<hooks::Delivery> {
    hooks::list_deliveries(
        f.ctx(),
        &user(f.alice, false),
        HookTarget::Repository(repo.into()),
        hook,
        PageRequest::default(),
    )
    .await
    .unwrap()
    .items
}

async fn deliver(f: &Fixture, id: DeliveryId, last: bool) -> Result<(), hooks::JobFailure> {
    hooks::run_deliver_job(f.ctx(), &format!("{{\"delivery\":{}}}", id.get()), last).await
}

#[tokio::test]
async fn hooks_are_managed_by_repository_admins_and_hide_their_secrets() {
    let (f, _fake, repo) = setup().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let created = hooks::create_hook(f.ctx(), &alice, hook(repo, &["push", "issues"]))
        .await
        .unwrap();
    assert!(created.has_secret && created.has_authorization_header && created.active);
    assert_eq!(
        created.events.len(),
        6,
        "the group issues is expanded: {:?}",
        created.events
    );
    let json = serde_json::to_string(&created).unwrap();
    assert!(!json.contains("s3cret") && !json.contains("t0ken"));

    let target = || HookTarget::Repository(repo.into());
    assert_eq!(
        hooks::get_hook(f.ctx(), &bob, target(), created.id)
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        hooks::create_hook(f.ctx(), &bob, hook(repo, &["push"]))
            .await
            .unwrap_err(),
        Error::NotFound
    );
    let read_only = token(f.alice, false, "read:repository", None, false);
    assert!(
        hooks::get_hook(f.ctx(), &read_only, target(), created.id)
            .await
            .is_ok()
    );
    assert_eq!(
        hooks::create_hook(f.ctx(), &read_only, hook(repo, &["push"]))
            .await
            .unwrap_err(),
        Error::Forbidden
    );

    let updated = hooks::update_hook(
        f.ctx(),
        &alice,
        UpdateHook {
            target: target(),
            hook: created.id,
            name: None,
            url: None,
            content_type: Some(ContentType::Form),
            secret: Some(String::new()),
            authorization_header: None,
            events: Some(vec!["*".into()]),
            branch_filter: Some("release/*".into()),
            active: Some(false),
            format: None,
        },
    )
    .await
    .unwrap();
    assert!(!updated.has_secret && updated.has_authorization_header && !updated.active);
    assert_eq!(
        (updated.events, updated.branch_filter.as_str()),
        (vec!["*".to_owned()], "release/*")
    );
    assert_eq!(updated.content_type, ContentType::Form);

    let listed = hooks::list_hooks(f.ctx(), &alice, target(), PageRequest::default())
        .await
        .unwrap();
    assert_eq!(listed.items.len(), 1);
    hooks::delete_hook(f.ctx(), &alice, target(), created.id)
        .await
        .unwrap();
    assert_eq!(
        hooks::get_hook(f.ctx(), &alice, target(), created.id)
            .await
            .unwrap_err(),
        Error::NotFound
    );
}

#[tokio::test]
async fn inputs_are_validated_and_private_addresses_can_be_refused_up_front() {
    let (f, _fake, repo) = setup().await;
    let alice = user(f.alice, false);
    for url in [
        "",
        "ftp://x.example/",
        "not a url",
        "https://user:pw@x.example/",
        "https://10.0.0.1/hook",
    ] {
        let result = hooks::create_hook(
            f.ctx(),
            &alice,
            CreateHook {
                url: url.into(),
                ..hook(repo, &["push"])
            },
        )
        .await;
        assert!(matches!(result, Err(Error::Invalid { .. })), "{url}: {result:?}");
    }
    let unknown = hooks::create_hook(f.ctx(), &alice, hook(repo, &["push", "nope"])).await;
    assert!(matches!(unknown, Err(Error::Invalid { .. })));
}

#[tokio::test]
async fn organization_and_instance_hooks_have_their_own_permissions() {
    let (f, _fake, repo) = setup().await;
    let alice = user(f.alice, false);
    let admin = user(f.admin, true);
    let input = || CreateHook {
        target: HookTarget::System,
        ..hook(repo, &["push"])
    };
    assert_eq!(
        hooks::create_hook(f.ctx(), &alice, input()).await.unwrap_err(),
        Error::Forbidden
    );
    let made = hooks::create_hook(f.ctx(), &admin, input()).await.unwrap();
    assert_eq!(made.scope, hooks::HookScopeKind::System);
    assert!(
        hooks::get_hook(f.ctx(), &admin, HookTarget::System, made.id)
            .await
            .is_ok()
    );
    // A repository hook cannot be reached through the instance scope and the reverse.
    assert_eq!(
        hooks::get_hook(f.ctx(), &alice, HookTarget::Repository(repo.into()), made.id)
            .await
            .unwrap_err(),
        Error::NotFound
    );
}

#[tokio::test]
async fn a_push_is_delivered_signed_in_giteas_format() {
    let (f, fake, repo) = setup().await;
    let alice = user(f.alice, false);
    let made = hooks::create_hook(f.ctx(), &alice, hook(repo, &["push"]))
        .await
        .unwrap();
    commit(&f, repo, "main", true, "first commit").await;

    let queued = jobs::list_jobs(
        f.ctx(),
        &user(f.admin, true),
        JobQuery {
            name: Some("hooks.dispatch".into()),
            ..Default::default()
        },
        PageRequest::default(),
    )
    .await
    .unwrap();
    assert!(
        !queued.items.is_empty(),
        "a push queues a dispatch job in its own transaction"
    );
    dispatch_all(&f).await;
    dispatch_all(&f).await; // a repeated dispatch makes no second delivery

    let list = deliveries(&f, repo, made.id).await;
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(
        (list[0].event.as_str(), list[0].state),
        ("push", DeliveryState::Pending)
    );
    deliver(&f, list[0].id, false).await.unwrap();

    let sent = fake.sent();
    assert_eq!(sent.len(), 1);
    let request = &sent[0];
    let header = |name: &str| {
        request
            .headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    };
    assert_eq!(header("X-Gitea-Event").as_deref(), Some("push"));
    assert_eq!(header("X-GitHub-Event").as_deref(), Some("push"));
    assert_eq!(header("X-Gogs-Event").as_deref(), Some("push"));
    assert_eq!(header("X-Gitea-Event-Type").as_deref(), Some("push"));
    assert_eq!(header("Content-Type").as_deref(), Some("application/json"));
    assert_eq!(header("Authorization").as_deref(), Some("Bearer t0ken"));
    assert_eq!(header("X-Gitea-Delivery"), Some(list[0].uuid.clone()));
    assert_eq!(
        header("X-Gitea-Hook-Installation-Target-Type").as_deref(),
        Some("repository")
    );
    let expected = signature::sha256_hex("s3cret", &request.body);
    assert_eq!(header("X-Gitea-Signature").as_deref(), Some(expected.as_str()));
    assert_eq!(header("X-Hub-Signature-256"), Some(format!("sha256={expected}")));
    assert_eq!(
        header("X-Hub-Signature"),
        Some(format!("sha1={}", signature::sha1_hex("s3cret", &request.body)))
    );

    let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(body["ref"], "refs/heads/main");
    assert_eq!(
        body["commits"][0]["message"].as_str().unwrap().trim_end(),
        "first commit"
    );
    assert_eq!(body["total_commits"], 1);
    assert_eq!(body["repository"]["full_name"], "alice/app");
    assert_eq!(body["sender"]["login"], "system");

    let done = hooks::get_delivery(
        f.ctx(),
        &alice,
        HookTarget::Repository(repo.into()),
        made.id,
        list[0].id,
    )
    .await
    .unwrap();
    assert_eq!(
        (done.state, done.attempts, done.response_status),
        (DeliveryState::Succeeded, 1, Some(200))
    );
    assert_eq!(
        done.request_headers.as_ref().unwrap()["Authorization"],
        "******",
        "the header value is masked"
    );
    assert_eq!(done.response_body, "ok");
}

#[tokio::test]
async fn a_failed_attempt_is_retried_and_the_last_one_gives_up() {
    let (f, fake, repo) = setup().await;
    let alice = user(f.alice, false);
    let made = hooks::create_hook(f.ctx(), &alice, hook(repo, &["push"]))
        .await
        .unwrap();
    commit(&f, repo, "main", true, "x").await;
    dispatch_all(&f).await;
    let id = deliveries(&f, repo, made.id).await[0].id;

    fake.answer(503);
    let failure = deliver(&f, id, false).await.unwrap_err();
    assert!(failure.retryable);
    let after = hooks::get_delivery(f.ctx(), &alice, HookTarget::Repository(repo.into()), made.id, id)
        .await
        .unwrap();
    assert_eq!(
        (after.state, after.attempts, after.response_status),
        (DeliveryState::Pending, 1, Some(503))
    );
    assert!(!after.error.is_empty());

    fake.fail(WebhookError::temporary("connection refused"));
    assert!(deliver(&f, id, false).await.unwrap_err().retryable);
    fake.answer(500);
    let last = deliver(&f, id, true).await.unwrap_err();
    assert!(!last.retryable, "no attempt is left");
    let failed = hooks::get_delivery(f.ctx(), &alice, HookTarget::Repository(repo.into()), made.id, id)
        .await
        .unwrap();
    assert_eq!((failed.state, failed.attempts), (DeliveryState::Failed, 3));
    // A finished delivery is not sent again by a late job.
    deliver(&f, id, false).await.unwrap();
    assert_eq!(fake.sent().len(), 3);

    // Redelivery makes a new delivery; this one succeeds.
    let again = hooks::redeliver(f.ctx(), &alice, HookTarget::Repository(repo.into()), made.id, id)
        .await
        .unwrap();
    assert_eq!(
        (again.redelivery_of, again.state, again.payload.clone()),
        (Some(id), DeliveryState::Pending, failed.payload)
    );
    deliver(&f, again.id, false).await.unwrap();
    assert_eq!(fake.sent().len(), 4);
}

#[tokio::test]
async fn permanent_failures_do_not_retry() {
    let (f, fake, repo) = setup().await;
    let alice = user(f.alice, false);
    let made = hooks::create_hook(f.ctx(), &alice, hook(repo, &["push"]))
        .await
        .unwrap();
    commit(&f, repo, "main", true, "x").await;
    dispatch_all(&f).await;
    let id = deliveries(&f, repo, made.id).await[0].id;
    fake.fail(WebhookError::permanent("the address is not allowed"));
    let failure = deliver(&f, id, false).await.unwrap_err();
    assert!(!failure.retryable);
    let d = hooks::get_delivery(f.ctx(), &alice, HookTarget::Repository(repo.into()), made.id, id)
        .await
        .unwrap();
    assert_eq!(
        (d.state, d.error.as_str()),
        (DeliveryState::Failed, "the address is not allowed")
    );

    let t = hooks::test_hook(f.ctx(), &alice, HookTarget::Repository(repo.into()), made.id)
        .await
        .unwrap();
    fake.answer(404);
    assert!(
        !deliver(&f, t.id, false).await.unwrap_err().retryable,
        "a 404 is final"
    );
}

#[tokio::test]
async fn events_branch_filters_and_switching_off_select_deliveries() {
    let (f, _fake, repo) = setup().await;
    let alice = user(f.alice, false);
    let only_issues = hooks::create_hook(f.ctx(), &alice, hook(repo, &["issues"]))
        .await
        .unwrap();
    let filtered = hooks::create_hook(
        f.ctx(),
        &alice,
        CreateHook {
            branch_filter: Some("release/*".into()),
            ..hook(repo, &["push", "create"])
        },
    )
    .await
    .unwrap();
    let off = hooks::create_hook(
        f.ctx(),
        &alice,
        CreateHook {
            active: Some(false),
            format: None,
            ..hook(repo, &["*"])
        },
    )
    .await
    .unwrap();
    commit(&f, repo, "main", true, "x").await;
    commit(&f, repo, "release/1", true, "y").await;
    issues::create_issue(
        f.ctx(),
        &alice,
        CreateIssue {
            repo: repo.into(),
            title: "Bug".into(),
            body: String::new(),
        },
    )
    .await
    .unwrap();
    dispatch_all(&f).await;

    let issue_deliveries = deliveries(&f, repo, only_issues.id).await;
    assert_eq!(
        issue_deliveries
            .iter()
            .map(|d| d.event.as_str())
            .collect::<Vec<_>>(),
        ["issues"]
    );
    let payload: serde_json::Value = serde_json::from_str(&issue_deliveries[0].payload).unwrap();
    assert_eq!(payload["action"], "opened");
    assert_eq!(payload["issue"]["title"], "Bug");
    let release = deliveries(&f, repo, filtered.id).await;
    let mut events: Vec<_> = release.iter().map(|d| d.event.as_str()).collect();
    events.sort_unstable();
    assert_eq!(events, ["create", "push"], "only the branch release/1");
    assert!(deliveries(&f, repo, off.id).await.is_empty());
}

#[tokio::test]
async fn the_delivery_history_is_kept_to_a_limit() {
    let (f, _fake, repo) = setup().await;
    let alice = user(f.alice, false);
    let made = hooks::create_hook(f.ctx(), &alice, hook(repo, &["push"]))
        .await
        .unwrap();
    for _ in 0..(hooks::DELIVERIES_KEPT + 3) {
        hooks::test_hook(f.ctx(), &alice, HookTarget::Repository(repo.into()), made.id)
            .await
            .unwrap();
    }
    let mut count = 0;
    let mut cursor = None;
    loop {
        let page = hooks::list_deliveries(
            f.ctx(),
            &alice,
            HookTarget::Repository(repo.into()),
            made.id,
            PageRequest {
                cursor: cursor.clone(),
                limit: Some(100),
            },
        )
        .await
        .unwrap();
        count += page.items.len();
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    assert_eq!(count as i64, hooks::DELIVERIES_KEPT);
}

#[tokio::test]
async fn the_test_payload_has_gitea_push_fields() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "app", Visibility::Public).await.id;
    let text = crate::hooks::payload::test_payload(f.ctx(), Some(repo))
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_str(&text).unwrap();
    // PushPayload of Gitea.
    for key in [
        "ref",
        "before",
        "after",
        "compare_url",
        "commits",
        "total_commits",
        "head_commit",
        "repository",
        "pusher",
        "sender",
    ] {
        assert!(body.get(key).is_some(), "push payload lacks {key}");
    }
    for key in [
        "id",
        "owner",
        "name",
        "full_name",
        "description",
        "empty",
        "private",
        "fork",
        "html_url",
        "ssh_url",
        "clone_url",
        "default_branch",
        "archived",
        "permissions",
        "created_at",
        "updated_at",
    ] {
        assert!(body["repository"].get(key).is_some(), "repository lacks {key}");
    }
    for key in [
        "id",
        "login",
        "login_name",
        "full_name",
        "email",
        "avatar_url",
        "html_url",
        "is_admin",
        "created",
        "username",
        "active",
        "restricted",
    ] {
        assert!(body["sender"].get(key).is_some(), "user lacks {key}");
    }
}

/// The keys of Gitea's `ReleasePayload` and `api.Release` (modules/structs/hook.go, release.go): the shape
/// a receiver written for Gitea expects.
#[tokio::test]
async fn a_release_event_has_giteas_release_payload_shape() {
    let (f, fake, repo) = setup().await;
    let alice = user(f.alice, false);
    let made = hooks::create_hook(f.ctx(), &alice, hook(repo, &["release"]))
        .await
        .unwrap();
    commit(&f, repo, "main", true, "first commit").await;
    let release = crate::releases::create_release(
        f.ctx(),
        &alice,
        crate::releases::CreateRelease {
            repo: RepoRef::Id(repo),
            tag_name: "v1.0".into(),
            target: None,
            title: Some("One".into()),
            body: Some("Notes".into()),
            draft: false,
            prerelease: false,
        },
    )
    .await
    .unwrap();
    crate::releases::upload_release_asset(
        f.ctx(),
        &alice,
        RepoRef::Id(repo),
        release.id,
        "a.txt",
        None,
        b"x",
    )
    .await
    .unwrap();
    // Payloads show the state when they are cut: dispatch before the release goes away.
    dispatch_all(&f).await;
    crate::releases::delete_release(
        f.ctx(),
        &alice,
        crate::releases::DeleteRelease {
            repo: RepoRef::Id(repo),
            release: release.id,
            delete_tag: false,
        },
    )
    .await
    .unwrap();
    dispatch_all(&f).await;
    let list = deliveries(&f, repo, made.id).await;
    assert_eq!(list.len(), 3, "published, updated (file), deleted: {list:?}");
    for delivery in &list {
        assert_eq!(delivery.event, "release");
        deliver(&f, delivery.id, false).await.unwrap();
    }
    let bodies: Vec<serde_json::Value> = fake
        .sent()
        .iter()
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect();
    let mut actions: Vec<&str> = bodies.iter().map(|b| b["action"].as_str().unwrap()).collect();
    actions.sort_unstable();
    assert_eq!(actions, ["deleted", "published", "updated"]);
    let updated = bodies.iter().find(|b| b["action"] == "updated").unwrap();
    let mut keys: Vec<&str> = updated["release"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "assets",
            "author",
            "body",
            "created_at",
            "draft",
            "html_url",
            "id",
            "name",
            "prerelease",
            "published_at",
            "tag_name",
            "tarball_url",
            "target_commitish",
            "upload_url",
            "url",
            "zipball_url"
        ]
    );
    assert_eq!(updated["release"]["tag_name"], "v1.0");
    assert_eq!(updated["release"]["assets"][0]["name"], "a.txt");
    assert!(
        updated["release"]["assets"][0]["browser_download_url"]
            .as_str()
            .unwrap()
            .ends_with("/alice/app/releases/download/v1.0/a.txt")
    );
    assert_eq!(updated["repository"]["full_name"], "alice/app");
    assert_eq!(updated["sender"]["login"], "alice");
    let mut top: Vec<&str> = updated.as_object().unwrap().keys().map(String::as_str).collect();
    top.sort_unstable();
    assert_eq!(top, ["action", "release", "repository", "sender"]);
}

/// The package event (E23.4): `created` when a version is published and `deleted` when it goes, for a
/// package linked to the repository, with the keys of Gitea's `PackagePayload` and `api.Package`.
#[tokio::test]
async fn a_package_event_has_giteas_package_payload_shape() {
    use crate::packages::generic::{self, GenericFile};
    use crate::packages::{PackageRef, PackageType, VersionRef};
    let (f, fake, repo) = setup().await;
    let alice = user(f.alice, false);
    let made = hooks::create_hook(f.ctx(), &alice, hook(repo, &["package"]))
        .await
        .unwrap();
    // A version of a package that is not linked sends nothing.
    generic::upload_bytes(
        f.ctx(),
        &alice,
        GenericFile::new("alice", "tool", "0.9", "a"),
        None,
        b"x",
    )
    .await
    .unwrap();
    crate::packages::link_package(
        f.ctx(),
        &alice,
        PackageRef::new("alice", PackageType::Generic, "tool"),
        Some(RepoRef::Id(repo)),
    )
    .await
    .unwrap();
    generic::upload_bytes(
        f.ctx(),
        &alice,
        GenericFile::new("alice", "tool", "1.0", "a"),
        None,
        b"x",
    )
    .await
    .unwrap();
    crate::packages::delete_version(
        f.ctx(),
        &alice,
        VersionRef::new("alice", PackageType::Generic, "tool", "1.0"),
    )
    .await
    .unwrap();
    dispatch_all(&f).await;
    let list = deliveries(&f, repo, made.id).await;
    assert_eq!(list.len(), 2, "created and deleted: {list:?}");
    for delivery in &list {
        assert_eq!(delivery.event, "package");
        deliver(&f, delivery.id, false).await.unwrap();
    }
    let bodies: Vec<serde_json::Value> = fake
        .sent()
        .iter()
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect();
    let mut actions: Vec<&str> = bodies.iter().map(|b| b["action"].as_str().unwrap()).collect();
    actions.sort_unstable();
    assert_eq!(actions, ["created", "deleted"]);
    for key in ["action", "repository", "package", "organization", "sender"] {
        assert!(bodies[0].get(key).is_some(), "the payload lacks {key}");
    }
    let mut keys: Vec<&str> = bodies[0]["package"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "created_at",
            "creator",
            "html_url",
            "id",
            "name",
            "owner",
            "repository",
            "type",
            "version"
        ]
    );
    assert_eq!(bodies[0]["package"]["version"], "1.0");
    assert_eq!(bodies[0]["package"]["type"], "generic");
}

#[tokio::test]
async fn a_chat_format_hook_sends_its_own_body_and_matrix_uses_put() {
    let (f, fake, repo) = setup().await;
    let alice = user(f.alice, false);
    let mut slack = hook(repo, &["push"]);
    slack.format = Some(hooks::HookFormat::Slack);
    let slack = hooks::create_hook(f.ctx(), &alice, slack).await.unwrap();
    assert_eq!(slack.format, hooks::HookFormat::Slack);
    let mut matrix = hook(repo, &["push"]);
    matrix.format = Some(hooks::HookFormat::Matrix);
    matrix.url = "https://hs.example.org/_matrix/client/r0/rooms/!r:example.org/send/m.room.message".into();
    let matrix = hooks::create_hook(f.ctx(), &alice, matrix).await.unwrap();
    let mut packagist = hook(repo, &["*"]);
    packagist.format = Some(hooks::HookFormat::Packagist);
    let packagist = hooks::create_hook(f.ctx(), &alice, packagist).await.unwrap();

    commit(&f, repo, "main", true, "first commit").await;
    dispatch_all(&f).await;
    for (hook, expected) in [(&slack, 1), (&matrix, 1), (&packagist, 1)] {
        let list = deliveries(&f, repo, hook.id).await;
        assert_eq!(list.len(), expected, "{list:?}");
        deliver(&f, list[0].id, false).await.unwrap();
    }
    let sent = fake.sent();
    assert_eq!(sent.len(), 3);
    let bodies: Vec<serde_json::Value> = sent
        .iter()
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect();
    assert!(bodies.iter().any(|b| {
        b["attachments"][0]["title"]
            .as_str()
            .is_some_and(|t| t.contains("new commit"))
    }));
    assert!(
        bodies
            .iter()
            .any(|b| b["repository"]["url"].is_string() && b.get("ref").is_none())
    );
    let put = sent.iter().find(|r| r.method == "PUT").expect("matrix puts");
    assert!(put.url.contains("/send/m.room.message/"), "{}", put.url);
    assert_ne!(
        put.url.trim_end_matches('/').rsplit('/').next(),
        Some("m.room.message")
    );
}
