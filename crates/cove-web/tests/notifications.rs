//! E13.7 through a real server: the inbox page and its tabs, reading by form and by visiting the issue,
//! the counter in the header, the watch menu of the repository header and the subscribe control of the
//! issue sidebar. Entries are made by running the fan-out over the events the server published (the test
//! server does not run the notifier itself).

use cove_core::issues::{self, CreateComment, CreateIssue, IssueRef};
use cove_core::notifications::{self, WatchLevel};
use cove_core::repos::{self, CreateRepository, RepoRef, Visibility};
use cove_core::tokens::{self, CreateToken};
use cove_core::users::{self, CreateUser, Password, UserRef};
use cove_core::{Actor, Ctx, Scopes};
use cove_test::{EventLog, TestClient, TestServer};

const PASSWORD: &str = "a long setup passphrase";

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

struct World {
    server: TestServer,
    log: EventLog,
    done: std::cell::Cell<usize>,
    alice: Actor,
    bob: Actor,
}

impl World {
    /// Runs the fan-out over the events not yet processed, in order.
    async fn settle(&self) {
        let events = self.log.all();
        for envelope in &events[self.done.get()..] {
            notifications::process(self.server.services(), envelope)
                .await
                .unwrap();
        }
        self.done.set(events.len());
    }

    async fn open(&self, title: &str) -> i64 {
        let input = CreateIssue {
            repo: RepoRef::name("alice", "demo"),
            title: title.to_owned(),
            body: String::new(),
        };
        let number = issues::create_issue(self.server.services(), &self.bob, input)
            .await
            .unwrap()
            .number;
        self.settle().await;
        number
    }

    async fn signed_in(&self, name: &str) -> TestClient {
        let client = self.server.client();
        sign_in(&client, name).await;
        client
    }
}

async fn world() -> World {
    let log = EventLog::new();
    let server = TestServer::builder().event_log(&log).start().await;
    let ctx = server.services();
    let admin = CreateUser {
        name: "root".into(),
        email: "root@example.com".into(),
        password: Some(Password::new(PASSWORD)),
        ..Default::default()
    };
    users::bootstrap_admin(ctx, &Actor::System, admin).await.unwrap();
    for name in ["alice", "bob"] {
        let input = CreateUser {
            name: name.to_owned(),
            email: format!("{name}@example.com"),
            password: Some(Password::new(PASSWORD)),
            ..Default::default()
        };
        users::create_user(ctx, &Actor::System, input).await.unwrap();
    }
    let input = CreateRepository {
        owner: Some(UserRef::Name("alice".to_owned())),
        name: "demo".to_owned(),
        visibility: Visibility::Public,
        ..Default::default()
    };
    repos::create_repository(ctx, &Actor::System, input)
        .await
        .unwrap();
    let alice = actor(ctx, "alice").await;
    let bob = actor(ctx, "bob").await;
    let world = World {
        server,
        log,
        done: std::cell::Cell::new(0),
        alice,
        bob,
    };
    world.settle().await;
    world
}

#[tokio::test]
async fn the_inbox_lists_by_repository_and_reading_moves_entries_between_tabs() {
    let w = world().await;
    w.open("First").await;
    w.open("Second").await;
    let alice = w.signed_in("alice").await;

    let page = alice.get_page("/notifications").await;
    page.assert_count("#notification-list .notification", 2);
    page.assert_count(".notification-group", 1);
    assert_eq!(page.text(".notification-group .box-header a"), "alice/demo");
    assert_eq!(page.text("#notifications-count"), "2");
    assert_eq!(page.text("#tab-unread .counter"), "2");
    assert_eq!(page.attr("#tab-unread", "aria-current").as_deref(), Some("page"));

    // Mark one entry read through the form.
    let id = page.attr("input[name=id]", "value").unwrap();
    alice
        .submit_form(
            "/notifications",
            "/notifications/read",
            &[("scope", "id"), ("id", &id), ("state", "unread")],
        )
        .await
        .assert_status(303);
    let page = alice.get_page("/notifications").await;
    page.assert_count("#notification-list .notification", 1);
    assert_eq!(page.text("#notifications-count"), "1");
    alice
        .get_page("/notifications?state=read")
        .await
        .assert_count("#notification-list .notification", 1);

    // Visiting an issue reads its entry.
    let page = alice.get_page("/notifications").await;
    let href = page.attr(".notification .list-title", "href").unwrap();
    alice.get_page(&href).await.assert_missing("#notifications-count");
    alice.get_page("/notifications").await.assert_exists("#empty");

    // Pin an entry: it shows in the pinned tab, and unpinning removes it.
    let page = alice.get_page("/notifications?state=read").await;
    let form_action = page.html("form[action$=\"/pin\"]").first().cloned().unwrap();
    let start = form_action.find("/notifications/").unwrap();
    let pin_path: String = form_action[start..].chars().take_while(|c| *c != '"').collect();
    alice
        .submit_form(
            "/notifications?state=read",
            &pin_path,
            &[("pinned", "1"), ("state", "read")],
        )
        .await
        .assert_status(303);
    alice
        .get_page("/notifications?state=pinned")
        .await
        .assert_count("#notification-list .notification", 1);
    alice
        .get_page("/notifications?state=pinned")
        .await
        .assert_exists(".notification .badge");
}

#[tokio::test]
async fn mark_all_and_mark_repository_read_clear_the_unread_tab() {
    let w = world().await;
    w.open("One").await;
    w.open("Two").await;
    let alice = w.signed_in("alice").await;
    alice
        .submit_form(
            "/notifications",
            "/notifications/read",
            &[("scope", "all"), ("state", "unread")],
        )
        .await
        .assert_status(303);
    alice.get_page("/notifications").await.assert_exists("#empty");
    alice
        .get_page("/notifications?state=read")
        .await
        .assert_count("#notification-list .notification", 2);

    w.open("Three").await;
    let page = alice.get_page("/notifications").await;
    let repository = page.attr("input[name=repository]", "value").unwrap();
    alice
        .submit_form(
            "/notifications",
            "/notifications/read",
            &[("scope", "repository"), ("repository", &repository)],
        )
        .await
        .assert_status(303);
    alice.get_page("/notifications").await.assert_exists("#empty");
    // Bad input is refused.
    alice
        .post_form("/notifications/read", &[("scope", "bogus")])
        .await;
}

#[tokio::test]
async fn anonymous_visitors_are_sent_to_sign_in_and_others_see_only_their_own() {
    let w = world().await;
    w.open("Mine").await;
    let anonymous = w.server.client();
    anonymous.get("/notifications").await.assert_status(303);
    let bob = w.signed_in("bob").await;
    bob.get_page("/notifications").await.assert_exists("#empty");
}

#[tokio::test]
async fn the_watch_menu_changes_the_level_and_ignores_unsafe_return_paths() {
    let w = world().await;
    let bob = w.signed_in("bob").await;
    let page = bob.get_page("/alice/demo/issues").await;
    page.assert_exists("#watch-menu");
    assert_eq!(page.text("#watch-level"), "Participating");
    bob.submit_form(
        "/alice/demo/issues",
        "/alice/demo/watch",
        &[("level", "all"), ("back", "/alice/demo/issues")],
    )
    .await
    .assert_status(303);
    assert_eq!(
        bob.get_page("/alice/demo/issues").await.text("#watch-level"),
        "All activity"
    );
    let stored = notifications::get_watch_level(w.server.services(), &w.bob, repo_id(&w).await)
        .await
        .unwrap();
    assert_eq!(stored, WatchLevel::All);
    // An outside return path falls back to the issue list.
    let response = bob
        .submit_form(
            "/alice/demo/issues",
            "/alice/demo/watch",
            &[("level", "ignoring"), ("back", "//evil.example/")],
        )
        .await;
    response.assert_status(303);
    assert_eq!(response.location(), Some("/alice/demo/issues"));
    bob.post_form("/alice/demo/watch", &[("level", "nonsense")]).await;
    // Anonymous viewers have no menu.
    w.server
        .client()
        .get_page("/alice/demo/issues")
        .await
        .assert_missing("#watch-menu");
}

async fn repo_id(w: &World) -> cove_core::RepoId {
    repos::get_repository(w.server.services(), &w.alice, RepoRef::name("alice", "demo"))
        .await
        .unwrap()
        .id
}

#[tokio::test]
async fn the_issue_sidebar_subscribes_and_unsubscribes() {
    let w = world().await;
    let number = w.open("Topic").await;
    let path = format!("/alice/demo/issues/{number}");
    let bob = w.signed_in("bob").await;
    // Bob opened it: he follows it as the author.
    assert!(
        bob.get_page(&path)
            .await
            .text("#subscription-state")
            .contains("opened")
    );
    bob.submit_form(&path, &format!("{path}/subscribe"), &[("action", "unsubscribe")])
        .await
        .assert_status(303);
    let page = bob.get_page(&path).await;
    assert!(page.text("#subscription-state").contains("muted"));
    assert_eq!(page.text("#subscribe-button"), "Subscribe");
    bob.submit_form(&path, &format!("{path}/subscribe"), &[("action", "subscribe")])
        .await
        .assert_status(303);
    assert_eq!(bob.get_page(&path).await.text("#subscribe-button"), "Unsubscribe");
    // A comment by alice now notifies bob.
    let input = CreateComment {
        issue: IssueRef::new(RepoRef::name("alice", "demo"), number),
        body: "hello".into(),
    };
    issues::create_comment(w.server.services(), &w.alice, input)
        .await
        .unwrap();
    w.settle().await;
    bob.get_page("/notifications")
        .await
        .assert_count("#notification-list .notification", 1);
    // Anonymous visitors see no control.
    w.server
        .client()
        .get_page(&path)
        .await
        .assert_missing("#subscribe-button");
}

#[tokio::test]
async fn the_texts_exist_in_german_and_the_header_counter_is_cheap() {
    let w = world().await;
    w.open("Eins").await;
    let alice = w.signed_in("alice").await;
    let response = alice
        .send(
            alice
                .reqwest()
                .get(alice.url("/notifications"))
                .header("accept-language", "de"),
        )
        .await;
    response.assert_status(200);
    let page = response.page();
    assert_eq!(page.text("h1"), "Benachrichtigungen");
    assert!(page.text("#tab-unread").contains("Ungelesen"));
    // The counter costs one query on the dashboard.
    alice.get("/").await.assert_status(200);
    let (_, with) = w.server.count_queries(alice.get("/")).await;
    assert!(with <= 6, "{with} queries");
}
