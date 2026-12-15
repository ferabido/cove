//! E10.11 through a real server: the issue page and its conversation (comment, edit, delete, close, reopen,
//! sidebar changes in the timeline), references and who sees them, Markdown safety on the page, the
//! editor's endpoints (preview, completion) and the query budget.

use cove_core::collaborators::{self, AddCollaborator};
use cove_core::issues::{self, CreateIssue, CreateLabel, IssueRef, LabelRef};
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
async fn the_conversation_flow_comment_edit_close_reopen_delete() {
    let w = world().await;
    let ctx = w.server.services();
    let number = open(ctx, &w.bob, "alice", "demo", "Crash on start", "It *crashes*.").await;
    let carol = w.server.client();
    sign_in(&carol, "carol").await;

    let page = carol.get_page(&page_path(number)).await;
    assert_eq!(page.text("#issue-heading"), "Crash on start");
    page.assert_exists("#comment-form");
    page.assert_exists("#issue-body .markdown em");
    // A reader has no write controls: no labels, milestone, assignee or title controls, no closing.
    for gone in [
        "#save-labels",
        "#save-milestone",
        "#add-assignee",
        "#edit-title",
        "#close-issue",
        "#comment-close",
    ] {
        page.assert_missing(gone);
    }

    // Comment with Markdown, a mention and a reference.
    let text = "Same here, **bold** @alice and @nobody-here, see #1 and #999.\n\n```rust\nfn main() {}\n```";
    let response = post(
        &carol,
        number,
        "comment",
        &[("body", text), ("action", "comment")],
    )
    .await;
    response.assert_status(303);
    let location = response.location().unwrap().to_owned();
    assert!(
        location.starts_with(&page_path(number)) && location.contains("#comment-"),
        "{location}"
    );
    let page = carol.get_page(&page_path(number)).await;
    page.assert_count("#timeline article.comment", 1);
    page.assert_exists("#timeline .markdown strong");
    page.assert_exists("#timeline .markdown a.mention[href=\"/alice\"]");
    page.assert_exists("#timeline .markdown a.issue-ref[href=\"/alice/demo/issues/1\"]");
    // Unknown names and numbers stay text; code is highlighted, not linked.
    assert_eq!(page.count("#timeline .markdown a.mention"), 1);
    assert_eq!(page.count("#timeline .markdown a.issue-ref"), 1);
    page.assert_exists("#timeline .markdown pre code");
    let comment_id = location.rsplit("comment-").next().unwrap().to_owned();

    // A blank comment is refused with the text kept.
    let refused = post(
        &carol,
        number,
        "comment",
        &[("body", "  "), ("action", "comment")],
    )
    .await;
    refused.assert_status(422);
    refused.page().assert_exists("#comment-error");

    // Edit one's own comment.
    let edit = format!("comments/{comment_id}/edit");
    post(&carol, number, &edit, &[("body", "Edited *text*")])
        .await
        .assert_status(303);
    let page = carol.get_page(&page_path(number)).await;
    assert!(page.text("#timeline .box-body > .markdown").contains("Edited"));
    assert!(page.text("#timeline .comment-head").contains("edited"));
    // Not somebody else's: dave has no way into... but bob (writer) may, alice (writer) too; a reader may not.
    let dave = w.server.client();
    sign_in(&dave, "dave").await;
    post(&dave, number, &edit, &[("body", "hijack")])
        .await
        .assert_status(403);

    // A reader may not close; the author (bob) may, with a reason.
    post(&carol, number, "state", &[("action", "close")])
        .await
        .assert_status(403);
    let bob = w.server.client();
    sign_in(&bob, "bob").await;
    post(
        &bob,
        number,
        "state",
        &[("action", "close"), ("reason", "not_planned")],
    )
    .await
    .assert_status(303);
    let page = bob.get_page(&page_path(number)).await;
    assert!(page.text("#issue-state").contains("Closed"));
    assert!(page.text("#issue-state").contains("Not planned"));
    assert!(page.text("#timeline").contains("closed this as not planned"));
    page.assert_exists("#reopen-issue");
    post(&bob, number, "state", &[("action", "reopen")])
        .await
        .assert_status(303);
    let page = bob.get_page(&page_path(number)).await;
    assert!(page.text("#issue-state").contains("Open"));
    assert!(page.text("#timeline").contains("reopened this"));

    // "Close with comment" posts the comment and closes.
    post(
        &bob,
        number,
        "comment",
        &[("body", "Done."), ("action", "close"), ("reason", "completed")],
    )
    .await
    .assert_status(303);
    let page = bob.get_page(&page_path(number)).await;
    assert!(page.text("#issue-state").contains("Closed"));
    page.assert_count("#timeline article.comment", 2);

    // The title: the author edits it, and the timeline records it.
    post(&bob, number, "title", &[("title", "Crash at start")])
        .await
        .assert_status(303);
    let page = bob.get_page(&page_path(number)).await;
    assert_eq!(page.text("#issue-heading"), "Crash at start");
    assert!(page.text("#timeline").contains("changed the title"));
    post(&bob, number, "title", &[("title", "  ")])
        .await
        .assert_status(422);

    // Delete needs a confirmation page, then removes the comment.
    let confirm = carol
        .get(&format!("{}/comments/{comment_id}/delete", page_path(number)))
        .await;
    confirm.assert_status(200);
    confirm.page().assert_exists("#confirm");
    carol
        .submit_form(
            &format!("{}/comments/{comment_id}/delete", page_path(number)),
            &format!("{}/comments/{comment_id}/delete", page_path(number)),
            &[],
        )
        .await
        .assert_status(303);
    let page = carol.get_page(&page_path(number)).await;
    page.assert_count("#timeline article.comment", 1);
    assert!(!page.text("#timeline").contains("Edited"));
}

#[tokio::test]
async fn the_sidebar_changes_show_in_the_timeline() {
    let w = world().await;
    let ctx = w.server.services();
    label(ctx, &w.alice, "bug", "#ff0000").await;
    issues::create_milestone(
        ctx,
        &w.alice,
        issues::CreateMilestone {
            repo: RepoRef::name("alice", "demo"),
            title: "v1".into(),
            description: "**Ship it**".into(),
            due_at: None,
        },
    )
    .await
    .unwrap();
    let number = open(ctx, &w.bob, "alice", "demo", "Something", "").await;
    let alice = w.server.client();
    sign_in(&alice, "alice").await;
    let page = alice.get_page(&page_path(number)).await;
    for present in [
        "#save-labels",
        "#save-milestone",
        "#add-assignee",
        "#edit-title",
        "#close-issue",
    ] {
        page.assert_exists(present);
    }
    post(&alice, number, "labels", &[("label", "bug")])
        .await
        .assert_status(303);
    post(&alice, number, "milestone", &[("milestone", "v1")])
        .await
        .assert_status(303);
    post(&alice, number, "assignees", &[("action", "add"), ("user", "bob")])
        .await
        .assert_status(303);
    // Somebody who cannot be assigned is refused with a text.
    post(
        &alice,
        number,
        "assignees",
        &[("action", "add"), ("user", "carol")],
    )
    .await
    .assert_status(422);
    let page = alice.get_page(&page_path(number)).await;
    let timeline = page.text("#timeline");
    assert!(timeline.contains("added the label"), "{timeline}");
    assert!(timeline.contains("bug"));
    assert!(timeline.contains("added this to the milestone"));
    assert!(timeline.contains("assigned"));
    page.assert_exists("#timeline .label-chip");
    assert!(page.text("#side-assignees").contains("bob"));
    assert!(page.text("#side-participants").contains("bob"));
    // Taking them off again.
    post(&alice, number, "labels", &[]).await.assert_status(303);
    post(&alice, number, "milestone", &[("milestone", "")])
        .await
        .assert_status(303);
    post(
        &alice,
        number,
        "assignees",
        &[("action", "remove"), ("user", "bob")],
    )
    .await
    .assert_status(303);
    let page = alice.get_page(&page_path(number)).await;
    let timeline = page.text("#timeline");
    assert!(timeline.contains("removed the label") && timeline.contains("removed this from the milestone"));
    // The milestone page renders its description as Markdown.
    let milestone = alice.get_page("/alice/demo/milestones/1").await;
    milestone.assert_exists(".milestone-description strong");
}

#[tokio::test]
async fn references_from_unreadable_issues_stay_out_of_the_timeline() {
    let w = world().await;
    let ctx = w.server.services();
    let target = open(ctx, &w.alice, "alice", "demo", "Target", "").await;
    open(
        ctx,
        &w.alice,
        "alice",
        "secret",
        "Secret plan",
        &format!("depends on alice/demo#{target}"),
    )
    .await;
    open(
        ctx,
        &w.alice,
        "alice",
        "demo",
        "Public mention",
        &format!("see #{target}"),
    )
    .await;
    let alice = w.server.client();
    sign_in(&alice, "alice").await;
    let carol = w.server.client();
    sign_in(&carol, "carol").await;
    let seen_by_alice = alice.get_page(&page_path(target)).await.text("#timeline");
    assert!(
        seen_by_alice.contains("Secret plan") && seen_by_alice.contains("Public mention"),
        "{seen_by_alice}"
    );
    let seen_by_carol = carol.get_page(&page_path(target)).await.text("#timeline");
    assert!(seen_by_carol.contains("Public mention"), "{seen_by_carol}");
    assert!(!seen_by_carol.contains("Secret plan"), "{seen_by_carol}");
    let anonymous = w.server.client().get_page(&page_path(target)).await;
    assert!(!anonymous.text("#timeline").contains("Secret plan"));
}

#[tokio::test]
async fn access_and_the_switched_off_unit_are_not_found() {
    let w = world().await;
    let ctx = w.server.services();
    let secret = open(ctx, &w.alice, "alice", "secret", "Hidden", "").await;
    let demo = open(ctx, &w.alice, "alice", "demo", "Visible", "").await;
    let dave = w.server.client();
    sign_in(&dave, "dave").await;
    dave.get(&format!("/alice/secret/issues/{secret}"))
        .await
        .assert_status(404);
    dave.get("/alice/secret/issues/999").await.assert_status(404);
    dave.get(&page_path(demo)).await.assert_status(200);
    dave.get("/alice/demo/issues/0").await.assert_status(404);
    dave.get("/alice/demo/issues/abc").await.assert_status(404);
    dave.get(&page_path(999)).await.assert_status(404);
    let anonymous = w.server.client();
    anonymous
        .get(&format!("/alice/secret/issues/{secret}"))
        .await
        .assert_status(404);
    let page = anonymous.get_page(&page_path(demo)).await;
    page.assert_missing("#comment-form");
    page.assert_exists("a[href^=\"/user/login\"]");
    // Switched off: not found for everybody, also the owner.
    issues::set_issues_enabled(ctx, &w.alice, RepoRef::name("alice", "demo"), false)
        .await
        .unwrap();
    let alice = w.server.client();
    sign_in(&alice, "alice").await;
    alice.get(&page_path(demo)).await.assert_status(404);
    dave.get(&page_path(demo)).await.assert_status(404);
}

#[tokio::test]
async fn markdown_in_comments_is_neutralised_on_the_page() {
    let w = world().await;
    let ctx = w.server.services();
    let number = open(
        ctx,
        &w.alice,
        "alice",
        "demo",
        "<script>alert(1)</script> title",
        "<b onmouseover=alert(1)>body</b>",
    )
    .await;
    let evil = "<script>alert(1)</script><img src=x onerror=alert(2)>\n\n[click](javascript:alert(3))\n\n<a href=\"javascript:alert(4)\" onclick=\"alert(5)\">x</a>\n\n<style>*{display:none}</style><iframe src=\"//evil\"></iframe>";
    let carol = w.server.client();
    sign_in(&carol, "carol").await;
    post(
        &carol,
        number,
        "comment",
        &[("body", evil), ("action", "comment")],
    )
    .await
    .assert_status(303);
    let response = carol.get(&page_path(number)).await;
    let source = response.text();
    let page = response.page();
    page.assert_exists("#timeline .markdown");
    // Scripts of the page: the import map and the module scripts only; nothing the comment brought.
    for script in page.html("script") {
        assert!(
            script.contains("importmap") || script.contains("src=\"/assets/"),
            "{script}"
        );
    }
    // No element or attribute the comment brought; what is left of the markup is escaped text.
    for bad in [
        "[onerror]",
        "[onclick]",
        "[onmouseover]",
        "a[href^=\"javascript\"]",
        "iframe",
        "style",
    ] {
        assert_eq!(page.count(bad), 0, "{bad} reached the page");
    }
    assert_eq!(page.text("#issue-heading"), "<script>alert(1)</script> title");
    assert!(!source.contains("<script>alert"));
    let csp = response.header("content-security-policy").unwrap();
    assert!(csp.contains("script-src 'self'") && !csp.contains("unsafe-inline"));
}

#[tokio::test]
async fn the_editor_endpoints_preview_and_complete() {
    let w = world().await;
    let ctx = w.server.services();
    let number = open(ctx, &w.bob, "alice", "demo", "Payment flow", "").await;
    open(ctx, &w.alice, "alice", "demo", "Parser bug", "").await;
    let carol = w.server.client();
    sign_in(&carol, "carol").await;
    // The page loads the editor module as a hashed asset and carries the token for it.
    let page = carol.get_page(&page_path(number)).await;
    let module = page
        .attr("script[type=module][src*=\"/assets/js/editor.\"]", "src")
        .expect("editor module");
    carol.get(&module).await.assert_status(200);
    page.assert_exists("meta[name=csrf-token]");
    page.assert_exists(".editor[data-editor] .editor-controls[hidden]");
    page.assert_exists(".editor textarea[name=body]");
    // The preview uses the same renderer (links, sanitising); it needs the token.
    let token = carol.csrf_token(&page_path(number)).await;
    let fields = [
        ("text", "**hi** @alice #1 <script>x</script>"),
        ("repo", "alice/demo"),
        ("number", "1"),
    ];
    let response = carol.post_form_csrf("/-/preview", &token, &fields).await;
    response.assert_status(200);
    let html = response.text();
    assert!(
        html.contains("<strong>hi</strong>") && html.contains("href=\"/alice\"") && html.contains("issues/1")
    );
    assert!(!html.contains("<script"));
    carol.post_form("/-/preview", &fields).await.assert_status(403);
    w.server
        .client()
        .post_form_csrf("/-/preview", &token, &fields)
        .await
        .assert_status(403);
    // Completion: participants and users by name, issues by number or title.
    let json: serde_json::Value = carol
        .get("/-/complete/mentions?repo=alice/demo&number=1&q=al")
        .await
        .json();
    assert_eq!(json[0]["name"], "alice");
    let json: serde_json::Value = carol.get("/-/complete/mentions?repo=alice/demo&q=").await.json();
    assert_eq!(json.as_array().unwrap().len(), 0);
    let json: serde_json::Value = carol
        .get("/-/complete/issues?repo=alice/demo&q=pars")
        .await
        .json();
    assert_eq!(json[0]["title"], "Parser bug");
    let json: serde_json::Value = carol.get("/-/complete/issues?repo=alice/demo&q=2").await.json();
    assert_eq!(json[0]["number"], 2);
    // Not for what the viewer may not see.
    w.server
        .client()
        .get("/-/complete/issues?repo=alice/secret&q=")
        .await;
    let dave = w.server.client();
    sign_in(&dave, "dave").await;
    dave.get("/-/complete/issues?repo=alice/secret&q=")
        .await
        .assert_status(404);
    // The new issue form has the editor too.
    carol
        .get_page("/alice/demo/issues/new")
        .await
        .assert_exists(".editor[data-editor]");
}

#[tokio::test]
async fn the_issue_page_stays_within_the_query_budget_and_pages_a_long_timeline() {
    let w = world().await;
    let ctx = w.server.services();
    label(ctx, &w.alice, "bug", "#ff0000").await;
    let number = open(ctx, &w.bob, "alice", "demo", "Busy", "mentions @alice and #1").await;
    let comment = |text: String| {
        let ctx = ctx.clone();
        let bob = w.bob.clone();
        async move {
            issues::create_comment(
                &ctx,
                &bob,
                issues::CreateComment {
                    issue: issue("alice", "demo", number),
                    body: text,
                },
            )
            .await
            .unwrap();
        }
    };
    for i in 0..2 {
        comment(format!("hello @alice #{number} {i}")).await;
    }
    let alice = w.server.client();
    sign_in(&alice, "alice").await;
    let path = page_path(number);
    // The fan-out of the comments' notifications runs in the background: let it finish before counting.
    w.server.services().events().wait_idle().await;
    alice.get(&path).await.assert_status(200);
    let (response, small) = w.server.count_queries(alice.get(&path)).await;
    response.assert_status(200);
    // 40 before M33; the reactions of the issue and of its comments (E10.15, one read each, each with
    // its own access check) and the sidebars of planning and dependencies add the rest; the projects
    // section (E21.4) adds one read of the issue's cards and one of the candidate projects.
    // E13.7 adds the unread counter, the watch level, the subscription and the read check of a visit.
    assert!(small <= 56, "{small} queries");
    for i in 2..14 {
        comment(format!("again @alice #{number} {i}")).await;
    }
    issues::add_issue_label(
        ctx,
        &w.alice,
        issue("alice", "demo", number),
        LabelRef::Name("bug".into()),
    )
    .await
    .unwrap();
    w.server.services().events().wait_idle().await;
    let (_, large) = w.server.count_queries(alice.get(&path)).await;
    // One more at most: the new comments made an unread entry, and the visit reads it (E13.7).
    assert!(
        large <= small + 1,
        "more comments must not cost more queries: {small} -> {large}"
    );
    // Beyond one page of the timeline: a link to the next one, and the page after it.
    for i in 14..40 {
        comment(format!("filler {i}")).await;
    }
    let page = alice.get_page(&path).await;
    page.assert_count("#timeline .comment, #timeline .event", 30);
    let next = page.attr("#next-page", "href").expect("next page link");
    let second = alice.get_page(&next).await;
    assert!(second.count("#timeline .comment") >= 10);
    second.assert_missing("#next-page");
    second.assert_exists("#comment-form");
    alice
        .get(&format!("{path}?cursor=garbage"))
        .await
        .assert_status(200);
}
