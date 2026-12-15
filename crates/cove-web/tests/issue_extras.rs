//! The issue page controls of E10.15 and E10.16 through a real server: reactions, pin, lock and due date.

use cove_core::collaborators::{self, AddCollaborator};
use cove_core::issues::{self, CreateIssue, IssueRef};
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

fn page_path(number: i64) -> String {
    format!("/alice/demo/issues/{number}")
}

async fn post(
    client: &TestClient,
    number: i64,
    action: &str,
    fields: &[(&str, &str)],
) -> cove_test::TestResponse {
    client
        .submit_form(
            &page_path(number),
            &format!("{}/{action}", page_path(number)),
            fields,
        )
        .await
}

#[tokio::test]
async fn reactions_are_toggled_on_the_issue_and_on_comments() {
    let w = world().await;
    let ctx = w.server.services();
    let number = open(ctx, &w.alice, "alice", "demo", "Crash", "body").await;
    let comment = issues::create_comment(
        ctx,
        &w.bob,
        issues::CreateComment {
            issue: issue("alice", "demo", number),
            body: "first".into(),
        },
    )
    .await
    .unwrap();
    let carol = w.server.client();
    sign_in(&carol, "carol").await;
    let page = carol.get_page(&page_path(number)).await;
    page.assert_exists("#react-issue .reaction-menu");
    page.assert_count("#react-issue form .reaction", 8);
    // Without JavaScript: the menu is a form per reaction.
    post(
        &carol,
        number,
        "react",
        &[("reaction", "heart"), ("action", "add"), ("comment", "")],
    )
    .await
    .assert_status(303);
    let page = carol.get_page(&page_path(number)).await;
    assert!(page.text("#react-issue").contains('1'));
    page.assert_exists("#react-issue .reaction-mine");
    let id = comment.id.get().to_string();
    post(
        &carol,
        number,
        "react",
        &[("reaction", "+1"), ("action", "add"), ("comment", id.as_str())],
    )
    .await
    .assert_status(303);
    let page = carol.get_page(&page_path(number)).await;
    page.assert_exists(&format!("#react-{id} .reaction-mine"));
    // Clicking one's own reaction takes it back.
    post(
        &carol,
        number,
        "react",
        &[("reaction", "heart"), ("action", "remove"), ("comment", "")],
    )
    .await
    .assert_status(303);
    let page = carol.get_page(&page_path(number)).await;
    page.assert_missing("#react-issue .reaction-mine");
    // A reaction outside the set is a bad request.
    post(
        &carol,
        number,
        "react",
        &[("reaction", "thumbsup"), ("action", "add"), ("comment", "")],
    )
    .await
    .assert_status(400);
    // Visitors see the reactions but have no buttons.
    let visitor = w.server.client();
    let page = visitor.get_page(&page_path(number)).await;
    page.assert_missing("#react-issue .reaction-menu");
    page.assert_exists(&format!("#react-{id} .reaction"));
    page.assert_missing(&format!("#react-{id} form"));
}

#[tokio::test]
async fn pin_lock_and_due_date_controls() {
    let w = world().await;
    let ctx = w.server.services();
    let one = open(ctx, &w.alice, "alice", "demo", "One", "body").await;
    let two = open(ctx, &w.alice, "alice", "demo", "Two", "body").await;
    let alice = w.server.client();
    sign_in(&alice, "alice").await;
    let carol = w.server.client();
    sign_in(&carol, "carol").await;

    // The controls are for writers.
    let page = carol.get_page(&page_path(one)).await;
    for gone in ["#pin-issue", "#lock-issue", "#set-due"] {
        page.assert_missing(gone);
    }
    post(&carol, one, "pin", &[("action", "pin")])
        .await
        .assert_status(403);
    post(&carol, one, "lock", &[("action", "lock")])
        .await
        .assert_status(403);
    post(&carol, one, "due", &[("due", "2030-01-01")])
        .await
        .assert_status(403);

    // Pin: the badge on the page, the pinned section above the list.
    let page = alice.get_page(&page_path(one)).await;
    page.assert_exists("#pin-issue");
    post(&alice, one, "pin", &[("action", "pin")])
        .await
        .assert_status(303);
    let page = alice.get_page(&page_path(one)).await;
    page.assert_exists("#pinned-badge");
    page.assert_exists("#unpin-issue");
    assert!(page.text("#timeline").contains("pinned this"));
    let list = alice.get_page("/alice/demo/issues").await;
    list.assert_count("#pinned-issues li", 1);
    assert!(list.text("#pinned-issues").contains("One"));
    // A filtered list has no pinned section.
    alice
        .get_page("/alice/demo/issues?q=two")
        .await
        .assert_missing("#pinned-issues");
    post(&alice, one, "pin", &[("action", "unpin")])
        .await
        .assert_status(303);
    alice
        .get_page("/alice/demo/issues")
        .await
        .assert_missing("#pinned-issues");
    // The fourth pin shows the refusal.
    for i in 0..3 {
        let n = open(ctx, &w.alice, "alice", "demo", &format!("pin {i}"), "").await;
        post(&alice, n, "pin", &[("action", "pin")])
            .await
            .assert_status(303);
    }
    let refused = post(&alice, two, "pin", &[("action", "pin")]).await;
    refused.assert_status(422);
    assert!(
        refused
            .page()
            .text("#form-error")
            .contains("Three issues are pinned")
    );

    // Lock: the banner, no comment form for a reader, reactions refused.
    post(
        &alice,
        two,
        "lock",
        &[("action", "lock"), ("reason", "too_heated")],
    )
    .await
    .assert_status(303);
    let page = carol.get_page(&page_path(two)).await;
    assert!(page.text("#lock-note").contains("too heated"));
    page.assert_missing("#comment-form");
    page.assert_exists("#comment-locked");
    page.assert_missing("#react-issue .reaction-menu");
    post(&carol, two, "comment", &[("body", "hi"), ("action", "comment")])
        .await
        .assert_status(422);
    post(
        &carol,
        two,
        "react",
        &[("reaction", "heart"), ("action", "add"), ("comment", "")],
    )
    .await
    .assert_status(422);
    // The owner still comments.
    let page = alice.get_page(&page_path(two)).await;
    page.assert_exists("#comment-form");
    page.assert_exists("#unlock-issue");
    assert!(
        page.text("#timeline")
            .contains("locked the conversation as too heated")
    );
    post(&alice, two, "lock", &[("action", "unlock")])
        .await
        .assert_status(303);
    carol
        .get_page(&page_path(two))
        .await
        .assert_exists("#comment-form");
    carol.get_page(&page_path(two)).await.assert_missing("#lock-note");

    // Due date: set, overdue, the list marker and filter, remove.
    post(&alice, two, "due", &[("due", "2020-02-02"), ("action", "set")])
        .await
        .assert_status(303);
    let page = carol.get_page(&page_path(two)).await;
    assert!(page.text("#due-badge").contains("Overdue"));
    assert!(page.text("#side-due").contains("2020"));
    let list = alice.get_page("/alice/demo/issues?due=overdue").await;
    list.assert_count("#issue-list li", 1);
    assert!(list.text("#issue-list").contains("Overdue"));
    alice
        .get_page("/alice/demo/issues?due_after=2021-01-01")
        .await
        .assert_missing("#issue-list li .due-overdue");
    let none = alice.get_page("/alice/demo/issues?due=none").await;
    assert!(!none.text("#issue-list").contains("Two"));
    post(&alice, two, "due", &[("due", "not a date")])
        .await
        .assert_status(422);
    post(&alice, two, "due", &[("action", "clear")])
        .await
        .assert_status(303);
    alice.get_page(&page_path(two)).await.assert_missing("#due-badge");
}

#[tokio::test]
async fn organization_labels_page_repository_listing_and_sidebar() {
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
    let number = open(ctx, &w.alice, "team", "site", "One", "body").await;
    let alice = w.server.client();
    sign_in(&alice, "alice").await;
    let carol = w.server.client();
    sign_in(&carol, "carol").await;

    // Owners create; readers read and see no controls.
    let page = alice.get_page("/org/team/labels").await;
    page.assert_exists("#new-label-form");
    alice
        .submit_form(
            "/org/team/labels",
            "/org/team/labels",
            &[("name", "Bug"), ("color", "#ff0000"), ("description", "broken")],
        )
        .await
        .assert_status(303);
    let page = alice.get_page("/org/team/labels?done=created").await;
    page.assert_exists("#done");
    page.assert_count("#label-list li", 1);
    let clash = alice
        .submit_form(
            "/org/team/labels",
            "/org/team/labels",
            &[("name", "bug"), ("color", "#ff0000")],
        )
        .await;
    clash.assert_status(422);
    let page = carol.get_page("/org/team/labels").await;
    page.assert_count("#label-list li", 1);
    page.assert_missing("#new-label-form");
    carol
        .submit_form(
            "/org/team/labels",
            "/org/team/labels",
            &[("name", "x"), ("color", "#ff0000")],
        )
        .await
        .assert_status(403);

    let edit_path = carol
        .get_page("/org/team/labels")
        .await
        .text("#label-list li .list-main");
    assert!(edit_path.contains("Bug"));
    // The edit and delete pages are 403 for readers, also on GET.
    let mine = alice.get_page("/org/team/labels").await;
    let edit_href = mine.attr("#label-list li .btn:not(.btn-danger)", "href").unwrap();
    let delete_href = mine.attr("#label-list li .btn-danger", "href").unwrap();
    carol.get(&edit_href).await.assert_status(403);
    carol.get(&delete_href).await.assert_status(403);

    // The repository's page lists it, marked, without edit buttons.
    let page = alice.get_page("/team/site/labels").await;
    page.assert_count("#label-list li", 1);
    assert!(page.text("#label-list").contains("Organization"));
    page.assert_missing("#label-list .btn-danger");

    // The sidebar puts it on the issue; the list shows and filters it.
    let issue_path = format!("/team/site/issues/{number}");
    let page = alice.get_page(&issue_path).await;
    page.assert_exists("#save-labels");
    let value = page.attr("#sidebar input[name=label]", "value").unwrap();
    assert!(value.starts_with('o'), "{value}");
    alice
        .submit_form(&issue_path, &format!("{issue_path}/labels"), &[("label", &value)])
        .await
        .assert_status(303);
    let page = alice.get_page(&issue_path).await;
    assert!(page.text("#side-labels").contains("Bug"));
    let list = alice.get_page("/team/site/issues?label=Bug").await;
    list.assert_count("#issue-list li", 1);
    alice
        .submit_form(&issue_path, &format!("{issue_path}/labels"), &[])
        .await
        .assert_status(303);
    alice
        .get_page("/team/site/issues?label=Bug")
        .await
        .assert_missing("#issue-list li");

    // Edit and delete.
    let edit = alice.get_page("/org/team/labels").await;
    let href = edit.attr("#label-list li .btn:not(.btn-danger)", "href").unwrap();
    let page = alice.get_page(&href).await;
    page.assert_exists("#edit-label-form");
    alice
        .submit_form(&href, &href, &[("name", "Defect"), ("color", "#00ff00")])
        .await
        .assert_status(303);
    let del = alice
        .get_page("/org/team/labels")
        .await
        .attr("#label-list li .btn-danger", "href")
        .unwrap();
    alice.get_page(&del).await.assert_exists("#confirm");
    alice.submit_form(&del, &del, &[]).await.assert_status(303);
    alice.get_page("/org/team/labels").await.assert_exists("#empty");
}
