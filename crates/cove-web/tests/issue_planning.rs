//! E10.17 to E10.19 through a real server: the dependencies and time sections of the issue page, the
//! time totals of the milestones page and the bulk form of the issue list.

use cove_core::collaborators::{self, AddCollaborator};
use cove_core::issues::{self, CreateIssue, CreateLabel, CreateMilestone, IssueRef, MilestoneRef};
use cove_core::repos::{self, CreateRepository, RepoRef, Role, Visibility};
use cove_core::tokens::{self, CreateToken};
use cove_core::users::{self, CreateUser, Password, UserRef};
use cove_core::{Actor, Ctx, Scopes};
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

async fn actor(ctx: &Ctx, name: &str) -> Actor {
    let created = tokens::create_token(
        ctx,
        &Actor::System,
        CreateToken {
            user: Some(UserRef::Name(name.to_owned())),
            name: "test".into(),
            scopes: Scopes::parse("all").unwrap(),
            ..CreateToken::default()
        },
    )
    .await
    .unwrap();
    tokens::authenticate_token(ctx, created.secret.expose())
        .await
        .unwrap()
}

async fn sign_in(client: &TestClient, login: &str) {
    client
        .submit_form(
            "/user/login",
            "/user/login",
            &[("login", login), ("password", PASSWORD), ("redirect_to", "/")],
        )
        .await
        .assert_status(303);
}

async fn open(ctx: &Ctx, actor: &Actor, repo: &str, title: &str) -> i64 {
    let input = CreateIssue {
        repo: RepoRef::name("alice", repo),
        title: title.to_owned(),
        body: String::new(),
    };
    issues::create_issue(ctx, actor, input).await.unwrap().number
}

struct World {
    server: TestServer,
    alice: Actor,
}

/// alice owns the public `demo` and the private `secret`; bob reads `demo` only.
async fn world() -> World {
    let server = TestServer::start().await;
    let ctx = server.services();
    let admin = CreateUser {
        name: "root".into(),
        email: "root@example.com".into(),
        password: Some(Password::new(PASSWORD)),
        ..Default::default()
    };
    users::bootstrap_admin(ctx, &Actor::System, admin).await.unwrap();
    for name in ["alice", "bob", "carol"] {
        user(ctx, name).await;
    }
    for (name, visibility) in [("demo", Visibility::Public), ("secret", Visibility::Private)] {
        let input = CreateRepository {
            owner: Some(UserRef::Name("alice".to_owned())),
            name: name.to_owned(),
            visibility,
            ..Default::default()
        };
        repos::create_repository(ctx, &Actor::System, input)
            .await
            .unwrap();
    }
    collaborators::add_collaborator(
        ctx,
        &Actor::System,
        AddCollaborator {
            repo: RepoRef::name("alice", "demo"),
            user: UserRef::Name("carol".into()),
            role: Role::Write,
        },
    )
    .await
    .unwrap();
    let alice = actor(ctx, "alice").await;
    World { server, alice }
}

async fn post(
    client: &TestClient,
    number: i64,
    action: &str,
    fields: &[(&str, &str)],
) -> cove_test::TestResponse {
    let page = format!("/alice/demo/issues/{number}");
    client
        .submit_form(&page, &format!("{page}/{action}"), fields)
        .await
}

#[tokio::test]
async fn the_page_links_issues_across_repositories_and_hides_what_the_viewer_may_not_see() {
    let w = world().await;
    let ctx = w.server.services();
    let one = open(ctx, &w.alice, "demo", "Ship it").await;
    let two = open(ctx, &w.alice, "demo", "Fix the build").await;
    let secret = open(ctx, &w.alice, "secret", "Keys").await;
    let alice = w.server.client();
    sign_in(&alice, "alice").await;

    // Add a blocker in the same repository and one in a private repository.
    post(
        &alice,
        one,
        "dependencies",
        &[
            ("action", "add"),
            ("side", "blocked_by"),
            ("other", &format!("#{two}")),
        ],
    )
    .await
    .assert_status(303);
    post(
        &alice,
        one,
        "dependencies",
        &[
            ("action", "add"),
            ("side", "blocked_by"),
            ("other", &format!("alice/secret#{secret}")),
        ],
    )
    .await
    .assert_status(303);
    let page = alice.get_page(&format!("/alice/demo/issues/{one}")).await;
    page.assert_count("#blocked-by li", 2);
    assert!(page.text("#blocked-by").contains("Fix the build"));
    assert!(page.text("#blocked-by").contains("alice/secret#1"));
    page.assert_exists("#add-dependency");

    // Closing is refused while blockers are open, with the reason on the page.
    let refused = post(&alice, one, "state", &[("action", "close")]).await;
    refused.assert_status(422);
    assert!(refused.page().text("#form-error").contains("open blockers"));

    // A circle is refused.
    let circle = post(
        &alice,
        two,
        "dependencies",
        &[
            ("action", "add"),
            ("side", "blocked_by"),
            ("other", &format!("#{one}")),
        ],
    )
    .await;
    circle.assert_status(422);
    assert!(circle.page().text("#form-error").contains("circle"));

    // A reader sees the visible blocker, counts the hidden one, and has no controls.
    let carol_reader = w.server.client();
    sign_in(&carol_reader, "bob").await;
    let page = carol_reader.get_page(&format!("/alice/demo/issues/{one}")).await;
    page.assert_count("#blocked-by li", 1);
    page.assert_exists("#hidden-blocked-by");
    page.assert_missing("#add-dependency");

    // Removing a link.
    post(
        &alice,
        one,
        "dependencies",
        &[
            ("action", "remove"),
            ("side", "blocked_by"),
            ("other", &format!("alice/demo#{two}")),
        ],
    )
    .await
    .assert_status(303);
    let page = alice.get_page(&format!("/alice/demo/issues/{one}")).await;
    page.assert_count("#blocked-by li", 1);
}

#[tokio::test]
async fn time_is_tracked_on_the_page_and_summed_on_the_milestone() {
    let w = world().await;
    let ctx = w.server.services();
    let one = open(ctx, &w.alice, "demo", "Ship it").await;
    let milestone = issues::create_milestone(
        ctx,
        &w.alice,
        CreateMilestone {
            repo: RepoRef::name("alice", "demo"),
            title: "v1".into(),
            description: String::new(),
            due_at: None,
        },
    )
    .await
    .unwrap();
    issues::set_issue_milestone(
        ctx,
        &w.alice,
        IssueRef::new(RepoRef::name("alice", "demo"), one),
        Some(MilestoneRef::Id(milestone.id)),
    )
    .await
    .unwrap();
    let alice = w.server.client();
    sign_in(&alice, "alice").await;

    let page = alice.get_page(&format!("/alice/demo/issues/{one}")).await;
    page.assert_exists("#stopwatch-start");
    page.assert_exists("#add-time");
    page.assert_exists("#set-estimate");

    post(&alice, one, "time", &[("action", "start")])
        .await
        .assert_status(303);
    let page = alice.get_page(&format!("/alice/demo/issues/{one}")).await;
    page.assert_exists("#stopwatch-stop");
    page.assert_missing("#stopwatch-start");
    post(&alice, one, "time", &[("action", "cancel")])
        .await
        .assert_status(303);

    post(&alice, one, "time", &[("action", "add"), ("duration", "1h 30m")])
        .await
        .assert_status(303);
    post(&alice, one, "time", &[("action", "estimate"), ("duration", "4h")])
        .await
        .assert_status(303);
    let bad = post(&alice, one, "time", &[("action", "add"), ("duration", "soon")]).await;
    bad.assert_status(422);
    let page = alice.get_page(&format!("/alice/demo/issues/{one}")).await;
    assert_eq!(page.text("#time-spent"), "1h 30m");
    assert_eq!(page.text("#time-estimate"), "4h");
    page.assert_count("#time-entries li", 1);

    // The milestone shows the sums.
    let list = alice.get_page("/alice/demo/milestones").await;
    assert!(
        list.text("#milestone-list")
            .contains("1h 30m spent of 4h estimated")
    );
    let show = alice
        .get_page(&format!("/alice/demo/milestones/{}", milestone.id.get()))
        .await;
    assert!(show.text("#milestone-time").contains("1h 30m"));

    // Delete the entry; a writer who is not its author has no button.
    let entry_id = alice
        .get_page(&format!("/alice/demo/issues/{one}"))
        .await
        .attr("#time-entries form input[name=entry]", "value")
        .unwrap();
    let carol = w.server.client();
    sign_in(&carol, "carol").await;
    // Writers only track by default: carol writes `demo`, so she sees the controls but no delete button.
    let page = carol.get_page(&format!("/alice/demo/issues/{one}")).await;
    page.assert_exists("#add-time");
    page.assert_missing("#time-entries form");
    post(&carol, one, "time", &[("action", "delete"), ("entry", &entry_id)])
        .await
        .assert_status(403);
    post(&alice, one, "time", &[("action", "delete"), ("entry", &entry_id)])
        .await
        .assert_status(303);
    let page = alice.get_page(&format!("/alice/demo/issues/{one}")).await;
    assert_eq!(page.text("#time-spent"), "0m");

    // A signed-in reader (bob) has no tracking controls.
    let bob = w.server.client();
    sign_in(&bob, "bob").await;
    let page = bob.get_page(&format!("/alice/demo/issues/{one}")).await;
    page.assert_missing("#add-time");
    page.assert_missing("#stopwatch");
}

#[tokio::test]
async fn the_list_changes_the_ticked_issues_and_reports_what_failed() {
    let w = world().await;
    let ctx = w.server.services();
    let (a, b, c) = (
        open(ctx, &w.alice, "demo", "A").await,
        open(ctx, &w.alice, "demo", "B").await,
        open(ctx, &w.alice, "demo", "C").await,
    );
    issues::create_label(
        ctx,
        &w.alice,
        CreateLabel {
            repo: RepoRef::name("alice", "demo"),
            name: "bug".into(),
            color: "#ff0000".into(),
            description: String::new(),
            exclusive: false,
        },
    )
    .await
    .unwrap();
    let alice = w.server.client();
    sign_in(&alice, "alice").await;

    let page = alice.get_page("/alice/demo/issues").await;
    page.assert_exists("#bulk-form");
    page.assert_count("input.bulk-check", 3);
    // Readers get no checkboxes and no bar.
    let bob = w.server.client();
    sign_in(&bob, "bob").await;
    let page = bob.get_page("/alice/demo/issues").await;
    page.assert_missing("#bulk-form");
    page.assert_missing("input.bulk-check");

    // Label two of the three; the unknown label fails per issue and the notice says so.
    let response = alice
        .submit_form(
            "/alice/demo/issues",
            "/alice/demo/issues/bulk",
            &[
                ("op", "add_label"),
                ("label", "bug"),
                ("number", &a.to_string()),
                ("number", &b.to_string()),
            ],
        )
        .await;
    response.assert_status(303);
    let page = alice.get_page(response.location().unwrap()).await;
    assert!(page.text("#bulk-notice").contains("2 issues changed"));
    let labeled = issues::list_issue_labels(ctx, &w.alice, IssueRef::new(RepoRef::name("alice", "demo"), a))
        .await
        .unwrap();
    assert_eq!(labeled.len(), 1);

    let response = alice
        .submit_form(
            "/alice/demo/issues",
            "/alice/demo/issues/bulk",
            &[("op", "add_label"), ("label", "nope"), ("number", &c.to_string())],
        )
        .await;
    let page = alice.get_page(response.location().unwrap()).await;
    assert!(page.text("#bulk-notice").contains(&format!("#{c}")));

    // Closing through the bar, then nothing selected.
    let response = alice
        .submit_form(
            "/alice/demo/issues",
            "/alice/demo/issues/bulk",
            &[
                ("op", "close"),
                ("reason", "completed"),
                ("number", &a.to_string()),
            ],
        )
        .await;
    assert!(
        alice
            .get_page(response.location().unwrap())
            .await
            .text("#bulk-notice")
            .contains("1 issue changed")
    );
    let response = alice
        .submit_form(
            "/alice/demo/issues",
            "/alice/demo/issues/bulk",
            &[("op", "close")],
        )
        .await;
    assert!(
        alice
            .get_page(response.location().unwrap())
            .await
            .text("#bulk-notice")
            .contains("Select at least one")
    );
}

#[tokio::test]
async fn projects_are_set_on_the_page_filtered_in_the_list_and_added_in_bulk() {
    use cove_core::projects::{self, CreateProject, ProjectOwner, Template};
    let w = world().await;
    let ctx = w.server.services();
    let (a, b, c) = (
        open(ctx, &w.alice, "demo", "A").await,
        open(ctx, &w.alice, "demo", "B").await,
        open(ctx, &w.alice, "demo", "C").await,
    );
    let project = projects::create_project(
        ctx,
        &w.alice,
        CreateProject {
            owner: ProjectOwner::Repository(RepoRef::name("alice", "demo")),
            title: "Roadmap".into(),
            description: String::new(),
            template: Template::BasicKanban,
        },
    )
    .await
    .unwrap();
    let alice = w.server.client();
    sign_in(&alice, "alice").await;

    // The sidebar offers the project; adding shows it with its column.
    let page = alice.get_page(&format!("/alice/demo/issues/{a}")).await;
    page.assert_exists("#add-project");
    post(
        &alice,
        a,
        "project",
        &[("action", "add"), ("project", &project.id.get().to_string())],
    )
    .await
    .assert_status(303);
    let page = alice.get_page(&format!("/alice/demo/issues/{a}")).await;
    assert!(page.text("#issue-projects").contains("Roadmap"));
    assert!(page.text("#issue-projects").contains("To Do"));
    page.assert_missing("#add-project");
    assert!(page.text("main").contains("added this to the project"));

    // Bulk: add B, then the filter finds A and B, and "no project" finds C.
    let response = alice
        .submit_form(
            "/alice/demo/issues",
            "/alice/demo/issues/bulk",
            &[
                ("op", "add_to_project"),
                ("project", &project.id.get().to_string()),
                ("number", &b.to_string()),
            ],
        )
        .await;
    assert!(
        alice
            .get_page(response.location().unwrap())
            .await
            .text("#bulk-notice")
            .contains("1 issue changed")
    );
    let on = alice
        .get_page(&format!("/alice/demo/issues?project={}", project.id.get()))
        .await;
    on.assert_count("input.bulk-check", 2);
    let off = alice.get_page("/alice/demo/issues?project=!none").await;
    off.assert_count("input.bulk-check", 1);
    assert!(off.text("main").contains("C"));
    let _ = c;

    // Removing from the sidebar.
    post(
        &alice,
        a,
        "project",
        &[("action", "remove"), ("project", &project.id.get().to_string())],
    )
    .await
    .assert_status(303);
    let page = alice.get_page(&format!("/alice/demo/issues/{a}")).await;
    page.assert_missing("#issue-projects li");
    page.assert_exists("#add-project");

    // Readers see no controls.
    let bob = w.server.client();
    sign_in(&bob, "bob").await;
    bob.get_page(&format!("/alice/demo/issues/{b}"))
        .await
        .assert_missing("#add-project");
}
