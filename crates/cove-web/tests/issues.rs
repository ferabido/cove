//! E10.10, E10.12 and E10.13 through a real server: the issue list and its filters, the new issue form,
//! the labels and milestones pages, "your issues", access (private repositories, readers and writers) and
//! the query budgets.

use cove_core::collaborators::{self, AddCollaborator};
use cove_core::issues::{
    self, CreateIssue, CreateLabel, CreateMilestone, IssueRef, LabelRef, MilestoneRef, StateReason,
};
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

/// The actor of a user, through a token with every scope.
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

async fn repo(ctx: &Ctx, owner: &str, name: &str, visibility: Visibility) {
    let input = CreateRepository {
        owner: Some(UserRef::Name(owner.to_owned())),
        name: name.to_owned(),
        visibility,
        ..Default::default()
    };
    repos::create_repository(ctx, &Actor::System, input)
        .await
        .unwrap();
}

async fn collaborate(ctx: &Ctx, owner: &str, name: &str, who: &str, role: Role) {
    let input = AddCollaborator {
        repo: RepoRef::name(owner, name),
        user: UserRef::Name(who.to_owned()),
        role,
    };
    collaborators::add_collaborator(ctx, &Actor::System, input)
        .await
        .unwrap();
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

async fn open(ctx: &Ctx, actor: &Actor, owner: &str, name: &str, title: &str, body: &str) -> i64 {
    let input = CreateIssue {
        repo: RepoRef::name(owner, name),
        title: title.to_owned(),
        body: body.to_owned(),
    };
    issues::create_issue(ctx, actor, input).await.unwrap().number
}

fn issue(owner: &str, name: &str, number: i64) -> IssueRef {
    IssueRef::new(RepoRef::name(owner, name), number)
}

async fn label(ctx: &Ctx, actor: &Actor, name: &str, color: &str) {
    let input = CreateLabel {
        repo: RepoRef::name("alice", "demo"),
        name: name.to_owned(),
        color: color.to_owned(),
        description: String::new(),
        exclusive: false,
    };
    issues::create_label(ctx, actor, input).await.unwrap();
}

struct World {
    server: TestServer,
    alice: Actor,
    bob: Actor,
}

/// Users root, alice (owner), bob (writer), carol (reader, via the public repository), dave (no access
/// to the private repository). `alice/demo` is public; `alice/secret` is private.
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
    for name in ["alice", "bob", "carol", "dave"] {
        user(ctx, name).await;
    }
    repo(ctx, "alice", "demo", Visibility::Public).await;
    repo(ctx, "alice", "secret", Visibility::Private).await;
    collaborate(ctx, "alice", "demo", "bob", Role::Write).await;
    let alice = actor(ctx, "alice").await;
    let bob = actor(ctx, "bob").await;
    World { server, alice, bob }
}

fn titles(page: &cove_test::Page) -> Vec<String> {
    page.texts("#issue-list .list-title")
}

#[tokio::test]
async fn the_issue_list_filters_sorts_and_pages_with_everything_in_the_url() {
    let w = world().await;
    let ctx = w.server.services();
    label(ctx, &w.alice, "bug", "#ff0000").await;
    label(ctx, &w.alice, "docs", "#ffff00").await;
    issues::create_milestone(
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
    let one = open(ctx, &w.alice, "alice", "demo", "Crash on start", "stack trace").await;
    let two = open(ctx, &w.bob, "alice", "demo", "Typo in the guide", "").await;
    let three = open(ctx, &w.bob, "alice", "demo", "Third thing", "mentions @alice").await;
    let four = open(ctx, &w.alice, "alice", "demo", "Old news", "").await;
    issues::add_issue_label(
        ctx,
        &w.alice,
        issue("alice", "demo", one),
        LabelRef::Name("bug".into()),
    )
    .await
    .unwrap();
    issues::add_issue_label(
        ctx,
        &w.alice,
        issue("alice", "demo", two),
        LabelRef::Name("docs".into()),
    )
    .await
    .unwrap();
    issues::set_issue_milestone(
        ctx,
        &w.alice,
        issue("alice", "demo", one),
        Some(MilestoneRef::Title("v1".into())),
    )
    .await
    .unwrap();
    issues::add_assignee(
        ctx,
        &w.alice,
        issues::AssigneeChange {
            issue: issue("alice", "demo", three),
            user: UserRef::Name("bob".into()),
        },
    )
    .await
    .unwrap();
    issues::close_issue(
        ctx,
        &w.alice,
        issue("alice", "demo", four),
        StateReason::Completed,
    )
    .await
    .unwrap();
    let client = w.server.client();

    // Anonymous visitors read a public repository's list: tabs with counters, chips, assignees.
    let page = client.get_page("/alice/demo/issues").await;
    page.assert_exists("#repo-header .badge")
        .assert_count("#issue-list .issue-list > li", 3)
        .assert_missing("#new-issue");
    assert_eq!(page.text("#tab-open .counter"), "3");
    assert_eq!(page.text("#tab-closed .counter"), "1");
    assert_eq!(
        titles(&page),
        ["Third thing", "Crash on start", "Typo in the guide"]
    );
    assert_eq!(
        page.attr("#issue-list a.list-title", "href").as_deref(),
        Some(format!("/alice/demo/issues/{three}").as_str())
    );
    page.assert_exists(".label-chip.lc-ff0000")
        .assert_exists("img[src='/-/avatar/bob']")
        .assert_exists("link[href^='/-/labels.css?c=']");
    let css = client.get("/-/labels.css?c=ff0000&c=ffff00").await;
    css.assert_status(200);
    assert!(
        css.text()
            .contains(".lc-ff0000{background:#ff0000;border-color:#ff0000;color:#000000}")
    );
    assert!(css.text().contains(".lc-ffff00{") && css.text().contains("color:#000000"));
    client.get("/-/labels.css?c=zzz").await.assert_status(400);

    // Filters: labels, milestone, assignee, author, mentioned, text, state, sort.
    let by_label = client.get_page("/alice/demo/issues?label=bug").await;
    assert_eq!(titles(&by_label), ["Crash on start"]);
    assert_eq!(by_label.text("#tab-open .counter"), "1");
    assert!(
        by_label
            .attr("#tab-closed", "href")
            .unwrap()
            .contains("label=bug")
    );
    assert_eq!(
        by_label.attr("input[name=label][checked]", "value").as_deref(),
        Some("bug")
    );
    assert_eq!(
        titles(&client.get_page("/alice/demo/issues?milestone=v1").await),
        ["Crash on start"]
    );
    assert_eq!(
        titles(&client.get_page("/alice/demo/issues?milestone=!none").await),
        ["Third thing", "Typo in the guide"]
    );
    assert_eq!(
        titles(&client.get_page("/alice/demo/issues?assignee=bob").await),
        ["Third thing"]
    );
    assert_eq!(
        titles(&client.get_page("/alice/demo/issues?no_assignee=1").await),
        ["Crash on start", "Typo in the guide"]
    );
    assert_eq!(
        titles(&client.get_page("/alice/demo/issues?author=alice").await),
        ["Crash on start"]
    );
    assert_eq!(
        titles(&client.get_page("/alice/demo/issues?mentioned=alice").await),
        ["Third thing"]
    );
    assert_eq!(
        titles(&client.get_page("/alice/demo/issues?q=gui").await),
        ["Typo in the guide"]
    );
    assert_eq!(
        titles(&client.get_page("/alice/demo/issues?state=closed").await),
        ["Old news"]
    );
    assert_eq!(
        titles(&client.get_page("/alice/demo/issues?sort=created-asc").await),
        ["Crash on start", "Typo in the guide", "Third thing"]
    );
    let none = client.get_page("/alice/demo/issues?q=zzzz").await;
    none.assert_exists("#empty").assert_exists("#clear-filters");

    // Cursor pages: 25 per page, the state of the filters stays in the links.
    let w2 = world().await;
    let ctx2 = w2.server.services();
    for i in 0..27 {
        open(ctx2, &w2.alice, "alice", "demo", &format!("Issue {i:02}"), "").await;
    }
    let client2 = w2.server.client();
    let first = client2.get_page("/alice/demo/issues?sort=created-asc").await;
    first
        .assert_count("#issue-list .issue-list > li", 25)
        .assert_missing("#pager a[href='/alice/demo/issues?sort=created-asc'] + a");
    let next = first.attr("#next-page", "href").expect("a next page");
    assert!(
        next.contains("cursor=") && next.contains("sort=created-asc"),
        "{next}"
    );
    let second = client2.get_page(&next).await;
    second
        .assert_count("#issue-list .issue-list > li", 2)
        .assert_missing("#next-page");
    assert_eq!(titles(&second), ["Issue 25", "Issue 26"]);
    client2
        .get_page("/alice/demo/issues?sort=created-asc&cursor=garbage")
        .await
        .assert_count("#issue-list .issue-list > li", 25);
    // A cursor of another sort falls back to the first page, too.
    client2
        .get_page(&format!(
            "{}&sort=created-desc",
            next.replace("sort=created-asc", "")
        ))
        .await
        .assert_count("#issue-list .issue-list > li", 25);
}

#[tokio::test]
async fn access_to_the_issue_pages() {
    let w = world().await;
    let ctx = w.server.services();
    open(ctx, &w.alice, "alice", "secret", "Hidden", "")
        .await
        .to_string();
    // The private repository: not found for those without access, whatever the page.
    let dave = w.server.client();
    sign_in(&dave, "dave").await;
    for path in [
        "/alice/secret/issues",
        "/alice/secret/issues/new",
        "/alice/secret/labels",
        "/alice/secret/milestones",
        "/alice/secret/milestones/1",
    ] {
        assert_eq!(dave.get(path).await.status(), 404, "{path}");
    }
    let anonymous = w.server.client();
    for path in ["/alice/secret/issues", "/alice/secret/labels"] {
        let status = anonymous.get(path).await.status();
        assert!(status == 404 || status == 303, "{path}: {status}");
    }
    // The issues unit switched off: not found for everyone, the pages included.
    repo(ctx, "alice", "off", Visibility::Public).await;
    issues::set_issues_enabled(ctx, &Actor::System, RepoRef::name("alice", "off"), false)
        .await
        .unwrap();
    let alice = w.server.client();
    sign_in(&alice, "alice").await;
    for path in [
        "/alice/off/issues",
        "/alice/off/issues/new",
        "/alice/off/labels",
        "/alice/off/milestones",
    ] {
        assert_eq!(alice.get(path).await.status(), 404, "{path}");
    }
    // Unknown repositories too.
    assert_eq!(alice.get("/alice/nothing/issues").await.status(), 404);
    // The new issue form needs a session.
    let response = anonymous.get("/alice/demo/issues/new").await;
    response.assert_status(303);
    assert_eq!(
        response.location(),
        Some("/user/login?redirect_to=%2Falice%2Fdemo%2Fissues%2Fnew")
    );
}

#[tokio::test]
async fn the_new_issue_form_creates_issues_for_readers_and_writers() {
    let w = world().await;
    let ctx = w.server.services();
    label(ctx, &w.alice, "bug", "#ff0000").await;
    issues::create_milestone(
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

    // A reader (carol) may open an issue, but sees no controls for labels, milestone or assignees.
    let carol = w.server.client();
    sign_in(&carol, "carol").await;
    carol
        .get_page("/alice/demo/issues")
        .await
        .assert_exists("#new-issue");
    let form = carol.get_page("/alice/demo/issues/new").await;
    form.assert_exists("#new-issue-form input[name=title]")
        .assert_exists("#new-issue-form textarea[name=body]")
        .assert_missing("#new-issue-labels")
        .assert_missing("select[name=milestone]")
        .assert_missing("input[name=assignees]");
    // Without a title: the form again, with the error and what was typed.
    let refused = carol
        .submit_form(
            "/alice/demo/issues/new",
            "/alice/demo/issues/new",
            &[("title", "   "), ("body", "keep me")],
        )
        .await;
    refused.assert_status(422);
    let page = refused.page();
    page.assert_exists("#title-error");
    assert_eq!(page.text("textarea[name=body]"), "keep me");
    let created = carol
        .submit_form(
            "/alice/demo/issues/new",
            "/alice/demo/issues/new",
            &[
                ("title", "From carol"),
                ("body", "hello"),
                ("label", "bug"),
                ("assignees", "bob"),
            ],
        )
        .await;
    created.assert_status(303);
    assert_eq!(created.location(), Some("/alice/demo/issues/1"));
    // The reader's labels and assignees are ignored: only writers organize.
    let list = carol.get_page("/alice/demo/issues").await;
    assert_eq!(titles(&list), ["From carol"]);
    list.assert_missing("#issue-list .label-chip")
        .assert_missing(".issue-list img.avatar");

    // A writer (bob) sees the controls and organizes the new issue.
    let bob = w.server.client();
    sign_in(&bob, "bob").await;
    let form = bob.get_page("/alice/demo/issues/new").await;
    form.assert_exists("#new-issue-labels input[value=bug]")
        .assert_exists("select[name=milestone] option[value=v1]")
        .assert_exists("input[name=assignees]");
    let created = bob
        .submit_form(
            "/alice/demo/issues/new",
            "/alice/demo/issues/new",
            &[
                ("title", "From bob"),
                ("label", "bug"),
                ("milestone", "v1"),
                ("assignees", "bob, alice"),
            ],
        )
        .await;
    assert_eq!(created.location(), Some("/alice/demo/issues/2"));
    let list = bob
        .get_page("/alice/demo/issues?label=bug&milestone=v1&assignee=alice")
        .await;
    assert_eq!(titles(&list), ["From bob"]);
    // The form needs the CSRF token.
    bob.post_form("/alice/demo/issues/new", &[("title", "No token")])
        .await
        .assert_status(403);
}

#[tokio::test]
async fn labels_page_for_readers_and_writers() {
    let w = world().await;
    let ctx = w.server.services();
    label(ctx, &w.alice, "bug", "#ff0000").await;
    open(ctx, &w.alice, "alice", "demo", "Crash", "").await;
    issues::add_issue_label(
        ctx,
        &w.alice,
        issue("alice", "demo", 1),
        LabelRef::Name("bug".into()),
    )
    .await
    .unwrap();

    // Readers (and anonymous visitors) see the list without controls; the count links to the filter.
    let carol = w.server.client();
    sign_in(&carol, "carol").await;
    for client in [&carol, &w.server.client()] {
        let page = client.get_page("/alice/demo/labels").await;
        page.assert_count("#label-list .list > li", 1)
            .assert_missing("#new-label")
            .assert_missing("#label-list a[href$='/edit']");
        assert_eq!(
            page.attr("#label-list a.label-chip", "href").as_deref(),
            Some("/alice/demo/issues?label=bug")
        );
        assert!(page.text("#label-list .list > li").contains("1 open issue"));
    }
    assert_eq!(carol.get("/alice/demo/labels/1/edit").await.status(), 403);
    assert_eq!(carol.get("/alice/demo/labels/1/delete").await.status(), 403);
    carol
        .submit_form(
            "/alice/demo/labels",
            "/alice/demo/labels",
            &[("name", "x"), ("color", "#000000")],
        )
        .await
        .assert_status(403);

    // A writer creates, edits and deletes (with a confirmation page).
    let bob = w.server.client();
    sign_in(&bob, "bob").await;
    let page = bob.get_page("/alice/demo/labels").await;
    page.assert_exists("#new-label-form input[name=name]")
        .assert_exists("#label-list a[href$='/edit']");
    let created = bob
        .submit_form(
            "/alice/demo/labels",
            "/alice/demo/labels",
            &[
                ("name", "area/web"),
                ("color", "#00ff00"),
                ("description", "The web UI"),
            ],
        )
        .await;
    assert_eq!(created.location(), Some("/alice/demo/labels?done=created"));
    let page = bob.get_page("/alice/demo/labels?done=created").await;
    page.assert_exists("#done");
    assert_eq!(page.count("#label-list .list > li"), 2);
    // A taken name and a bad colour come back with field errors.
    let taken = bob
        .submit_form(
            "/alice/demo/labels",
            "/alice/demo/labels",
            &[("name", "BUG"), ("color", "#000000")],
        )
        .await;
    taken.assert_status(422);
    taken.page().assert_exists("#name-error");
    bob.submit_form(
        "/alice/demo/labels",
        "/alice/demo/labels",
        &[("name", "ok"), ("color", "red")],
    )
    .await
    .assert_status(422)
    .page()
    .assert_exists("#new-label-form .field-error");
    let edit_path = bob
        .get_page("/alice/demo/labels")
        .await
        .attr("#label-list li:last-child a[href$='/edit']", "href")
        .unwrap();
    let edit = bob.get_page(&edit_path).await;
    assert_eq!(
        edit.attr("#edit-label-form input[name=name]", "value").as_deref(),
        Some("bug")
    );
    let saved = bob
        .submit_form(
            &edit_path,
            &edit_path,
            &[("name", "defect"), ("color", "#0000ff"), ("description", "")],
        )
        .await;
    assert_eq!(saved.location(), Some("/alice/demo/labels?done=updated"));
    assert!(
        bob.get_page("/alice/demo/issues")
            .await
            .text("#issue-list")
            .contains("defect")
    );
    let delete_path = edit_path.replace("/edit", "/delete");
    let confirm = bob.get_page(&delete_path).await;
    confirm.assert_exists("#confirm form[action$='/delete']");
    assert!(confirm.text("#confirm").contains("1 issue"));
    let deleted = bob.submit_form(&delete_path, &delete_path, &[]).await;
    assert_eq!(deleted.location(), Some("/alice/demo/labels?done=deleted"));
    assert_eq!(
        bob.get_page("/alice/demo/labels")
            .await
            .count("#label-list .list > li"),
        1
    );
    assert_eq!(bob.get("/alice/demo/labels/999/edit").await.status(), 404);
}

#[tokio::test]
async fn milestone_pages_for_readers_and_writers() {
    let w = world().await;
    let ctx = w.server.services();
    let create = |title: &str, due: Option<&str>| {
        let due_at = due.map(|d| d.parse().unwrap());
        issues::create_milestone(
            ctx,
            &w.alice,
            CreateMilestone {
                repo: RepoRef::name("alice", "demo"),
                title: title.to_owned(),
                description: "Plan".into(),
                due_at,
            },
        )
    };
    let v1 = create("v1", None).await.unwrap();
    create("v2", Some("2020-01-01T00:00:00Z")).await.unwrap();
    open(ctx, &w.alice, "alice", "demo", "Task a", "").await;
    open(ctx, &w.alice, "alice", "demo", "Task b", "").await;
    for number in [1, 2] {
        issues::set_issue_milestone(
            ctx,
            &w.alice,
            issue("alice", "demo", number),
            Some(MilestoneRef::Id(v1.id)),
        )
        .await
        .unwrap();
    }
    issues::close_issue(ctx, &w.alice, issue("alice", "demo", 2), StateReason::Completed)
        .await
        .unwrap();

    let anonymous = w.server.client();
    let list = anonymous.get_page("/alice/demo/milestones").await;
    list.assert_count("#milestone-list .list > li", 2)
        .assert_exists("#milestone-list progress[value='50']")
        .assert_exists("#milestone-list .badge-danger")
        .assert_missing("#new-milestone")
        .assert_missing("#milestone-list a[href$='/edit']");
    let show = anonymous
        .get_page(&format!("/alice/demo/milestones/{}", v1.id.get()))
        .await;
    assert_eq!(show.texts("#issue-list .list-title"), ["Task a"]);
    assert_eq!(show.text("#tab-closed .counter"), "1");
    show.assert_missing("#edit-milestone")
        .assert_missing("#toggle-milestone");
    let closed = anonymous
        .get_page(&format!("/alice/demo/milestones/{}?state=closed", v1.id.get()))
        .await;
    assert_eq!(closed.texts("#issue-list .list-title"), ["Task b"]);
    assert_eq!(anonymous.get("/alice/demo/milestones/999").await.status(), 404);

    let carol = w.server.client();
    sign_in(&carol, "carol").await;
    assert_eq!(carol.get("/alice/demo/milestones/new").await.status(), 403);
    assert_eq!(
        carol
            .get(&format!("/alice/demo/milestones/{}/edit", v1.id.get()))
            .await
            .status(),
        403
    );
    carol
        .submit_form(
            "/alice/demo/milestones",
            "/alice/demo/milestones",
            &[("title", "x")],
        )
        .await
        .assert_status(403);

    let bob = w.server.client();
    sign_in(&bob, "bob").await;
    bob.get_page("/alice/demo/milestones")
        .await
        .assert_exists("#new-milestone");
    bob.get_page("/alice/demo/milestones/new")
        .await
        .assert_exists("#new-milestone-form");
    let created = bob
        .submit_form(
            "/alice/demo/milestones/new",
            "/alice/demo/milestones",
            &[("title", "v3"), ("due", "2031-05-06"), ("description", "Later")],
        )
        .await;
    created.assert_status(303);
    let location = created.location().unwrap().to_owned();
    assert!(location.ends_with("?done=created"), "{location}");
    let shown = bob.get_page(&location).await;
    shown.assert_exists("#done").assert_exists("#edit-milestone");
    let edit_path = shown.attr("#edit-milestone", "href").unwrap();
    let edit = bob.get_page(&edit_path).await;
    assert_eq!(
        edit.attr("input[name=due]", "value").as_deref(),
        Some("2031-05-06")
    );
    bob.submit_form(&edit_path, &edit_path, &[("title", ""), ("due", "")])
        .await
        .assert_status(422)
        .page()
        .assert_exists("#title-error");
    bob.submit_form(&edit_path, &edit_path, &[("title", "v3"), ("due", "not a date")])
        .await
        .assert_status(422);
    bob.submit_form(
        &edit_path,
        &edit_path,
        &[("title", "v3 final"), ("due", ""), ("description", "")],
    )
    .await
    .assert_status(303);
    let show_path = edit_path.replace("/edit", "");
    assert_eq!(
        bob.get_page(&show_path).await.text("#milestone-title").trim(),
        "v3 final Open"
    );
    let toggle = show_path.clone() + "/toggle";
    bob.submit_form(&show_path, &toggle, &[]).await.assert_status(303);
    let closed_page = bob.get_page(&show_path).await;
    assert!(closed_page.text("#milestone-title").contains("Closed"));
    assert_eq!(
        bob.get_page("/alice/demo/milestones?state=closed")
            .await
            .count("#milestone-list .list > li"),
        1
    );
    bob.submit_form(&show_path, &toggle, &[]).await.assert_status(303);
    let delete_path = show_path.clone() + "/delete";
    bob.get_page(&delete_path).await.assert_exists("#confirm");
    bob.submit_form(&delete_path, &delete_path, &[])
        .await
        .assert_status(303);
    assert_eq!(bob.get(&show_path).await.status(), 404);
}

#[tokio::test]
async fn your_issues_lists_assigned_created_and_mentioning_issues_across_repositories() {
    let w = world().await;
    let ctx = w.server.services();
    let carol = actor(ctx, "carol").await;
    // alice/demo is public, alice/secret is private: bob may not see secret.
    let a = open(ctx, &w.alice, "alice", "demo", "Alice made this", "ping @bob").await;
    let b = open(ctx, &carol, "alice", "demo", "Carol made this", "").await;
    let secret = open(ctx, &w.alice, "alice", "secret", "Private matter", "@bob look").await;
    issues::add_assignee(
        ctx,
        &w.alice,
        issues::AssigneeChange {
            issue: issue("alice", "demo", b),
            user: UserRef::Name("bob".into()),
        },
    )
    .await
    .unwrap();
    let _ = (a, secret);

    // Anonymous: sign in first.
    let anonymous = w.server.client();
    let response = anonymous.get("/issues").await;
    response.assert_status(303);
    assert_eq!(response.location(), Some("/user/login?redirect_to=%2Fissues"));

    let bob = w.server.client();
    sign_in(&bob, "bob").await;
    let assigned = bob.get_page("/issues").await;
    assert_eq!(
        assigned.texts("#issue-list .list-title"),
        ["alice/demo Carol made this"]
    );
    assigned.assert_exists("#tab-assigned[aria-current=page]");
    assert_eq!(assigned.text("#tab-open .counter"), "1");
    // Mentioned: the private issue is not shown (bob cannot read it).
    let mentioned = bob.get_page("/issues?tab=mentioned").await;
    assert_eq!(
        mentioned.texts("#issue-list .list-title"),
        ["alice/demo Alice made this"]
    );
    // Created by bob: nothing yet; the empty state.
    bob.get_page("/issues?tab=created").await.assert_exists("#empty");
    // Alice created two, and sees the private one; filters apply across repositories.
    let alice = w.server.client();
    sign_in(&alice, "alice").await;
    let created = alice.get_page("/issues?tab=created&sort=created-asc").await;
    assert_eq!(
        created.texts("#issue-list .list-title"),
        ["alice/demo Alice made this", "alice/secret Private matter"]
    );
    assert_eq!(
        alice
            .get_page("/issues?tab=created&q=private")
            .await
            .texts("#issue-list .list-title"),
        ["alice/secret Private matter"]
    );
    assert!(created.attr("#next-page", "href").is_none());
    assert_eq!(
        created.attr("#tab-closed", "href").as_deref(),
        Some("/issues?tab=created&state=closed&sort=created-asc")
    );
    assert_eq!(
        alice.get("/issues?tab=created&cursor=garbage").await.status(),
        200
    );
}

#[tokio::test]
async fn issue_pages_stay_within_the_query_budget() {
    let w = world().await;
    let ctx = w.server.services();
    label(ctx, &w.alice, "bug", "#ff0000").await;
    let seed = |count: usize, from: usize| {
        let ctx = ctx.clone();
        let alice = w.alice.clone();
        async move {
            for i in from..from + count {
                let number = open(&ctx, &alice, "alice", "demo", &format!("Issue {i}"), "").await;
                issues::add_issue_label(
                    &ctx,
                    &alice,
                    issue("alice", "demo", number),
                    LabelRef::Name("bug".into()),
                )
                .await
                .unwrap();
            }
        }
    };
    seed(3, 0).await;
    let alice_client = w.server.client();
    sign_in(&alice_client, "alice").await;
    // E13.7: the unread counter and the watch level of the header add a query each (the counter on every
    // page, the level on repository pages). The fan-out of the notifications runs in the background.
    ctx.events().wait_idle().await;
    let paths = [
        // One more than before for the pinned issues above the unfiltered first page (E10.16).
        // Two more for the project filter and the bulk bar's project choices (E21.4).
        // One more for "did the viewer star it" of the repository header (E13.6), one for the unread counter
        // and one for the watch level (E13.7).
        ("/alice/demo/issues", 22),
        ("/alice/demo/issues?label=bug&q=issue&sort=comments-desc", 20),
        ("/alice/demo/issues/new", 17),
        ("/alice/demo/labels", 15),
        ("/alice/demo/milestones", 13),
        ("/issues", 9),
        ("/issues?tab=mentioned&state=closed", 9),
    ];
    let mut small = Vec::new();
    for (path, budget) in paths {
        // The first request of a kind may cost a lookup more (connections, caches): warm up.
        alice_client.get(path).await.assert_status(200);
        let (response, queries) = w.server.count_queries(alice_client.get(path)).await;
        response.assert_status(200);
        assert!(queries <= budget, "{path}: {queries} queries, budget {budget}");
        small.push(queries);
    }
    // More issues do not mean more queries.
    seed(20, 3).await;
    ctx.events().wait_idle().await;
    for ((path, _), before) in paths.iter().zip(small) {
        let (_, queries) = w.server.count_queries(alice_client.get(path)).await;
        assert_eq!(queries, before, "{path}");
    }
    // The anonymous list of a public repository costs about the same.
    let anonymous = w.server.client();
    let (response, queries) = w.server.count_queries(anonymous.get("/alice/demo/issues")).await;
    response.assert_status(200);
    assert!(queries <= 16, "anonymous list: {queries} queries");
}
