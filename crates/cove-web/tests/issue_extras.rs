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
