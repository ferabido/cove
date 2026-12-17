//! The repositories domain (E05.1, E05.2): every service function and its errors, and the storage on
//! disk. The proofs of the access check (E05.3) are in `repos_access.rs`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use cove_git::{GitRepo, RepoStorage, repo_path};
use cove_store::count_queries;

use super::{T0, TestCtx};
use crate::events::{Envelope, Event, EventBus, RepositoryPushed};
use crate::instance::{self, UpdateInstanceSettings};
use crate::repos::{
    self, CreateRepository, ObjectFormat, RepoAccess, RepoRef, Repository, RepositoryQuery, UpdateRepository,
    Visibility,
};
use crate::users::{self, CreateUser};
use crate::{
    Actor, ActorRef, Ctx, Cursor, Error, FieldError, PageRequest, RepoId, Scopes, TokenActor, TokenId,
    UserActor, UserId, codes,
};

const DAY: Duration = Duration::from_secs(24 * 3600);

pub(super) struct Fixture {
    pub(super) t: TestCtx,
    events: Arc<Mutex<Vec<Envelope>>>,
    pub(super) alice: UserId,
    pub(super) bob: UserId,
    pub(super) admin: UserId,
}

impl Fixture {
    pub(super) async fn new() -> Self {
        Self::build(None, None, false).await
    }

    /// With the notification subscriber on the bus (E13.2); wait for it with `settle`.
    pub(super) async fn with_notifications() -> Self {
        let notifier = crate::notifications::Notifier::new();
        let f = Self::build(None, Some(&notifier), false).await;
        notifier.bind(f.ctx());
        f
    }

    /// With the notification subscriber and the mail sink, mail switched on (E13.4): the mail jobs are queued
    /// and can be read with `list_jobs`.
    pub(super) async fn with_mail() -> Self {
        let notifier = crate::notifications::Notifier::new();
        let f = Self::build(None, Some(&notifier), true).await;
        notifier.bind(f.ctx());
        crate::mail::attach(&notifier, f.ctx());
        f
    }

    /// Waits until the task subscribers have handled what was published so far.
    pub(super) async fn settle(&self) {
        self.ctx().events().wait_idle().await;
    }

    /// With a fetcher of client metadata documents.
    pub(super) async fn with_fetcher(fetcher: Arc<dyn crate::oauth::ClientMetadataFetcher>) -> Self {
        Self::build(Some(fetcher), None, false).await
    }

    /// With a sender of webhook requests.
    pub(super) async fn with_sender(sender: Arc<dyn crate::hooks::WebhookSender>) -> Self {
        Self::build_full(None, None, false, Some(sender), None).await
    }

    /// With the policies of attachments and of the archive cache (E15).
    pub(super) async fn with_files(
        attachments: crate::attachments::AttachmentPolicy,
        archives: crate::archives::ArchivePolicy,
    ) -> Self {
        Self::build_full(None, None, false, None, Some((attachments, archives))).await
    }

    async fn build(
        fetcher: Option<Arc<dyn crate::oauth::ClientMetadataFetcher>>,
        notifier: Option<&crate::notifications::Notifier>,
        mail: bool,
    ) -> Self {
        Self::build_full(fetcher, notifier, mail, None, None).await
    }

    async fn build_full(
        fetcher: Option<Arc<dyn crate::oauth::ClientMetadataFetcher>>,
        notifier: Option<&crate::notifications::Notifier>,
        mail: bool,
        sender: Option<Arc<dyn crate::hooks::WebhookSender>>,
        files: Option<(
            crate::attachments::AttachmentPolicy,
            crate::archives::ArchivePolicy,
        )>,
    ) -> Self {
        let events: Arc<Mutex<Vec<Envelope>>> = Arc::default();
        let sink = events.clone();
        let mut builder = EventBus::builder().inline("collect", move |envelope| {
            sink.lock().unwrap().push(envelope.clone());
            Ok(())
        });
        if let Some(notifier) = notifier {
            builder = notifier.subscribe(builder);
        }
        let bus = builder.build();
        let t = match fetcher {
            None if files.is_some() => {
                let (attachments, archives) = files.unwrap();
                TestCtx::with_file_policies(bus, attachments, archives).await
            }
            None if sender.is_some() => TestCtx::with_webhook_sender(bus, sender.unwrap()).await,
            None if mail => TestCtx::with_events_and_mail(bus).await,
            None => TestCtx::with_events(bus).await,
            Some(fetcher) => TestCtx::with_fetcher_and_events(fetcher, bus).await,
        };
        let mut ids = Vec::new();
        for (name, is_admin) in [("alice", false), ("bob", false), ("root", true)] {
            let input = CreateUser {
                name: name.to_owned(),
                email: format!("{name}@example.com"),
                is_admin,
                ..Default::default()
            };
            ids.push(
                users::create_user(&t.ctx, &Actor::System, input)
                    .await
                    .unwrap()
                    .id,
            );
        }
        events.lock().unwrap().clear();
        Self {
            t,
            events,
            alice: ids[0],
            bob: ids[1],
            admin: ids[2],
        }
    }

    pub(super) fn ctx(&self) -> &Ctx {
        &self.t.ctx
    }

    pub(super) fn storage(&self) -> &RepoStorage {
        self.t.ctx.repos()
    }

    pub(super) fn take_events(&self) -> Vec<Envelope> {
        std::mem::take(&mut *self.events.lock().unwrap())
    }

    /// Creates `name` for `owner` as that user.
    pub(super) async fn create(&self, owner: UserId, name: &str, visibility: Visibility) -> Repository {
        repos::create_repository(self.ctx(), &user(owner, false), create(name, visibility))
            .await
            .unwrap()
    }

    pub(super) fn trash(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.storage().trash_dir())
            .map(|entries| {
                entries
                    .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }
}

fn create(name: &str, visibility: Visibility) -> CreateRepository {
    CreateRepository {
        name: name.to_owned(),
        visibility,
        ..Default::default()
    }
}

pub(super) fn user(id: UserId, is_admin: bool) -> Actor {
    Actor::User(UserActor::new(id, is_admin))
}

pub(super) fn token(
    id: UserId,
    is_admin: bool,
    scopes: &str,
    repos: Option<&[RepoId]>,
    read_only: bool,
) -> Actor {
    Actor::Token(TokenActor::new(
        id,
        is_admin,
        TokenId::new(99),
        Scopes::parse(scopes).unwrap(),
        repos.map(Arc::from),
        read_only,
    ))
}

pub(super) fn invalid(fields: &[(&'static str, &'static str)]) -> Error {
    Error::Invalid {
        fields: fields
            .iter()
            .map(|(field, code)| FieldError::new(*field, code))
            .collect(),
    }
}

// ---------------------------------------------------------------------------------------------------
// Create (E05.1, E05.2)

#[tokio::test]
async fn the_ssh_clone_url_follows_the_advertised_port_and_host() {
    use crate::ssh_url::SshAdvertisement;
    let f = Fixture::new().await;
    let created = repos::create_repository(
        f.ctx(),
        &user(f.alice, false),
        CreateRepository {
            name: "Demo".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let actor = user(f.alice, false);
    let get = || repos::get_repository(f.ctx(), &actor, RepoRef::from(created.id));
    // The host of the instance URL, port 22: the short form.
    f.ctx()
        .set_ssh_advertisement(Some(SshAdvertisement::new(None, 22)));
    assert_eq!(
        get().await.unwrap().clone_urls.ssh,
        "git@localhost:alice/Demo.git"
    );
    // Another port: the URL form.
    f.ctx()
        .set_ssh_advertisement(Some(SshAdvertisement::new(None, 2222)));
    assert_eq!(
        get().await.unwrap().clone_urls.ssh,
        "ssh://git@localhost:2222/alice/Demo.git"
    );
    // An advertised host wins over the instance URL.
    f.ctx()
        .set_ssh_advertisement(Some(SshAdvertisement::new(Some("git.example.org".into()), 22)));
    assert_eq!(
        get().await.unwrap().clone_urls.ssh,
        "git@git.example.org:alice/Demo.git"
    );
    // SSH switched off: empty.
    f.ctx().set_ssh_advertisement(None);
    assert_eq!(get().await.unwrap().clone_urls.ssh, "");
}

#[tokio::test]
async fn create_repository_writes_the_row_and_the_bare_repository() {
    let f = Fixture::new().await;
    let input = CreateRepository {
        name: "Demo".into(),
        description: Some("  A demo.  ".into()),
        visibility: Visibility::Public,
        ..Default::default()
    };
    let (created, queries) =
        count_queries(repos::create_repository(f.ctx(), &user(f.alice, false), input)).await;
    let repo = created.unwrap();
    // Includes the event feed entry of the transaction (E03.13).
    assert!(queries <= 6, "{queries} queries"); // plus the activity entry (E17.5)

    assert_eq!(repo.name, "Demo");
    assert_eq!(repo.full_name, "alice/Demo");
    assert_eq!((repo.owner.id, repo.owner.name.as_str()), (f.alice, "alice"));
    assert_eq!(repo.description, "A demo.");
    assert_eq!(repo.visibility, Visibility::Public);
    assert_eq!(repo.default_branch, "main");
    assert_eq!(repo.object_format, ObjectFormat::Sha1);
    assert!(repo.empty);
    assert_eq!(repo.git_size, 0);
    assert_eq!(repo.clone_urls.http, "http://localhost:3000/alice/Demo.git");
    // SSH is not wired in this context: no SSH URL.
    assert_eq!(repo.clone_urls.ssh, "");
    assert_eq!(repo.permission, RepoAccess::Admin);
    assert_eq!((repo.created_at, repo.updated_at), (T0, T0));

    // On disk at the place of its id, never of its name.
    let path = repo_path(f.storage().repos_dir(), repo.id.get());
    assert!(path.join("objects").is_dir(), "{}", path.display());
    let facts = f
        .storage()
        .facts(repo.id.get(), Duration::from_secs(5))
        .await
        .unwrap();
    assert!(facts.empty);
    assert_eq!(facts.head_branch.as_deref(), Some("main"));
    assert_eq!(facts.object_format, cove_git::ObjectFormat::Sha1);

    let events = f.take_events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].actor, ActorRef::User { user: f.alice });
    match &events[0].event {
        Event::RepositoryCreated(event) => {
            assert_eq!((event.repository, event.owner), (repo.id, f.alice));
            assert_eq!(event.name, "Demo");
            assert_eq!(event.visibility, Visibility::Public);
        }
        other => panic!("unexpected event {other:?}"),
    }
}

#[tokio::test]
async fn create_repository_with_sha256_another_branch_and_defaults() {
    let f = Fixture::new().await;
    let input = CreateRepository {
        name: "hashes".into(),
        object_format: ObjectFormat::Sha256,
        default_branch: Some("trunk".into()),
        ..Default::default()
    };
    let repo = repos::create_repository(f.ctx(), &user(f.alice, false), input)
        .await
        .unwrap();
    assert_eq!(repo.visibility, Visibility::Private, "private unless asked");
    assert_eq!(repo.object_format, ObjectFormat::Sha256);
    assert_eq!(repo.default_branch, "trunk");
    let facts = f
        .storage()
        .facts(repo.id.get(), Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(facts.object_format, cove_git::ObjectFormat::Sha256);
    assert_eq!(facts.head_branch.as_deref(), Some("trunk"));
}

#[tokio::test]
async fn names_are_unique_per_owner_without_regard_to_case() {
    let f = Fixture::new().await;
    let first = f.create(f.alice, "demo", Visibility::Public).await;
    let taken =
        repos::create_repository(f.ctx(), &user(f.alice, false), create("DEMO", Visibility::Public)).await;
    assert_eq!(taken, Err(Error::conflict(codes::NAME_TAKEN)));
    // Another owner may use the name.
    let other = f.create(f.bob, "Demo", Visibility::Public).await;
    assert_ne!(first.id, other.id);
    // The refused creation left no directory and no trash.
    let shards: Vec<_> = std::fs::read_dir(f.storage().repos_dir()).unwrap().collect();
    let dirs: usize = shards
        .into_iter()
        .map(|shard| std::fs::read_dir(shard.unwrap().path()).unwrap().count())
        .sum();
    assert_eq!(dirs, 2);
    assert!(f.trash().is_empty());
}

#[tokio::test]
async fn create_reports_every_invalid_field() {
    let f = Fixture::new().await;
    let input = CreateRepository {
        name: "a..b".into(),
        description: Some("x".repeat(2049)),
        default_branch: Some("bad..branch".into()),
        ..Default::default()
    };
    let result = repos::create_repository(f.ctx(), &user(f.alice, false), input).await;
    assert_eq!(
        result,
        Err(invalid(&[
            ("name", codes::INVALID),
            ("description", codes::TOO_LONG),
            ("default_branch", codes::INVALID),
        ]))
    );
    for (name, code) in [
        ("", codes::REQUIRED),
        ("repo.git", codes::RESERVED),
        ("..", codes::INVALID),
    ] {
        let result =
            repos::create_repository(f.ctx(), &user(f.alice, false), create(name, Visibility::Public)).await;
        assert_eq!(result, Err(invalid(&[("name", code)])), "{name:?}");
    }

    // `System` has no user of its own: it names the owner, an existing one.
    let result = repos::create_repository(f.ctx(), &Actor::System, create("x", Visibility::Public)).await;
    assert_eq!(result, Err(invalid(&[("owner", codes::REQUIRED)])));
    let nobody = CreateRepository {
        owner: Some("nobody".into()),
        ..create("x", Visibility::Public)
    };
    let result = repos::create_repository(f.ctx(), &Actor::System, nobody).await;
    assert_eq!(result, Err(invalid(&[("owner", codes::UNKNOWN)])));
    assert!(f.take_events().is_empty());
}

#[tokio::test]
async fn who_creates_repositories_for_whom() {
    let f = Fixture::new().await;
    let for_alice = |name: &str| CreateRepository {
        owner: Some("Alice".into()),
        ..create(name, Visibility::Public)
    };
    // Refused before the input is looked at.
    let result = repos::create_repository(f.ctx(), &Actor::Anonymous, CreateRepository::default()).await;
    assert_eq!(result, Err(Error::Unauthenticated));
    let refused = [
        (user(f.bob, false), Error::Forbidden),
        (
            token(f.alice, false, "read:repository", None, false),
            Error::Forbidden,
        ),
        (token(f.alice, false, "all", None, true), Error::Forbidden),
        (
            token(f.alice, false, "all", Some(&[RepoId::new(1)]), false),
            Error::Forbidden,
        ),
        (
            token(f.bob, false, "write:repository", None, false),
            Error::Forbidden,
        ),
    ];
    for (actor, error) in refused {
        let result = repos::create_repository(f.ctx(), &actor, for_alice("x")).await;
        assert_eq!(result, Err(error), "{actor:?}");
    }

    let allowed = [
        user(f.alice, false),
        token(f.alice, false, "write:repository", None, false),
        user(f.admin, true),
        token(f.admin, true, "write:repository", None, false),
        Actor::System,
    ];
    for (i, actor) in allowed.into_iter().enumerate() {
        let repo = repos::create_repository(f.ctx(), &actor, for_alice(&format!("r{i}")))
            .await
            .unwrap();
        assert_eq!(repo.owner.id, f.alice, "{actor:?}");
        assert_eq!(repo.permission, RepoAccess::Admin, "{actor:?}");
    }
    // An owner by id works too.
    let by_id = CreateRepository {
        owner: Some(f.bob.into()),
        ..create("by-id", Visibility::Private)
    };
    let repo = repos::create_repository(f.ctx(), &Actor::System, by_id)
        .await
        .unwrap();
    assert_eq!(repo.owner.name, "bob");
}

#[tokio::test]
async fn a_failed_creation_on_disk_leaves_no_row() {
    let f = Fixture::new().await;
    let dir = tempfile::tempdir().unwrap();
    // A file where the repositories directory should be: creating the repository fails.
    let blocked = dir.path().join("repos");
    std::fs::write(&blocked, "not a directory").unwrap();
    let storage = RepoStorage::new(
        cove_git::GitExecutor::default(),
        &blocked,
        dir.path().join("trash"),
    );
    let ctx = Ctx::builder(f.t.store.clone())
        .repositories(storage)
        .build()
        .await
        .unwrap();
    let result =
        repos::create_repository(&ctx, &user(f.alice, false), create("demo", Visibility::Public)).await;
    assert_eq!(result, Err(Error::Internal));
    // Rolled back: the name is free and nothing was announced.
    assert!(f.take_events().is_empty());
    let page = repos::list_repositories(
        f.ctx(),
        &Actor::System,
        RepositoryQuery::default(),
        PageRequest::first(),
    )
    .await
    .unwrap();
    assert!(page.items.is_empty());
    f.create(f.alice, "demo", Visibility::Public).await;
}

// ---------------------------------------------------------------------------------------------------
// Get and list (E05.2)

#[tokio::test]
async fn get_repository_by_id_or_by_name_without_regard_to_case() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "Demo", Visibility::Public).await;
    let (got, queries) = count_queries(repos::get_repository(
        f.ctx(),
        &user(f.bob, false),
        RepoRef::name("ALICE", "demo"),
    ))
    .await;
    let got = got.unwrap();
    assert_eq!(queries, 1);
    assert_eq!(got.id, repo.id);
    assert_eq!(got.permission, RepoAccess::Read);
    let by_id = repos::get_repository(f.ctx(), &Actor::Anonymous, repo.id.into())
        .await
        .unwrap();
    assert_eq!(
        by_id,
        Repository {
            permission: RepoAccess::Read,
            ..got
        }
    );

    for missing in [
        RepoRef::name("alice", "nope"),
        RepoRef::name("nobody", "Demo"),
        RepoRef::name("bob", "Demo"),
        RepoRef::Id(RepoId::new(999)),
    ] {
        let result = repos::get_repository(f.ctx(), &user(f.alice, false), missing.clone()).await;
        assert_eq!(result, Err(Error::NotFound), "{missing:?}");
    }
}

#[tokio::test]
async fn list_repositories_pages_in_name_order_and_filters() {
    let f = Fixture::new().await;
    for name in ["b", "a", "C", "a-1"] {
        f.create(f.alice, name, Visibility::Public).await;
    }
    f.create(f.bob, "B", Visibility::Public).await;
    f.create(f.bob, "a_x", Visibility::Private).await;

    // Pages of two, by name without regard to case, then id ("b" of alice before "B" of bob).
    let mut names = Vec::new();
    let mut page = PageRequest::first().with_limit(2);
    loop {
        let (result, queries) = count_queries(repos::list_repositories(
            f.ctx(),
            &Actor::System,
            RepositoryQuery::default(),
            page.clone(),
        ))
        .await;
        let result = result.unwrap();
        assert_eq!(queries, 1);
        assert!(result.items.len() <= 2);
        names.extend(result.items.into_iter().map(|r| r.full_name));
        match result.next_cursor {
            Some(cursor) => page = PageRequest::after(cursor).with_limit(2),
            None => break,
        }
    }
    assert_eq!(
        names,
        ["alice/a", "alice/a-1", "bob/a_x", "alice/b", "bob/B", "alice/C"]
    );

    let list = |query: RepositoryQuery| async {
        repos::list_repositories(f.ctx(), &Actor::System, query, PageRequest::first())
            .await
            .unwrap()
            .items
            .into_iter()
            .map(|r| r.full_name)
            .collect::<Vec<_>>()
    };
    let by_owner = list(RepositoryQuery {
        owner: Some("BOB".into()),
        ..Default::default()
    })
    .await;
    assert_eq!(by_owner, ["bob/a_x", "bob/B"]);
    let public = list(RepositoryQuery {
        visibility: Some(Visibility::Public),
        owner: Some("bob".into()),
        ..Default::default()
    })
    .await;
    assert_eq!(public, ["bob/B"]);
    let private = list(RepositoryQuery {
        visibility: Some(Visibility::Private),
        ..Default::default()
    })
    .await;
    assert_eq!(private, ["bob/a_x"]);
    let prefix = list(RepositoryQuery {
        name_prefix: Some("A-".into()),
        ..Default::default()
    })
    .await;
    assert_eq!(prefix, ["alice/a-1"]);
    // `_` is a character in names, not a wildcard.
    let underscore = list(RepositoryQuery {
        name_prefix: Some("a_".into()),
        ..Default::default()
    })
    .await;
    assert_eq!(underscore, ["bob/a_x"]);
    let nobody = list(RepositoryQuery {
        owner: Some("nobody".into()),
        ..Default::default()
    })
    .await;
    assert!(nobody.is_empty());

    let foreign = Cursor::from("not-a-cursor".to_owned());
    let result = repos::list_repositories(
        f.ctx(),
        &Actor::System,
        RepositoryQuery::default(),
        PageRequest::after(foreign),
    )
    .await;
    assert_eq!(result, Err(invalid(&[("cursor", codes::INVALID)])));
}

// ---------------------------------------------------------------------------------------------------
// Update (E05.2)

#[tokio::test]
async fn update_repository_renames_without_moving_the_directory() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "demo", Visibility::Private).await;
    let path = repo_path(f.storage().repos_dir(), repo.id.get());
    f.take_events();
    f.t.clock.advance(Duration::from_secs(60));

    let input = UpdateRepository {
        name: Some("Renamed".into()),
        description: Some("  New text ".into()),
        website: Some(" https://example.com/demo ".into()),
        ..UpdateRepository::of(RepoRef::name("alice", "DEMO"))
    };
    let (updated, queries) =
        count_queries(repos::update_repository(f.ctx(), &user(f.alice, false), input)).await;
    let updated = updated.unwrap();
    assert!(queries <= 6, "{queries} queries");
    assert_eq!(updated.id, repo.id);
    assert_eq!(updated.full_name, "alice/Renamed");
    assert_eq!(updated.description, "New text");
    assert_eq!(updated.website, "https://example.com/demo");
    assert_eq!(updated.visibility, Visibility::Private);
    assert_eq!(updated.clone_urls.http, "http://localhost:3000/alice/Renamed.git");
    assert_eq!(updated.created_at, T0);
    assert!(updated.updated_at > T0);
    assert!(path.join("objects").is_dir(), "the directory stayed");

    assert_eq!(
        repos::get_repository(f.ctx(), &Actor::System, RepoRef::name("alice", "renamed"))
            .await
            .unwrap()
            .id,
        repo.id
    );
    // The old name leads to the repository (the redirects are tested in `repos_settings.rs`).
    let old = repos::get_repository(f.ctx(), &Actor::System, RepoRef::name("alice", "demo"))
        .await
        .unwrap();
    assert_eq!((old.id, old.full_name.as_str()), (repo.id, "alice/Renamed"));

    let events = f.take_events();
    assert_eq!(events.len(), 1);
    match &events[0].event {
        Event::RepositoryUpdated(event) => {
            assert_eq!(event.repository, repo.id);
            assert_eq!(event.name, "Renamed");
            assert_eq!(event.previous_name.as_deref(), Some("demo"));
            assert_eq!(event.changed, ["name", "description", "website"]);
        }
        other => panic!("unexpected event {other:?}"),
    }

    // The same values again change nothing and announce nothing.
    let same = UpdateRepository {
        name: Some("Renamed".into()),
        description: Some("New text".into()),
        website: Some("https://example.com/demo".into()),
        default_branch: Some("main".into()),
        ..UpdateRepository::of(repo.id)
    };
    let unchanged = repos::update_repository(f.ctx(), &Actor::System, same)
        .await
        .unwrap();
    assert_eq!(unchanged.updated_at, updated.updated_at);
    assert!(f.take_events().is_empty());
}

#[tokio::test]
async fn update_repository_moves_head_to_the_new_default_branch() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let input = UpdateRepository {
        default_branch: Some("develop".into()),
        ..UpdateRepository::of(repo.id)
    };
    let updated = repos::update_repository(f.ctx(), &user(f.alice, false), input)
        .await
        .unwrap();
    assert_eq!(updated.default_branch, "develop");
    let facts = f
        .storage()
        .facts(repo.id.get(), Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(facts.head_branch.as_deref(), Some("develop"));

    // Once the repository has references, the branch must exist; nothing changes otherwise.
    let path = repo_path(f.storage().repos_dir(), repo.id.get());
    let git = GitRepo::open(&path).unwrap();
    let blob = git.write_blob(b"tagged\n").unwrap();
    git.set_reference("refs/tags/v1", blob).unwrap();
    f.take_events();
    let input = UpdateRepository {
        default_branch: Some("missing".into()),
        description: Some("not written".into()),
        ..UpdateRepository::of(repo.id)
    };
    let result = repos::update_repository(f.ctx(), &user(f.alice, false), input).await;
    assert_eq!(result, Err(invalid(&[("default_branch", codes::UNKNOWN)])));
    let got = repos::get_repository(f.ctx(), &Actor::System, repo.id.into())
        .await
        .unwrap();
    assert_eq!(
        (got.default_branch.as_str(), got.description.as_str()),
        ("develop", "")
    );
    let facts = f
        .storage()
        .facts(repo.id.get(), Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(facts.head_branch.as_deref(), Some("develop"), "HEAD stayed");
    assert!(f.take_events().is_empty());
}

#[tokio::test]
async fn update_repository_errors() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    f.create(f.alice, "other", Visibility::Public).await;
    let rename = |name: &str| UpdateRepository {
        name: Some(name.to_owned()),
        ..UpdateRepository::of(repo.id)
    };

    // Permission before validation: those who may not change it learn nothing about the input.
    for (actor, error) in [
        (Actor::Anonymous, Error::Unauthenticated),
        (user(f.bob, false), Error::Forbidden),
        (
            token(f.alice, false, "read:repository", None, false),
            Error::Forbidden,
        ),
        (token(f.alice, false, "all", None, true), Error::Forbidden),
        // A token restricted to other repositories does not see this one at all.
        (
            token(f.alice, false, "all", Some(&[RepoId::new(999)]), false),
            Error::NotFound,
        ),
    ] {
        let result = repos::update_repository(f.ctx(), &actor, rename("a..b")).await;
        assert_eq!(result, Err(error), "{actor:?}");
    }
    let missing = UpdateRepository::of(RepoId::new(999));
    assert_eq!(
        repos::update_repository(f.ctx(), &Actor::System, missing).await,
        Err(Error::NotFound)
    );

    let alice = user(f.alice, false);
    let result = repos::update_repository(f.ctx(), &alice, rename("a..b")).await;
    assert_eq!(result, Err(invalid(&[("name", codes::INVALID)])));
    let input = UpdateRepository {
        description: Some("\u{7}".into()),
        website: Some("ftp://example.com".into()),
        default_branch: Some("-x".into()),
        ..rename("x.git")
    };
    let result = repos::update_repository(f.ctx(), &alice, input).await;
    assert_eq!(
        result,
        Err(invalid(&[
            ("name", codes::RESERVED),
            ("description", codes::INVALID),
            ("website", codes::INVALID),
            ("default_branch", codes::INVALID),
        ]))
    );
    let input = UpdateRepository {
        website: Some(format!("https://example.com/{}", "a".repeat(1010))),
        ..UpdateRepository::of(repo.id)
    };
    let result = repos::update_repository(f.ctx(), &alice, input).await;
    assert_eq!(result, Err(invalid(&[("website", codes::TOO_LONG)])));
    let result = repos::update_repository(f.ctx(), &alice, rename("OTHER")).await;
    assert_eq!(result, Err(Error::conflict(codes::NAME_TAKEN)));
    // A change of case only is a rename of the repository itself.
    let renamed = repos::update_repository(f.ctx(), &alice, rename("Demo"))
        .await
        .unwrap();
    assert_eq!(renamed.name, "Demo");
    // Administrators and the owner's full token may change it.
    let input = UpdateRepository {
        description: Some("by the admin".into()),
        ..UpdateRepository::of(repo.id)
    };
    repos::update_repository(f.ctx(), &user(f.admin, true), input)
        .await
        .unwrap();
    let input = UpdateRepository {
        description: Some("by a token".into()),
        ..UpdateRepository::of(repo.id)
    };
    repos::update_repository(
        f.ctx(),
        &token(f.alice, false, "write:repository", None, false),
        input,
    )
    .await
    .unwrap();
}

// ---------------------------------------------------------------------------------------------------
// Delete and the trash (E05.1, E05.2)

#[tokio::test]
async fn delete_repository_moves_the_directory_to_the_trash_and_frees_the_name() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    f.take_events();
    let (deleted, queries) = count_queries(repos::delete_repository(
        f.ctx(),
        &user(f.alice, false),
        RepoRef::name("alice", "Demo"),
    ))
    .await;
    deleted.unwrap();
    // One of them writes the security log, one the event feed (E03.13).
    assert!(queries <= 6, "{queries} queries"); // plus the activity entry (E17.5)

    assert_eq!(
        repos::get_repository(f.ctx(), &Actor::System, repo.id.into()).await,
        Err(Error::NotFound)
    );
    assert!(!f.storage().exists(repo.id.get()));
    assert_eq!(f.trash(), [format!("{}-{}.git", T0.as_unix_millis(), repo.id)]);
    let events = f.take_events();
    assert_eq!(events.len(), 1);
    match &events[0].event {
        Event::RepositoryDeleted(event) => {
            assert_eq!((event.repository, event.owner), (repo.id, f.alice));
            assert_eq!(event.name, "demo");
        }
        other => panic!("unexpected event {other:?}"),
    }

    // The name is free; the new repository gets a new id and a new directory.
    let again = f.create(f.alice, "demo", Visibility::Public).await;
    assert_ne!(again.id, repo.id);
    assert!(f.storage().exists(again.id.get()));
    assert_eq!(
        repos::delete_repository(f.ctx(), &Actor::System, repo.id.into()).await,
        Err(Error::NotFound)
    );
}

#[tokio::test]
async fn delete_repository_needs_admin_access() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    for (actor, error) in [
        (Actor::Anonymous, Error::Unauthenticated),
        (user(f.bob, false), Error::Forbidden),
        (
            token(f.alice, false, "read:repository", None, false),
            Error::Forbidden,
        ),
        (token(f.admin, true, "write:admin", None, false), Error::Forbidden),
    ] {
        let result = repos::delete_repository(f.ctx(), &actor, repo.id.into()).await;
        assert_eq!(result, Err(error), "{actor:?}");
    }
    assert!(f.storage().exists(repo.id.get()));
    repos::delete_repository(f.ctx(), &user(f.admin, true), repo.id.into())
        .await
        .unwrap();
    assert!(!f.storage().exists(repo.id.get()));
}

#[tokio::test]
async fn deleted_repositories_are_removed_after_the_grace_period() {
    let f = Fixture::new().await;
    let first = f.create(f.alice, "first", Visibility::Public).await;
    repos::delete_repository(f.ctx(), &Actor::System, first.id.into())
        .await
        .unwrap();
    f.t.clock.advance(DAY);
    let second = f.create(f.alice, "second", Visibility::Public).await;
    repos::delete_repository(f.ctx(), &Actor::System, second.id.into())
        .await
        .unwrap();
    assert_eq!(f.trash().len(), 2);

    // Default grace period: seven days from each deletion.
    async fn purge(f: &Fixture) -> repos::TrashPurge {
        repos::purge_trash(f.ctx(), &Actor::System, None).await.unwrap()
    }
    let report = purge(&f).await;
    assert_eq!((report.removed, report.kept), (0, 2));
    f.t.clock.set(T0.checked_add(7 * DAY).unwrap());
    let report = purge(&f).await;
    assert_eq!(report.older_than, T0);
    assert_eq!(
        (report.removed, report.kept),
        (0, 2),
        "deleted exactly at the cut-off: kept"
    );
    f.t.clock
        .set(T0.checked_add(7 * DAY + Duration::from_millis(1)).unwrap());
    let report = purge(&f).await;
    assert_eq!((report.removed, report.kept, report.failed), (1, 1, 0));
    assert_eq!(
        f.trash(),
        [format!(
            "{}-{}.git",
            T0.checked_add(DAY).unwrap().as_unix_millis(),
            second.id
        )]
    );

    // A shorter grace period applies at once; an explicit cut-off overrides it.
    let input = UpdateInstanceSettings {
        repository_trash_days: Some(0),
        ..Default::default()
    };
    instance::update_instance_settings(f.ctx(), &Actor::System, input)
        .await
        .unwrap();
    let report = repos::purge_trash(f.ctx(), &Actor::System, Some(T0))
        .await
        .unwrap();
    assert_eq!((report.removed, report.kept), (0, 1));
    let report = purge(&f).await;
    assert_eq!((report.removed, report.kept), (1, 0));
    assert!(f.trash().is_empty());
}

#[tokio::test]
async fn only_administrators_and_system_empty_the_trash() {
    let f = Fixture::new().await;
    for (actor, error) in [
        (Actor::Anonymous, Error::Unauthenticated),
        (user(f.alice, false), Error::Forbidden),
        (
            token(f.admin, true, "write:repository", None, false),
            Error::Forbidden,
        ),
    ] {
        let result = repos::purge_trash(f.ctx(), &actor, None).await;
        assert_eq!(result, Err(error), "{actor:?}");
    }
    for actor in [
        user(f.admin, true),
        token(f.admin, true, "write:admin", None, false),
    ] {
        repos::purge_trash(f.ctx(), &actor, None).await.unwrap();
    }
}

#[test]
fn the_push_event_exists_for_the_transport() {
    let event = Event::RepositoryPushed(RepositoryPushed::new(
        RepoId::new(1),
        UserId::new(1),
        "demo",
        Vec::new(),
        None,
        Vec::new(),
    ));
    assert_eq!(event.kind(), "repository.pushed");
}
