//! E10.20 through a real server: the edit history page of an issue body and a comment, and deleting a version.

use cove_core::collaborators::{self, AddCollaborator};
use cove_core::issues::{self, CreateIssue, EditComment, IssueRef, UpdateIssue};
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

struct World {
    server: TestServer,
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
    let bob = actor(ctx, "bob").await;
    World { server, bob }
}

#[tokio::test]
async fn the_history_is_listed_and_a_version_deleted() {
    let w = world().await;
    let ctx = w.server.services();
    let number = open(ctx, &w.bob, "alice", "demo", "Crash", "first").await;
    let at = IssueRef::new(RepoRef::name("alice", "demo"), number);
    let history = format!("/alice/demo/issues/{number}/history");

    // Never edited: no marker on the page, an empty history.
    let carol = w.server.client();
    sign_in(&carol, "carol").await;
    carol
        .get_page(&format!("/alice/demo/issues/{number}"))
        .await
        .assert_missing("#issue-body a[href$=\"/history\"]");
    carol.get_page(&history).await.assert_count("#history article", 0);

    for body in ["second", "third"] {
        issues::update_issue(
            ctx,
            &w.bob,
            UpdateIssue {
                issue: at.clone(),
                title: None,
                body: Some(body.to_owned()),
            },
        )
        .await
        .unwrap();
    }
    let comment = issues::create_comment(
        ctx,
        &w.bob,
        issues::CreateComment {
            issue: at.clone(),
            body: "c1".into(),
        },
    )
    .await
    .unwrap();
    issues::edit_comment(
        ctx,
        &w.bob,
        EditComment {
            issue: at.clone(),
            comment: comment.id,
            body: "c2".into(),
        },
    )
    .await
    .unwrap();

    // The "edited" markers lead to the history.
    let page = carol.get_page(&format!("/alice/demo/issues/{number}")).await;
    page.assert_exists(&format!("#issue-body a[href=\"{history}\"]"));
    page.assert_exists(&format!(
        "#comment-{} a[href=\"{history}?comment={}\"]",
        comment.id.get(),
        comment.id.get()
    ));

    let page = carol.get_page(&history).await;
    page.assert_count("#history article", 3);
    page.assert_exists("#history .badge");
    // The body text is shown as text, not interpreted.
    assert!(page.text("#history").contains("second"));
    assert_eq!(page.count("#history a[aria-label]"), 2);
    let comment_page = carol
        .get_page(&format!("{history}?comment={}", comment.id.get()))
        .await;
    comment_page.assert_count("#history article", 2);

    // Carol is neither the author nor an admin: the confirmation shows, the delete is refused.
    let versions =
        issues::list_content_versions(ctx, &w.bob, at.clone(), None, cove_core::PageRequest::first())
            .await
            .unwrap()
            .items;
    let middle = versions[1].id;
    let delete = format!("{history}/{middle}/delete");
    carol.get_page(&delete).await.assert_exists("#confirm");
    carol.submit_form(&delete, &delete, &[]).await.assert_status(403);

    // Bob wrote the issue: his delete works and leads back to the history.
    let bob = w.server.client();
    sign_in(&bob, "bob").await;
    let done = bob.submit_form(&delete, &delete, &[]).await;
    done.assert_status(303);
    assert_eq!(done.location(), Some(history.as_str()));
    bob.get_page(&history).await.assert_count("#history article", 2);
    // Gone: a second delete is not found.
    bob.submit_form(&history, &delete, &[]).await.assert_status(404);
}
