//! E14.11 through E14.13 through a real server: the administration area (dashboard, users, organizations,
//! repositories, instance settings, jobs, scheduled tasks, log, tool calls) and its authorization matrix:
//! every `/-/admin` route is listed below with what an anonymous visitor, an ordinary user and an
//! administrator get, and a test compares the list with the routes the source declares.

use cove_core::orgs::{self, CreateOrganization};
use cove_core::repos::{self, CreateRepository, RepoRef, Visibility};
use cove_core::users::{self, CreateUser, Password, UserRef};
use cove_core::{Actor, Ctx};
use cove_test::{TestClient, TestServer};

const PASSWORD: &str = "a long setup passphrase";

async fn user(ctx: &Ctx, name: &str) {
    let input = CreateUser {
        name: name.to_owned(),
        email: format!("{name}@example.com"),
        password: Some(Password::new(PASSWORD)),
        ..Default::default()
    };
    users::create_user(ctx, &Actor::System, input).await.unwrap();
}

async fn sign_in(server: &TestServer, login: &str) -> TestClient {
    let client = server.client();
    client
        .submit_form(
            "/user/login",
            "/user/login",
            &[("login", login), ("password", PASSWORD), ("redirect_to", "/")],
        )
        .await
        .assert_status(303);
    client
}

async fn world() -> TestServer {
    let server = TestServer::start().await;
    let ctx = server.services();
    let admin = CreateUser {
        name: "root".into(),
        email: "root@example.com".into(),
        password: Some(Password::new(PASSWORD)),
        ..Default::default()
    };
    users::bootstrap_admin(ctx, &Actor::System, admin).await.unwrap();
    for name in ["alice", "bob"] {
        user(ctx, name).await;
    }
    orgs::create_organization(
        ctx,
        &Actor::System,
        CreateOrganization {
            name: "acme".into(),
            owner: Some(UserRef::Name("alice".into())),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    for (owner, name) in [("alice", "demo"), ("alice", "other"), ("acme", "tools")] {
        let input = CreateRepository {
            owner: Some(UserRef::Name(owner.to_owned())),
            name: name.to_owned(),
            visibility: Visibility::Public,
            ..Default::default()
        };
        repos::create_repository(ctx, &Actor::System, input)
            .await
            .unwrap();
    }
    server
}

// ---- The authorization matrix ----------------------------------------------------------------------------

/// Every administration route: (method, path with example values, whether the resource of the example exists). A visitor who is not signed in is sent
/// to the sign-in page, a signed-in user who is no administrator gets 404 (403 at the security log), an administrator gets anything
/// but 404 or 403 (a form that needs input answers 400 or 422 or redirects).
const ROUTES: &[(&str, &str, bool)] = &[
    ("GET", "/-/admin", true),
    ("GET", "/-/admin/users", true),
    ("POST", "/-/admin/users", true),
    ("GET", "/-/admin/users/new", true),
    ("POST", "/-/admin/users/batch", true),
    ("GET", "/-/admin/users/bob", true),
    ("POST", "/-/admin/users/bob", true),
    ("POST", "/-/admin/users/bob/disable", true),
    ("POST", "/-/admin/users/bob/enable", true),
    ("POST", "/-/admin/users/bob/delete", true),
    ("POST", "/-/admin/users/bob/cancel-deletion", true),
    ("GET", "/-/admin/orgs", true),
    ("GET", "/-/admin/repos", true),
    ("POST", "/-/admin/repos/batch", true),
    ("GET", "/-/admin/repos/1", true),
    ("POST", "/-/admin/repos/1", true),
    ("POST", "/-/admin/repos/999999/delete", false),
    ("GET", "/-/admin/settings", true),
    ("POST", "/-/admin/settings", true),
    ("GET", "/-/admin/jobs", true),
    ("POST", "/-/admin/jobs/999999/retry", false),
    ("POST", "/-/admin/jobs/999999/delete", false),
    ("GET", "/-/admin/tasks", true),
    ("POST", "/-/admin/tasks/run", true),
    ("GET", "/-/admin/logs", true),
    ("GET", "/-/admin/tool-calls", true),
    ("GET", "/-/admin/security-log", true),
    ("GET", "/-/admin/auth", true),
    ("GET", "/-/admin/auth/new", true),
    ("POST", "/-/admin/auth", true),
    ("POST", "/-/admin/auth/local-passwords", true),
    ("GET", "/-/admin/auth/999999", false),
    ("POST", "/-/admin/auth/999999", false),
    ("POST", "/-/admin/auth/999999/test", false),
    ("POST", "/-/admin/auth/999999/sync", false),
    ("POST", "/-/admin/auth/999999/enable", false),
    ("POST", "/-/admin/auth/999999/disable", false),
    ("POST", "/-/admin/auth/999999/up", false),
    ("POST", "/-/admin/auth/999999/down", false),
    ("POST", "/-/admin/auth/999999/delete", false),
];

async fn call(client: &TestClient, signed_in: bool, method: &str, path: &str) -> u16 {
    if method == "GET" {
        client.get(path).await.status()
    } else {
        let page = if signed_in {
            "/user/settings"
        } else {
            "/user/login"
        };
        client.submit_form(page, path, &[]).await.status()
    }
}

#[tokio::test]
async fn every_administration_route_is_for_administrators_only() {
    let server = world().await;
    let anonymous = server.client();
    let bob = sign_in(&server, "bob").await;
    let root = sign_in(&server, "root").await;
    for (method, path, _) in ROUTES {
        let status = call(&anonymous, false, method, path).await;
        assert!(
            matches!(status, 303 | 401 | 403 | 404),
            "anonymous {method} {path}: {status}"
        );
        assert_ne!(status, 200, "anonymous {method} {path}");
        let status = call(&bob, true, method, path).await;
        // Pages of the administration answer 404 (they do not exist for others); the older security log
        // answers 403.
        assert!(matches!(status, 403 | 404), "user {method} {path}: {status}");
    }
    // The administrator's calls come last: some of them disable the example user.
    for (method, path, exists) in ROUTES {
        let status = call(&root, true, method, path).await;
        assert!(
            !matches!(status, 403 | 500),
            "administrator {method} {path}: {status}"
        );
        // A route that exists answers an administrator with anything but "not found".
        assert_eq!(status == 404, !exists, "administrator {method} {path}: {status}");
    }
    // The menu offers the administration to administrators only.
    root.get_page("/").await.assert_exists("#admin-link");
    bob.get_page("/").await.assert_missing("#admin-link");
}

/// The routes the source declares are the routes of the table.
#[test]
fn the_table_lists_every_route_the_source_declares() {
    let mut declared = Vec::new();
    for file in [
        "admin.rs",
        "admin_system.rs",
        "auth_sources.rs",
        "security_log.rs",
    ] {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/pages")
            .join(file);
        let source = std::fs::read_to_string(path).unwrap();
        for line in source.lines().filter(|l| l.contains(".route(\"/-/admin")) {
            let start = line.find('"').unwrap() + 1;
            let end = start + line[start..].find('"').unwrap();
            declared.push(line[start..end].to_owned());
        }
    }
    assert!(declared.len() > 25, "found {}", declared.len());
    // `/-/admin/users/{name}` matches `/-/admin/users/bob`, `{id}` a number.
    let matches = |template: &str, concrete: &str| {
        let t: Vec<&str> = template.split('/').collect();
        let c: Vec<&str> = concrete.split('/').collect();
        t.len() == c.len()
            && t.iter()
                .zip(&c)
                .all(|(t, c)| (t.starts_with('{') && t.ends_with('}')) || t == c)
    };
    for template in &declared {
        assert!(
            ROUTES.iter().any(|(_, path, _)| matches(template, path)),
            "the route {template} is not in the authorization table"
        );
    }
}

// ---- The pages -------------------------------------------------------------------------------------------

#[tokio::test]
async fn the_dashboard_shows_version_uptime_counts_and_storage() {
    let server = world().await;
    let root = sign_in(&server, "root").await;
    let page = root.get_page("/-/admin").await;
    page.assert_text("#fact-version", env!("CARGO_PKG_VERSION"));
    page.assert_text("#fact-users", "3");
    page.assert_text("#fact-orgs", "1");
    page.assert_text("#fact-repos", "3");
    page.assert_exists("#fact-uptime");
    page.assert_exists("#fact-storage-repos");
    page.assert_exists("#fact-storage-database");
    page.assert_exists("#fact-jobs-dead");
    page.assert_exists("#admin-nav a[href=\"/-/admin/users\"]");
}

#[tokio::test]
async fn users_are_listed_searched_created_changed_disabled_and_deleted() {
    let server = world().await;
    let root = sign_in(&server, "root").await;
    let page = root.get_page("/-/admin/users").await;
    page.assert_count(".user-row", 3);
    root.get_page("/-/admin/users?q=al")
        .await
        .assert_count(".user-row", 1);

    // Create.
    let created = root
        .submit_form(
            "/-/admin/users/new",
            "/-/admin/users",
            &[
                ("name", "carol"),
                ("email", "carol@example.com"),
                ("password", "another long passphrase"),
            ],
        )
        .await;
    created.assert_status(303);
    assert_eq!(created.location(), Some("/-/admin/users/carol?saved=created"));
    let refused = root
        .submit_form(
            "/-/admin/users/new",
            "/-/admin/users",
            &[("name", "carol"), ("email", "carol2@example.com")],
        )
        .await;
    refused.assert_status(422);
    refused.page().assert_exists(".field-error");

    // Change, disable, enable.
    root.submit_form(
        "/-/admin/users/carol",
        "/-/admin/users/carol",
        &[
            ("display_name", "Carol C"),
            ("email", "carol@example.com"),
            ("is_admin", "1"),
        ],
    )
    .await
    .assert_status(303);
    let page = root.get_page("/-/admin/users/carol?saved=1").await;
    page.assert_exists("#saved");
    page.assert_exists("input[name=is_admin][checked]");
    root.submit_form("/-/admin/users/carol", "/-/admin/users/carol/disable", &[])
        .await
        .assert_status(303);
    root.get_page("/-/admin/users/carol")
        .await
        .assert_exists("#enable-user");
    root.submit_form("/-/admin/users/carol", "/-/admin/users/carol/enable", &[])
        .await
        .assert_status(303);

    // Delete schedules the deletion, and it can be cancelled.
    root.submit_form("/-/admin/users/carol", "/-/admin/users/carol/delete", &[])
        .await
        .assert_status(303);
    let page = root.get_page("/-/admin/users/carol").await;
    page.assert_exists("#deletion-due");
    root.submit_form(
        "/-/admin/users/carol",
        "/-/admin/users/carol/cancel-deletion",
        &[],
    )
    .await
    .assert_status(303);
    root.get_page("/-/admin/users/carol")
        .await
        .assert_missing("#deletion-due");

    // Batch: nothing picked, no confirmation, then disable two.
    root.submit_form("/-/admin/users", "/-/admin/users/batch", &[("action", "disable")])
        .await
        .assert_status(422);
    root.submit_form(
        "/-/admin/users",
        "/-/admin/users/batch",
        &[("action", "delete"), ("name", "bob")],
    )
    .await
    .assert_status(422);
    let batch = root
        .submit_form(
            "/-/admin/users",
            "/-/admin/users/batch",
            &[
                ("action", "disable"),
                ("name", "alice"),
                ("name", "bob"),
                ("name", "nobody"),
            ],
        )
        .await;
    assert_eq!(batch.location(), Some("/-/admin/users?done=2&failed=1"));
    root.get_page("/-/admin/users?done=2&failed=1")
        .await
        .assert_exists("#batch-result");
    // alice and bob cannot sign in any more.
    let denied = server.client();
    denied
        .submit_form(
            "/user/login",
            "/user/login",
            &[("login", "bob"), ("password", PASSWORD), ("redirect_to", "/")],
        )
        .await
        .assert_status(403);
}

#[tokio::test]
async fn organizations_are_listed_with_their_owners() {
    let server = world().await;
    let root = sign_in(&server, "root").await;
    let page = root.get_page("/-/admin/orgs").await;
    page.assert_count(".org-row", 1);
    assert!(page.text(".org-row[data-org=\"acme\"]").contains("alice"));
    root.get_page("/-/admin/orgs?q=zzz")
        .await
        .assert_exists("#orgs-empty");
}

#[tokio::test]
async fn repositories_are_listed_with_sizes_limited_and_deleted() {
    let server = world().await;
    let root = sign_in(&server, "root").await;
    let page = root.get_page("/-/admin/repos").await;
    page.assert_count(".repo-row", 3);
    assert!(page.text(".repo-row[data-repo=\"acme/tools\"]").contains("acme"));
    assert!(page.text(".repo-row[data-repo=\"alice/demo\"]").contains("0 B"));
    root.get_page("/-/admin/repos?owner=acme")
        .await
        .assert_count(".repo-row", 1);
    root.get_page("/-/admin/repos?q=de")
        .await
        .assert_count(".repo-row", 1);

    // The size limit of one repository.
    let id = repos::get_repository(server.services(), &Actor::System, RepoRef::name("alice", "demo"))
        .await
        .unwrap()
        .id
        .get();
    let path = format!("/-/admin/repos/{id}");
    root.submit_form(&path, &path, &[("size_limit_mb", "50")])
        .await
        .assert_status(303);
    root.get_page(&format!("{path}?saved=1"))
        .await
        .assert_exists("#saved");
    assert!(
        root.get_page("/-/admin/repos")
            .await
            .text(".repo-row[data-repo=\"alice/demo\"]")
            .contains("50 MB")
    );
    root.submit_form(&path, &path, &[("size_limit_mb", "lots")])
        .await
        .assert_status(422);

    // Batch delete needs the confirmation.
    let other = repos::get_repository(server.services(), &Actor::System, RepoRef::name("alice", "other"))
        .await
        .unwrap()
        .id
        .get()
        .to_string();
    root.submit_form(
        "/-/admin/repos",
        "/-/admin/repos/batch",
        &[("action", "delete"), ("id", &other)],
    )
    .await
    .assert_status(422);
    let done = root
        .submit_form(
            "/-/admin/repos",
            "/-/admin/repos/batch",
            &[
                ("action", "delete"),
                ("id", &other),
                ("id", "424242"),
                ("confirm", "1"),
            ],
        )
        .await;
    assert_eq!(done.location(), Some("/-/admin/repos?done=1&failed=1"));
    root.get_page("/-/admin/repos").await.assert_count(".repo-row", 2);
}

#[tokio::test]
async fn runtime_settings_are_edited_and_fixed_ones_are_read_only_with_their_source() {
    let server = world().await;
    let root = sign_in(&server, "root").await;
    let page = root.get_page("/-/admin/settings").await;
    page.assert_exists("input[name=toolset][value=repositories][checked]");
    page.assert_exists("#fixed-settings tr[data-key=\"http.listen\"]");
    // Fixed values are shown, never as inputs.
    page.assert_missing("#fixed-settings input");
    assert!(
        !page
            .text("#fixed-settings tr[data-key=\"http.listen\"]")
            .is_empty()
    );

    root.submit_form(
        "/-/admin/settings",
        "/-/admin/settings",
        &[
            ("require_sign_in", "1"),
            ("two_factor_external", "all"),
            ("repository_trash_days", "3"),
            ("audit_retention_days", "30"),
            ("max_repositories_per_user", "5"),
            ("max_repository_size_mb", "100"),
            ("max_push_file_size_mb", "10"),
            ("max_upload_size_mb", "2"),
            ("toolset", "instance"),
            ("toolset", "code"),
        ],
    )
    .await
    .assert_status(303);
    let settings = cove_core::instance::get_instance_settings(server.services(), &Actor::System)
        .await
        .unwrap();
    assert!(settings.require_sign_in);
    assert_eq!(settings.max_repositories_per_user, 5);
    assert_eq!(settings.max_push_file_size_mb, 10);
    assert_eq!(settings.mcp_default_toolsets, ["instance", "code"]);
    assert_eq!(settings.two_factor_external.as_str(), "all");
    let page = root.get_page("/-/admin/settings?saved=1").await;
    page.assert_exists("#saved");
    page.assert_exists("input[name=require_sign_in][checked]");
    page.assert_exists("input[name=max_upload_size_mb][value=\"2\"]");

    // A bad number changes nothing.
    root.submit_form(
        "/-/admin/settings",
        "/-/admin/settings",
        &[("max_upload_size_mb", "many")],
    )
    .await
    .assert_status(422);
    assert_eq!(
        cove_core::instance::get_instance_settings(server.services(), &Actor::System)
            .await
            .unwrap()
            .max_upload_size_mb,
        2
    );
}

#[tokio::test]
async fn jobs_are_listed_retried_and_deleted() {
    use cove_core::jobs::NewJob;
    let server = world().await;
    let ctx = server.services();
    // A job far in the future stays pending.
    cove_core::jobs::enqueue(
        ctx,
        &Actor::System,
        &NewJob::new("test.later").run_at(cove_core::Timestamp::from_unix_millis(
            ctx.now().as_unix_millis() + 86_400_000,
        )),
    )
    .await
    .unwrap();
    let root = sign_in(&server, "root").await;
    let page = root.get_page("/-/admin/jobs").await;
    page.assert_exists("#job-counts li[data-name=\"test.later\"][data-state=\"pending\"]");
    page.assert_count(".job-row", 1);
    root.get_page("/-/admin/jobs?state=dead")
        .await
        .assert_count(".job-row", 0);
    let id = page.attr(".job-row", "data-job").unwrap();
    // A pending job cannot be retried but can be deleted.
    assert_eq!(page.html(".job-row form[action$=\"/retry\"]").len(), 0);
    root.submit_form("/-/admin/jobs", &format!("/-/admin/jobs/{id}/delete"), &[])
        .await
        .assert_status(303);
    root.get_page("/-/admin/jobs").await.assert_count(".job-row", 0);
    root.submit_form("/-/admin/jobs", "/-/admin/jobs/999999/delete", &[])
        .await
        .assert_status(404);
}

#[tokio::test]
async fn scheduled_tasks_run_now_and_the_log_and_tool_calls_are_shown() {
    let server = world().await;
    let ctx = server.services();
    let root = sign_in(&server, "root").await;
    // The scheduler creates the row of its task at its first pass (within a second of the start).
    let mut page = root.get_page("/-/admin/tasks").await;
    for _ in 0..50 {
        if page.exists(".task-row") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        page = root.get_page("/-/admin/tasks").await;
    }
    let task = page.attr(".task-row", "data-task").expect("a scheduled task");
    let run = root
        .submit_form("/-/admin/tasks", "/-/admin/tasks/run", &[("task", &task)])
        .await;
    run.assert_status(303);
    root.get_page(run.location().unwrap())
        .await
        .assert_exists("#requested");
    root.submit_form("/-/admin/tasks", "/-/admin/tasks/run", &[("task", "nope")])
        .await
        .assert_status(404);

    // The log shows what the process logged; push one entry to be sure of it.
    cove_core::system::LogBuffer::global().push(cove_core::system::LogEntry {
        at: ctx.now(),
        level: cove_core::system::LogLevel::Warn,
        target: "admin_test".into(),
        message: "a marker entry".into(),
    });
    let page = root.get_page("/-/admin/logs?level=warn").await;
    assert!(page.text("#logs").contains("a marker entry"));
    page.assert_exists(".log-row[data-level=\"warn\"]");

    // The trail of tool calls.
    cove_core::audit::record_tool_call(
        ctx,
        &Actor::System,
        cove_core::audit::ToolCallRecord {
            actor: cove_core::ActorRef::System,
            tool: "list_repositories".into(),
            target: None,
            outcome: "ok".into(),
            duration: std::time::Duration::from_millis(12),
            arguments: serde_json::Map::new(),
            secret_fields: Vec::new(),
        },
    )
    .await
    .unwrap();
    let page = root.get_page("/-/admin/tool-calls").await;
    page.assert_exists(".call-row[data-tool=\"list_repositories\"]");
    root.get_page("/-/admin/tool-calls?tool=other")
        .await
        .assert_exists("#calls-empty");
}

#[tokio::test]
async fn the_pages_exist_in_german() {
    let server = world().await;
    let root = sign_in(&server, "root").await;
    for path in ["/-/admin", "/-/admin/users", "/-/admin/settings", "/-/admin/jobs"] {
        let response = root
            .send(root.reqwest().get(root.url(path)).header("accept-language", "de"))
            .await;
        response.assert_status(200);
        assert!(response.text().contains("Administration"), "{path}");
        assert!(
            !response.text().contains("admin.nav"),
            "{path}: a missing message"
        );
    }
}
