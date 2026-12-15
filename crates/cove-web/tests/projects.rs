//! E21.3 through a real server: the project lists, the board page, the forms that change a board, the
//! JSON move of the script, permissions and the query budget.

use cove_core::collaborators::{self, AddCollaborator};
use cove_core::issues::{self, CreateIssue};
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

use cove_core::projects::{self, CreateProject, ProjectOwner, Template};

async fn repo_project(w: &World, title: &str) -> projects::Project {
    projects::create_project(
        w.server.services(),
        &w.alice,
        CreateProject {
            owner: ProjectOwner::Repository(RepoRef::name("alice", "demo")),
            title: title.into(),
            description: "About **it**".into(),
            template: Template::BasicKanban,
        },
    )
    .await
    .unwrap()
}

async fn card_ids(w: &World, project: &projects::Project) -> Vec<(String, Vec<i64>)> {
    let board = projects::get_board(w.server.services(), &w.alice, project.id, None)
        .await
        .unwrap();
    board
        .columns
        .iter()
        .map(|c| {
            (
                c.column.title.clone(),
                c.cards.iter().map(|card| card.issue.number).collect(),
            )
        })
        .collect()
}

#[tokio::test]
async fn lists_create_close_reopen_and_delete_a_repository_project() {
    let w = world().await;
    let alice = w.server.client();
    sign_in(&alice, "alice").await;

    let page = alice.get_page("/alice/demo/projects").await;
    page.assert_exists("#empty");
    page.assert_exists("#new-project");
    page.assert_exists("#repo-header");

    let new = alice.get_page("/alice/demo/projects/new").await;
    new.assert_exists("#new-project-form select[name=template]");
    let response = alice
        .submit_form(
            "/alice/demo/projects/new",
            "/alice/demo/projects",
            &[
                ("title", "Roadmap"),
                ("description", "Plan"),
                ("template", "basic_kanban"),
            ],
        )
        .await;
    response.assert_status(303);
    let board = response.header("location").unwrap().to_owned();
    assert!(board.ends_with("?done=created"), "{board}");
    let page = alice.get_page(&board).await;
    page.assert_exists("#board-columns");
    assert_eq!(page.texts(".board-col-head h3"), ["To Do", "In Progress", "Done"]);
    assert!(page.text("#board-notice").contains("created"));

    // An empty title is refused with the field error.
    let response = alice
        .submit_form(
            "/alice/demo/projects/new",
            "/alice/demo/projects",
            &[("title", " ")],
        )
        .await;
    response.assert_status(422);
    response.page().assert_exists("#title-error");

    let page = alice.get_page("/alice/demo/projects").await;
    assert!(page.text("#project-list").contains("Roadmap"));
    let toggle = page
        .attr("#project-list form[action$='/toggle']", "action")
        .unwrap();
    alice
        .submit_form("/alice/demo/projects", &toggle, &[])
        .await
        .assert_status(303);
    alice
        .get_page("/alice/demo/projects")
        .await
        .assert_exists("#empty");
    let closed = alice.get_page("/alice/demo/projects?state=closed").await;
    assert!(closed.text("#project-list").contains("Roadmap"));
    let id = toggle.split('/').rev().nth(1).unwrap().to_owned();
    alice
        .submit_form("/alice/demo/projects", &toggle, &[])
        .await
        .assert_status(303);
    assert!(
        alice
            .get_page("/alice/demo/projects")
            .await
            .text("#project-list")
            .contains("Roadmap")
    );

    // Edit, then delete after the confirmation page.
    alice
        .submit_form(
            &format!("/alice/demo/projects/{id}/edit"),
            &format!("/alice/demo/projects/{id}/edit"),
            &[("title", "Plan 2"), ("description", "")],
        )
        .await
        .assert_status(303);
    let confirm = alice.get_page(&format!("/alice/demo/projects/{id}/delete")).await;
    assert!(confirm.text("#confirm h2").contains("Plan 2"));
    alice
        .submit_form(
            &format!("/alice/demo/projects/{id}/delete"),
            &format!("/alice/demo/projects/{id}/delete"),
            &[],
        )
        .await
        .assert_status(303);
    alice
        .get_page("/alice/demo/projects")
        .await
        .assert_exists("#empty");
    alice
        .get(&format!("/alice/demo/projects/{id}"))
        .await
        .assert_status(404);
}

#[tokio::test]
async fn the_board_changes_through_plain_forms() {
    let w = world().await;
    let ctx = w.server.services();
    let (a, b, c) = (
        open(ctx, &w.alice, "demo", "Alpha").await,
        open(ctx, &w.alice, "demo", "Beta").await,
        open(ctx, &w.alice, "demo", "Gamma").await,
    );
    let project = repo_project(&w, "Roadmap").await;
    let id = project.id.get();
    let base = format!("/alice/demo/projects/{id}");
    let alice = w.server.client();
    sign_in(&alice, "alice").await;

    // Quick add by number, a bad reference and an issue that does not exist.
    for number in [a, b, c] {
        alice
            .submit_form(
                &base,
                &format!("{base}/cards"),
                &[("issue", &format!("#{number}"))],
            )
            .await
            .assert_status(303);
    }
    let response = alice
        .submit_form(&base, &format!("{base}/cards"), &[("issue", "nonsense")])
        .await;
    assert!(response.header("location").unwrap().contains("notice="));
    let page = alice.get_page(&base).await;
    assert_eq!(page.count(".board-card"), 3);
    assert!(page.text(".board-col:first-child .board-cards").contains("Alpha"));
    let todo = projects::get_board(ctx, &w.alice, project.id, None)
        .await
        .unwrap();
    let (todo_id, doing_id) = (todo.columns[0].column.id.get(), todo.columns[1].column.id.get());
    let card_of = |n: i64| {
        todo.columns[0]
            .cards
            .iter()
            .find(|c| c.issue.number == n)
            .unwrap()
            .id
            .get()
    };

    // Down: Alpha goes behind Beta (the buttons carry the neighbours).
    let version = todo.project.version.to_string();
    let (alpha, beta) = (card_of(a), card_of(b));
    let (alpha_s, beta_s, todo_s, doing_s) = (
        alpha.to_string(),
        beta.to_string(),
        todo_id.to_string(),
        doing_id.to_string(),
    );
    alice
        .submit_form(
            &base,
            &format!("{base}/cards/{alpha}/move"),
            &[
                ("place", "down"),
                ("current", &todo_s),
                ("next", &beta_s),
                ("column", &todo_s),
            ],
        )
        .await
        .assert_status(303);
    assert_eq!(card_ids(&w, &project).await[0].1, [b, a, c]);
    // To another column, at the bottom.
    alice
        .submit_form(
            &base,
            &format!("{base}/cards/{alpha}/move"),
            &[("place", "bottom"), ("column", &doing_s)],
        )
        .await
        .assert_status(303);
    assert_eq!(card_ids(&w, &project).await[1].1, [a]);
    let _ = (alpha_s, version);

    // A stale version redirects with the notice; the board says so.
    let response = alice
        .submit_form(
            &base,
            &format!("{base}/cards/{beta}/move"),
            &[("place", "bottom"), ("column", &doing_s), ("if_version", "1")],
        )
        .await;
    let location = response.header("location").unwrap().to_owned();
    assert!(location.contains("notice=stale_board"), "{location}");
    let page = alice.get_page(&location).await;
    assert!(page.text("#board-notice").contains("changed in the meantime"));

    // The move of the script: JSON with the neighbours and the version.
    let current = projects::get_project(ctx, &w.alice, project.id)
        .await
        .unwrap()
        .version
        .to_string();
    let token = alice.csrf_token(&base).await;
    let request = alice
        .reqwest()
        .post(alice.url(&format!("{base}/cards/{beta}/move")))
        .header("x-csrf-token", &token)
        .header("accept", "application/json")
        .form(&[
            ("column", doing_s.as_str()),
            ("above", &alpha.to_string()),
            ("below", ""),
            ("if_version", &current),
        ]);
    let response = alice.send(request).await;
    response.assert_status(200);
    assert!(response.text().contains("\"ok\":true"));
    assert_eq!(card_ids(&w, &project).await[1].1, [a, b]);
    // The same request again is stale now.
    let request = alice
        .reqwest()
        .post(alice.url(&format!("{base}/cards/{beta}/move")))
        .header("x-csrf-token", &token)
        .header("accept", "application/json")
        .form(&[
            ("column", doing_s.as_str()),
            ("above", ""),
            ("below", ""),
            ("if_version", &current),
        ]);
    let response = alice.send(request).await;
    response.assert_status(409);
    assert!(response.text().contains("stale_board"));

    // Columns: add, rename, move left, delete (not the default).
    alice
        .submit_form(
            &base,
            &format!("{base}/columns"),
            &[("title", "Review"), ("color", "#ff8800")],
        )
        .await
        .assert_status(303);
    let page = alice.get_page(&base).await;
    assert_eq!(page.count(".board-col-head h3"), 4);
    assert!(page.source().contains("lc-ff8800"));
    let board = projects::get_board(ctx, &w.alice, project.id, None)
        .await
        .unwrap();
    let review = board.columns[3].column.id.get();
    let review_s = review.to_string();
    let before = board.columns[2].column.id.get().to_string();
    alice
        .submit_form(
            &base,
            &format!("{base}/columns/{review}/move"),
            &[("place", "left"), ("prev", &before)],
        )
        .await
        .assert_status(303);
    let page = alice.get_page(&base).await;
    assert_eq!(page.texts(".board-col-head h3")[2], "Review");
    alice
        .submit_form(
            &base,
            &format!("{base}/columns/{review}/edit"),
            &[("title", "QA"), ("color", "")],
        )
        .await
        .assert_status(303);
    let confirm = alice.get_page(&format!("{base}/columns/{review}/delete")).await;
    assert!(confirm.text("#confirm h2").contains("QA"));
    alice
        .submit_form(&base, &format!("{base}/columns/{review}/delete"), &[])
        .await
        .assert_status(303);
    assert_eq!(alice.get_page(&base).await.count(".board-col-head h3"), 3);
    // The default column cannot be deleted.
    let response = alice
        .submit_form(&base, &format!("{base}/columns/{todo_id}/delete"), &[])
        .await;
    assert!(
        response
            .header("location")
            .unwrap()
            .contains("notice=default_column")
    );
    let _ = review_s;

    // Remove a card.
    alice
        .submit_form(&base, &format!("{base}/cards/{alpha}/remove"), &[])
        .await
        .assert_status(303);
    assert_eq!(alice.get_page(&base).await.count(".board-card"), 2);

    // The text filter works on the server too.
    let page = alice.get_page(&format!("{base}?q=gamma")).await;
    assert_eq!(page.count(".board-card"), 1);
    // The issue page links the board.
    let issue_page = alice.get_page(&format!("/alice/demo/issues/{b}")).await;
    assert_eq!(
        issue_page.attr("#issue-projects a", "href").as_deref(),
        Some(base.as_str())
    );
}

#[tokio::test]
async fn readers_see_the_board_without_controls_and_private_projects_are_not_found() {
    let w = world().await;
    let ctx = w.server.services();
    let n = open(ctx, &w.alice, "demo", "Alpha").await;
    let project = repo_project(&w, "Roadmap").await;
    projects::add_card(
        ctx,
        &w.alice,
        projects::AddCard {
            project: project.id,
            issue: cove_core::issues::IssueRef::new(RepoRef::name("alice", "demo"), n),
            column: None,
            slot: projects::Slot::Bottom,
        },
    )
    .await
    .unwrap();
    let base = format!("/alice/demo/projects/{}", project.id.get());

    // Anonymous and bob read the public repository's board.
    let bob = w.server.client();
    sign_in(&bob, "bob").await;
    for client in [&bob, &w.server.client()] {
        let page = client.get_page(&base).await;
        page.assert_exists(".board-card");
        page.assert_missing("[data-write]");
        page.assert_missing("#add-column");
        page.assert_missing(".board-quick");
        page.assert_missing("#edit-project");
        client
            .get_page("/alice/demo/projects")
            .await
            .assert_missing("#new-project");
    }
    bob.get("/alice/demo/projects/new").await.assert_status(403);
    // A forged form changes nothing.
    let response = bob
        .submit_form(&base, &format!("{base}/columns"), &[("title", "Hack")])
        .await;
    assert!(response.header("location").unwrap().contains("notice=forbidden"));
    assert_eq!(card_ids(&w, &project).await.len(), 3);

    // carol writes the repository and so the board.
    let carol = w.server.client();
    sign_in(&carol, "carol").await;
    carol.get_page(&base).await.assert_exists("[data-write]");

    // A private repository's projects and a user's projects are not found.
    let private = projects::create_project(
        ctx,
        &w.alice,
        CreateProject {
            owner: ProjectOwner::Repository(RepoRef::name("alice", "secret")),
            title: "Hidden".into(),
            description: String::new(),
            template: Template::None,
        },
    )
    .await
    .unwrap();
    bob.get("/alice/secret/projects").await.assert_status(404);
    bob.get(&format!("/alice/secret/projects/{}", private.id.get()))
        .await
        .assert_status(404);
    let mine = projects::create_project(
        ctx,
        &w.alice,
        CreateProject {
            owner: ProjectOwner::User(UserRef::Name("alice".into())),
            title: "Mine".into(),
            description: String::new(),
            template: Template::None,
        },
    )
    .await
    .unwrap();
    bob.get("/alice/-/projects").await.assert_status(404);
    // The URL must name the owner of the project.
    let alice = w.server.client();
    sign_in(&alice, "alice").await;
    alice
        .get(&format!("/alice/demo/projects/{}", mine.id.get()))
        .await
        .assert_status(404);
    let page = alice
        .get_page(&format!("/alice/-/projects/{}", mine.id.get()))
        .await;
    page.assert_exists("[data-write]");
    assert!(
        alice
            .get_page("/alice/-/projects")
            .await
            .text("#project-list")
            .contains("Mine")
    );
}

#[tokio::test]
async fn organization_projects_take_issues_of_its_repositories() {
    let w = world().await;
    let ctx = w.server.services();
    cove_core::orgs::create_organization(
        ctx,
        &w.alice,
        cove_core::orgs::CreateOrganization {
            name: "team".into(),
            visibility: cove_core::orgs::OrgVisibility::Public,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    repos::create_repository(
        ctx,
        &w.alice,
        CreateRepository {
            owner: Some(UserRef::Name("team".into())),
            name: "site".into(),
            visibility: Visibility::Public,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let number = issues::create_issue(
        ctx,
        &w.alice,
        CreateIssue {
            repo: RepoRef::name("team", "site"),
            title: "Org issue".into(),
            body: String::new(),
        },
    )
    .await
    .unwrap()
    .number;
    let alice = w.server.client();
    sign_in(&alice, "alice").await;
    let response = alice
        .submit_form(
            "/org/team/projects/new",
            "/org/team/projects",
            &[("title", "Site"), ("template", "none")],
        )
        .await;
    response.assert_status(303);
    let base = response
        .header("location")
        .unwrap()
        .split('?')
        .next()
        .unwrap()
        .to_owned();
    assert!(base.starts_with("/org/team/projects/"));
    alice
        .submit_form(
            &base,
            &format!("{base}/cards"),
            &[("issue", &format!("site#{number}"))],
        )
        .await
        .assert_status(303);
    let page = alice.get_page(&base).await;
    assert!(page.text(".board-card").contains("team/site#"));
    let bob = w.server.client();
    sign_in(&bob, "bob").await;
    let page = bob.get_page(&base).await;
    page.assert_exists(".board-card");
    page.assert_missing("[data-write]");
}

#[tokio::test]
async fn the_board_page_stays_within_the_query_budget() {
    let w = world().await;
    let ctx = w.server.services();
    let project = repo_project(&w, "Roadmap").await;
    let base = format!("/alice/demo/projects/{}", project.id.get());
    let seed = |from: i64, count: i64| {
        let (ctx, alice, id) = (ctx.clone(), w.alice.clone(), project.id);
        async move {
            for i in from..from + count {
                let number = open(&ctx, &alice, "demo", &format!("Issue {i}")).await;
                projects::add_card(
                    &ctx,
                    &alice,
                    projects::AddCard {
                        project: id,
                        issue: cove_core::issues::IssueRef::new(RepoRef::name("alice", "demo"), number),
                        column: None,
                        slot: projects::Slot::Bottom,
                    },
                )
                .await
                .unwrap();
            }
        }
    };
    seed(0, 3).await;
    // The fan-out of the notifications runs in the background: let it finish before counting.
    w.server.services().events().wait_idle().await;
    let alice = w.server.client();
    sign_in(&alice, "alice").await;
    let paths = [("/alice/demo/projects", 14), (base.as_str(), 16)];
    let mut small = Vec::new();
    for (path, budget) in paths {
        alice.get_page(path).await;
        let (response, queries) = w.server.count_queries(alice.get(path)).await;
        response.assert_status(200);
        assert!(queries <= budget, "{path}: {queries} queries, budget {budget}");
        small.push(queries);
    }
    seed(3, 20).await;
    w.server.services().events().wait_idle().await;
    for ((path, _), before) in paths.iter().zip(small) {
        let (_, queries) = w.server.count_queries(alice.get(path)).await;
        assert_eq!(queries, before, "{path}");
    }
}
