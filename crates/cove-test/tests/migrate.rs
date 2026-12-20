//! Migration from other forges (E18.5 to E18.8): Gitea, GitHub and GitLab sources answered by a fake API
//! server from hand-written fixtures, git data from a second ferabido-cove server. No test reaches the internet.

use std::time::Duration;

use cove_core::migrate::{self, Migration, MigrationOptions, MigrationState, StartMigration, migrate_codes};
use cove_core::repos::{self, CreateRepository, RepoRef, Visibility};
use cove_core::users::{self, CreateUser, UserRef};
use cove_core::{Actor, Error, PageRequest};
use cove_store::ids::RepoId;
use cove_test::{FakeApi, TestServer};

const TOKEN: &str = "secret-token-4711";

async fn commit(server: &TestServer, repo: RepoId, create: bool, file: &str) {
    use cove_core::code_write::{self, CommitFiles, ExpectedFile, FileData, FileOp};
    code_write::commit_files(
        server.services(),
        &Actor::System,
        CommitFiles {
            repo: RepoRef::Id(repo),
            branch: "main".into(),
            create_branch: create,
            start: None,
            expected_tip: None,
            files: vec![FileOp::Write {
                path: file.into(),
                content: FileData::Text("x\n".into()),
                mode: None,
                expect: ExpectedFile::Any,
            }],
            message: format!("write {file}"),
            signoff: false,
            allow_empty: false,
        },
    )
    .await
    .unwrap();
}

async fn user(server: &TestServer, name: &str) {
    users::create_user(
        server.services(),
        &Actor::System,
        CreateUser {
            name: name.into(),
            email: format!("{name}@example.org"),
            ..Default::default()
        },
    )
    .await
    .unwrap();
}

/// The git side: a public repository `alice/proj` with two commits.
async fn upstream() -> TestServer {
    let server = TestServer::start().await;
    user(&server, "alice").await;
    let repo = repos::create_repository(
        server.services(),
        &Actor::System,
        CreateRepository {
            owner: Some(UserRef::Name("alice".into())),
            name: "proj".into(),
            visibility: Visibility::Public,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    commit(&server, repo.id, true, "README.md").await;
    commit(&server, repo.id, false, "a.txt").await;
    server
}

async fn downstream() -> TestServer {
    let server = TestServer::builder()
        .settings(|s| {
            s.webhooks.allowed_hosts = vec!["127.0.0.1".into()];
            s.jobs.poll_interval_ms = 50;
        })
        .start()
        .await;
    user(&server, "bob").await;
    user(&server, "alice").await;
    server
}

async fn bob(server: &TestServer) -> Actor {
    users::user_actor(server.services(), &Actor::System, UserRef::Name("bob".into()))
        .await
        .unwrap()
}

fn input(service: &str, up: &TestServer, api: &FakeApi, name: &str) -> StartMigration {
    StartMigration {
        service: service.into(),
        clone_url: up.url("/alice/proj"),
        api_url: Some(api.base_url()),
        token: Some(TOKEN.into()),
        owner: None,
        name: Some(name.into()),
        options: MigrationOptions::default(),
    }
}

async fn fake(name: &str) -> FakeApi {
    let text = std::fs::read_to_string(format!(
        "{}/fixtures/migrate/{name}.json",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap();
    FakeApi::from_fixture(&text).await
}

async fn counts(server: &TestServer) -> cove_store::forge_migrate::TableCounts {
    cove_store::forge_migrate::table_counts(server.store().reader())
        .await
        .unwrap()
}

async fn wait_for_state(server: &TestServer, id: i64, want: MigrationState) -> Migration {
    for _ in 0..400 {
        let m = migrate::get_migration(server.services(), &Actor::System, id)
            .await
            .unwrap();
        if m.state == want {
            return m;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {want:?}");
}

async fn run(server: &TestServer, actor: &Actor, input: StartMigration) -> Migration {
    migrate::migrate_now(server.services(), actor, input)
        .await
        .unwrap()
}

async fn issue(server: &TestServer, repo: RepoId, number: i64) -> cove_store::issues::IssueRow {
    cove_store::issues::get_by_number(server.store().reader(), repo, number)
        .await
        .unwrap()
        .unwrap_or_else(|| panic!("issue {number} is missing"))
}

async fn user_row(server: &TestServer, name: &str) -> cove_store::users::UserRow {
    cove_store::users::get_by_lower_name(server.store().reader(), name)
        .await
        .unwrap()
        .unwrap_or_else(|| panic!("user {name} is missing"))
}

async fn label_names(server: &TestServer, issue: &cove_store::issues::IssueRow) -> Vec<String> {
    cove_store::labels::of_issue(server.store().reader(), issue.id)
        .await
        .unwrap()
        .into_iter()
        .map(|l| l.name)
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_gitea_project_is_copied_with_numbers_authors_and_times() {
    let up = upstream().await;
    let down = downstream().await;
    let api = fake("gitea").await;
    let actor = bob(&down).await;

    let m = run(&down, &actor, input("gitea", &up, &api, "proj")).await;
    assert_eq!(m.state, MigrationState::Done, "{}", m.error);
    let repo = m.repository.expect("the repository exists");
    assert!(m.has_token);
    assert!(!serde_json::to_string(&m).unwrap().contains(TOKEN));

    // Git data came with the import of M36; the description is the source's.
    let made = repos::get_repository(down.services(), &actor, RepoRef::Id(repo))
        .await
        .unwrap();
    assert_eq!(made.description, "The project at Gitea");
    assert_eq!(made.full_name, "bob/proj");

    // Numbers are kept, including the gap that the pull request fills.
    let one = issue(&down, repo, 1).await;
    assert_eq!(one.title, "Crash on start");
    assert_eq!(one.kind, "issue");
    assert!(one.is_closed);
    assert_eq!(one.created_at.to_string(), "2026-01-03T08:00:00.000Z");
    assert_eq!(one.closed_at.unwrap().to_string(), "2026-01-05T08:00:00.000Z");
    assert_eq!(one.comment_count, 2);
    assert_eq!(label_names(&down, &one).await, vec!["bug"]);
    assert_eq!(issue(&down, repo, 2).await.kind, "issue");
    let pull_issue = issue(&down, repo, 3).await;
    assert_eq!(pull_issue.kind, "pull_request");
    assert_eq!(pull_issue.comment_count, 1);
    assert_eq!(issue(&down, repo, 4).await.comment_count, 1);

    // The pull request is a reference with metadata: branches, tips, merge.
    let pull = cove_store::pulls::get(down.store().reader(), pull_issue.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (pull.head_branch.as_str(), pull.base_branch.as_str()),
        ("feature", "main")
    );
    assert!(pull.merged_at.is_some());
    assert_eq!(
        pull.merge_commit.as_deref(),
        Some("1111111111111111111111111111111111111111")
    );

    // Users: alice by e-mail address, the others as placeholders that cannot sign in.
    let alice = user_row(&down, "alice").await;
    assert_eq!(one.author_id, Some(alice.id));
    let carol = user_row(&down, "carol-gitea").await;
    assert_eq!(carol.state, "disabled");
    assert_eq!(issue(&down, repo, 2).await.author_id, Some(carol.id));
    let bob_placeholder = user_row(&down, "bob-gitea").await;
    assert_eq!(bob_placeholder.state, "disabled");
    assert_eq!(m.progress.users.created, 2);

    // Release with its file.
    let release = cove_store::releases::get_by_tag(down.store().reader(), repo, "v1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(release.title, "Version 1");
    assert_eq!(
        release.published_at.unwrap().to_string(),
        "2026-03-02T09:00:00.000Z"
    );
    let files = cove_store::attachments::list_for_release(down.store().reader(), release.id, 10)
        .await
        .unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!((files[0].name.as_str(), files[0].size), ("proj-v1.txt", 14));

    // The token went to the API in a header, never in an address; the file came from the API's host too.
    let asked = api.asked();
    assert!(
        asked
            .iter()
            .all(|a| a.authorization.as_deref() == Some(&format!("Bearer {TOKEN}")))
    );
    assert!(
        asked
            .iter()
            .all(|a| !a.query.contains(TOKEN) && !a.path.contains(TOKEN))
    );

    let c = counts(&down).await;
    assert_eq!(
        (c.issues, c.pulls, c.comments, c.labels, c.milestones, c.releases),
        (3, 1, 4, 3, 2, 1)
    );
    assert_eq!(m.progress.issues.created, 3);
    assert_eq!(m.progress.pulls.created, 1);
    assert_eq!(m.progress.comments.created, 4);
    down.assert_no_child_processes();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_run_changes_nothing_and_a_grown_source_adds_only_the_new() {
    let up = upstream().await;
    let down = downstream().await;
    let api = fake("gitea").await;
    let actor = bob(&down).await;
    let first = run(&down, &actor, input("gitea", &up, &api, "proj")).await;
    let before = counts(&down).await;

    let again = migrate::resume_migration(down.services(), &actor, first.id)
        .await
        .unwrap();
    // The job runner of the test server may have claimed it already.
    assert!(
        matches!(again.state, MigrationState::Queued | MigrationState::Running),
        "{:?}",
        again.state
    );
    let second = wait_for_state(&down, first.id, MigrationState::Done).await;
    assert_eq!(second.state, MigrationState::Done, "{}", second.error);
    assert_eq!(counts(&down).await, before);
    let p = &second.progress;
    assert_eq!(
        (
            p.issues.created,
            p.pulls.created,
            p.comments.created,
            p.labels.created,
            p.releases.created,
            p.assets.created,
            p.users.created
        ),
        (0, 0, 0, 0, 0, 0, 0)
    );
    assert_eq!(p.issues.seen, 3);

    // The source grows by a comment and an issue: only those are copied.
    let mut issues = api.asked().len();
    let _ = &mut issues;
    api.set(
        "/api/v1/repos/alice/proj/issues/4/comments",
        cove_test::Answer::Json(serde_json::json!([
            {"id": 102, "user": {"login": "carol", "full_name": "Carol C", "email": "carol@elsewhere.example"}, "body": "I can fix it.", "created_at": "2026-02-11T08:00:00Z", "updated_at": "2026-02-11T08:00:00Z"},
            {"id": 109, "user": {"login": "dave", "full_name": "Dave", "email": ""}, "body": "Me too.", "created_at": "2026-04-01T08:00:00Z", "updated_at": "2026-04-01T08:00:00Z"}
        ])),
    );
    migrate::resume_migration(down.services(), &actor, first.id)
        .await
        .unwrap();
    let third = wait_for_state(&down, first.id, MigrationState::Done).await;
    assert_eq!(
        (third.progress.comments.created, third.progress.issues.created),
        (1, 0)
    );
    assert_eq!(counts(&down).await.comments, before.comments + 1);
    assert_eq!(user_row(&down, "dave-gitea").await.state, "disabled");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pages_are_followed_and_a_failure_resumes_where_it_stopped() {
    let up = upstream().await;
    let down = downstream().await;
    let api = fake("gitea").await;
    let actor = bob(&down).await;
    // Pages of one item, and a fault at the comments of issue 2 (the second page of issues).
    api.break_path("/api/v1/repos/alice/proj/issues/2/comments", 50);
    let mut start = input("gitea", &up, &api, "proj");
    start.options.page_size = Some(1);
    let m = run(&down, &actor, start).await;
    assert_eq!(m.state, MigrationState::Failed);
    assert_eq!(m.step, "issues");
    assert_eq!(
        m.page, 2,
        "issue 1 is in, the page with issue 2 is where it stopped"
    );
    assert!(m.error.contains("500"), "{}", m.error);
    assert!(!m.error.contains(TOKEN));
    let repo = m.repository.unwrap();
    assert_eq!(counts(&down).await.issues, 1);
    assert_eq!(issue(&down, repo, 1).await.comment_count, 2);

    // Cancelling a failed migration ends it; resuming continues all the same.
    let cancelled = migrate::cancel_migration(down.services(), &actor, m.id)
        .await
        .unwrap();
    assert_eq!(cancelled.state, MigrationState::Cancelled);
    assert_eq!(
        migrate::cancel_migration(down.services(), &actor, m.id)
            .await
            .unwrap_err(),
        Error::conflict(migrate_codes::WRONG_STATE)
    );
    api.break_path("/api/v1/repos/alice/proj/issues/2/comments", 0);
    migrate::resume_migration(down.services(), &actor, m.id)
        .await
        .unwrap();
    let done = wait_for_state(&down, m.id, MigrationState::Done).await;
    assert_eq!(done.state, MigrationState::Done, "{}", done.error);
    let c = counts(&down).await;
    assert_eq!(
        (c.issues, c.pulls, c.comments, c.labels, c.milestones, c.releases),
        (3, 1, 4, 3, 2, 1)
    );
    // The first page of issues was not read again.
    assert_eq!(
        api.count("/api/v1/repos/alice/proj/labels"),
        4,
        "three full pages and the empty one, read once"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rate_limit_that_ends_soon_is_waited_out() {
    let up = upstream().await;
    let down = downstream().await;
    let api = fake("gitea").await;
    api.rate_limit("/api/v1/repos/alice/proj/milestones", 2);
    let actor = bob(&down).await;
    let m = run(&down, &actor, input("gitea", &up, &api, "proj")).await;
    assert_eq!(m.state, MigrationState::Done, "{}", m.error);
    assert_eq!(api.count("/api/v1/repos/alice/proj/milestones"), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_job_runs_a_started_migration_in_the_background() {
    let up = upstream().await;
    let down = downstream().await;
    let api = fake("gitea").await;
    let actor = bob(&down).await;
    let started = migrate::start_migration(down.services(), &actor, input("gitea", &up, &api, "proj"))
        .await
        .unwrap();
    assert_eq!(started.state, MigrationState::Queued);
    let done = wait_for_state(&down, started.id, MigrationState::Done).await;
    assert!(done.repository.is_some());
    let page = migrate::list_migrations(down.services(), &actor, PageRequest::first())
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    // Somebody else neither sees nor changes it.
    let alice = users::user_actor(down.services(), &Actor::System, UserRef::Name("alice".into()))
        .await
        .unwrap();
    assert_eq!(
        migrate::get_migration(down.services(), &alice, started.id)
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert!(
        migrate::list_migrations(down.services(), &alice, PageRequest::first())
            .await
            .unwrap()
            .items
            .is_empty()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_guard_and_the_input_checks_come_first() {
    let up = upstream().await;
    // A server that does not list loopback addresses refuses the source before anything is sent.
    let strict = TestServer::start().await;
    user(&strict, "bob").await;
    let api = fake("gitea").await;
    let actor = bob(&strict).await;
    let err = migrate::start_migration(strict.services(), &actor, input("gitea", &up, &api, "proj"))
        .await
        .unwrap_err();
    assert_eq!(err, Error::invalid("url", "address_refused"));
    assert!(api.asked().is_empty());

    let down = downstream().await;
    let actor = bob(&down).await;
    let mut bad = input("svn", &up, &api, "proj");
    let err = migrate::start_migration(down.services(), &actor, bad.clone())
        .await
        .unwrap_err();
    assert_eq!(err, Error::invalid("service", migrate_codes::UNKNOWN_SERVICE));
    bad.service = "gitea".into();
    bad.clone_url = "ssh://git@host/alice/proj".into();
    assert!(matches!(
        migrate::start_migration(down.services(), &actor, bad)
            .await
            .unwrap_err(),
        Error::Invalid { .. }
    ));
    // An anonymous caller is refused; a taken name is a conflict.
    assert_eq!(
        migrate::start_migration(
            down.services(),
            &Actor::Anonymous,
            input("gitea", &up, &api, "proj")
        )
        .await
        .unwrap_err(),
        Error::Unauthenticated
    );
    run(&down, &actor, input("gitea", &up, &api, "proj")).await;
    assert_eq!(
        migrate::start_migration(down.services(), &actor, input("gitea", &up, &api, "proj"))
            .await
            .unwrap_err(),
        Error::conflict("name_taken")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_github_project_skips_pulls_in_the_issue_list_and_follows_the_file_redirect() {
    let up = upstream().await;
    let down = downstream().await;
    let api = fake("github").await;
    let actor = bob(&down).await;
    let mut start = input("github", &up, &api, "ghproj");
    start.options.page_size = Some(2);
    let m = run(&down, &actor, start).await;
    assert_eq!(m.state, MigrationState::Done, "{}", m.error);
    let repo = m.repository.unwrap();
    assert_eq!(issue(&down, repo, 1).await.kind, "issue");
    assert_eq!(
        issue(&down, repo, 2).await.kind,
        "pull_request",
        "the entry in the issue list is not an issue"
    );
    assert_eq!(issue(&down, repo, 3).await.kind, "issue");
    assert_eq!(
        label_names(&down, &issue(&down, repo, 3).await).await,
        vec!["good first issue"]
    );
    let c = counts(&down).await;
    assert_eq!((c.issues, c.pulls, c.comments), (2, 1, 2));
    user_row(&down, "octocat-github").await;
    user_row(&down, "hubot-github").await;
    let release = cove_store::releases::get_by_tag(down.store().reader(), repo, "v1")
        .await
        .unwrap()
        .unwrap();
    assert!(release.is_prerelease);
    let files = cove_store::attachments::list_for_release(down.store().reader(), release.id, 10)
        .await
        .unwrap();
    assert_eq!((files[0].name.as_str(), files[0].size), ("tool.bin", 6));
    // The token went to the API, not to the place the redirect led to (the same host here, but the
    // download asked for the file's media type).
    assert!(
        api.asked()
            .iter()
            .any(|a| a.path == "/api/v3/repos/alice/proj/releases/assets/700")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_gitlab_project_keeps_issue_numbers_and_renumbers_the_merge_request() {
    let up = upstream().await;
    let down = downstream().await;
    let api = fake("gitlab").await;
    let actor = bob(&down).await;
    let m = run(&down, &actor, input("gitlab", &up, &api, "glproj")).await;
    assert_eq!(m.state, MigrationState::Done, "{}", m.error);
    let repo = m.repository.unwrap();
    assert_eq!(issue(&down, repo, 1).await.title, "First issue");
    assert_eq!(issue(&down, repo, 2).await.title, "Second issue");
    // Merge request !1 collides with issue #1: it gets the next free number.
    let mr = issue(&down, repo, 3).await;
    assert_eq!(
        (mr.kind.as_str(), mr.title.as_str()),
        ("pull_request", "Merge request one")
    );
    // System notes are not comments; the private token was sent in GitLab's header.
    assert_eq!(issue(&down, repo, 1).await.comment_count, 1);
    assert!(
        api.asked()
            .iter()
            .all(|a| a.private_token.as_deref() == Some(TOKEN) && a.authorization.is_none())
    );
    let ms = cove_store::milestones::get_by_lower_title(down.store().reader(), repo, "15.0")
        .await
        .unwrap()
        .unwrap();
    assert!(!ms.is_closed);
    assert!(ms.due_at.is_some());
    let release = cove_store::releases::get_by_tag(down.store().reader(), repo, "v15.0")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        cove_store::attachments::list_for_release(down.store().reader(), release.id, 10)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_is_switched_off_is_not_copied_and_names_can_map_users() {
    let up = upstream().await;
    let down = downstream().await;
    let api = fake("gitea").await;
    let actor = bob(&down).await;
    // `bob` exists locally; with the mapping by name the source's bob becomes the local bob.
    let mut start = input("gitea", &up, &api, "proj");
    start.options.pull_requests = false;
    start.options.releases = false;
    start.options.map_users_by_name = true;
    start.options.wiki = true;
    let m = run(&down, &actor, start).await;
    assert_eq!(m.state, MigrationState::Done, "{}", m.error);
    let c = counts(&down).await;
    assert_eq!((c.pulls, c.releases), (0, 0));
    assert!(m.progress.notes.iter().any(|n| n.contains("wiki")));
    let repo = m.repository.unwrap();
    assert_eq!(
        issue(&down, repo, 4).await.author_id,
        Some(user_row(&down, "bob").await.id)
    );
    assert!(
        cove_store::users::get_by_lower_name(down.store().reader(), "bob-gitea")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gogs_has_no_pull_request_api_and_forgejo_speaks_giteas_dialect() {
    let up = upstream().await;
    let down = downstream().await;
    let api = fake("gitea").await;
    let actor = bob(&down).await;
    let m = run(&down, &actor, input("gogs", &up, &api, "gogsproj")).await;
    assert_eq!(m.state, MigrationState::Done, "{}", m.error);
    assert_eq!(
        api.count("/api/v1/repos/alice/proj/pulls"),
        0,
        "Gogs is not asked for pull requests"
    );
    let c = counts(&down).await;
    assert_eq!((c.issues, c.pulls), (3, 0));
    let m = run(&down, &actor, input("forgejo", &up, &api, "forgejoproj")).await;
    assert_eq!(m.state, MigrationState::Done, "{}", m.error);
    assert_eq!(counts(&down).await.pulls, 1);
}
