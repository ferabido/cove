//! E04.7 through a real server: every form of the settings pages, the avatar upload without metadata,
//! the language and theme of the user, and the access tokens on `cove_core::tokens`.

use cove_core::users::{self, CreateUser, Password, Theme, UserRef};
use cove_core::{Actor, Ctx};
use cove_core::{ssh_keys, tokens};
use cove_test::{TestClient, TestResponse, TestServer};

const PASSWORD: &str = "a long setup passphrase";
const NEW_PASSWORD: &str = "another long passphrase";

async fn instance() -> TestServer {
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
        let input = CreateUser {
            name: name.into(),
            email: format!("{name}@example.com"),
            password: Some(Password::new(PASSWORD)),
            ..Default::default()
        };
        users::create_user(ctx, &Actor::System, input).await.unwrap();
    }
    server
}

async fn sign_in(client: &TestClient, login: &str, password: &str) -> TestResponse {
    client
        .submit_form(
            "/user/login",
            "/user/login",
            &[("login", login), ("password", password), ("redirect_to", "/")],
        )
        .await
}

async fn signed_in(server: &TestServer, login: &str) -> TestClient {
    let client = server.client();
    sign_in(&client, login, PASSWORD).await.assert_status(303);
    client
}

async fn post(client: &TestClient, page: &str, path: &str, fields: &[(&str, &str)]) -> TestResponse {
    client.submit_form(page, path, fields).await
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle.as_bytes())
}

/// A JPEG with an EXIF segment that carries `marker`.
fn jpeg_with_exif(marker: &str) -> Vec<u8> {
    let picture = image::RgbImage::from_fn(400, 300, |x, y| {
        image::Rgb([(x % 251) as u8, (y % 241) as u8, 120])
    });
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
        .encode_image(&picture)
        .unwrap();
    let mut body = b"Exif\0\0".to_vec();
    body.extend_from_slice(marker.as_bytes());
    let mut segment = vec![0xFF, 0xE1];
    segment.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
    segment.extend_from_slice(&body);
    let mut out = jpeg[..2].to_vec();
    out.extend_from_slice(&segment);
    out.extend_from_slice(&jpeg[2..]);
    out
}

async fn upload(client: &TestClient, file: Vec<u8>) -> TestResponse {
    let token = client.csrf_token("/user/settings").await;
    let boundary = "----covetestboundary";
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"avatar\"; filename=\"me.jpg\"\r\n\
         Content-Type: image/jpeg\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(&file);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let request = client
        .reqwest()
        .post(client.url(&format!("/user/settings/avatar?_csrf={token}")))
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body);
    client.send(request).await
}

#[tokio::test]
async fn the_settings_need_a_session_and_list_their_sections() {
    let server = instance().await;
    let anonymous = server.client();
    for path in [
        "/user/settings",
        "/user/settings/account",
        "/user/settings/appearance",
        "/user/settings/keys",
        "/user/settings/applications",
    ] {
        let response = anonymous.get(path).await;
        response.assert_status(303);
        assert!(
            response
                .location()
                .unwrap()
                .starts_with("/user/login?redirect_to="),
            "{path}"
        );
    }
    let client = signed_in(&server, "alice").await;
    let page = client.get_page("/user/settings").await;
    page.assert_count(".settings-nav a", 12)
        .assert_exists(".settings-nav a[href='/user/settings/actions']")
        .assert_exists(".settings-nav a[aria-current=page][href='/user/settings']")
        .assert_exists("a#settings-link[href='/user/settings']");
    client
        .get_page("/user/settings/keys")
        .await
        .assert_exists("#keys-empty")
        .assert_exists("#key-form");
    client
        .get_page("/user/settings/applications")
        .await
        .assert_exists("#connected-applications");
    server.shutdown().await;
}

#[tokio::test]
async fn the_profile_form_saves_and_shows_field_errors() {
    let server = instance().await;
    let client = signed_in(&server, "alice").await;
    let page = client.get_page("/user/settings").await;
    page.assert_exists("#avatar-default");
    assert_eq!(
        page.attr("#avatar-image", "src").as_deref(),
        Some("/-/avatar/alice")
    );

    let saved = post(
        &client,
        "/user/settings",
        "/user/settings",
        &[
            ("display_name", "Alice A."),
            ("biography", "Writes code."),
            ("website", "https://example.com/alice"),
        ],
    )
    .await;
    saved.assert_status(303);
    assert_eq!(saved.location(), Some("/user/settings?saved=1"));
    let page = client.get_page("/user/settings?saved=1").await;
    page.assert_exists("#saved");
    assert_eq!(page.attr("#display_name", "value").as_deref(), Some("Alice A."));
    assert_eq!(
        page.attr("#website", "value").as_deref(),
        Some("https://example.com/alice")
    );
    assert_eq!(page.text("#biography").trim(), "Writes code.");
    let user = users::get_user(server.services(), &Actor::System, "alice".into())
        .await
        .unwrap();
    assert_eq!(user.display_name, "Alice A.");

    let bad = post(
        &client,
        "/user/settings",
        "/user/settings",
        &[
            ("display_name", "Alice"),
            ("biography", ""),
            ("website", "ftp://nope"),
        ],
    )
    .await;
    bad.assert_status(422);
    let page = bad.page();
    page.assert_exists("#website-error");
    // What was typed stays in the form.
    assert_eq!(page.attr("#website", "value").as_deref(), Some("ftp://nope"));
    server.shutdown().await;
}

#[tokio::test]
async fn an_uploaded_avatar_is_re_encoded_and_free_of_metadata() {
    let server = instance().await;
    let client = signed_in(&server, "alice").await;
    let marker = "GPS-LATITUDE-52.37-SECRET";
    let file = jpeg_with_exif(marker);
    assert!(contains(&file, marker));

    let done = upload(&client, file).await;
    done.assert_status(303);
    let page = client.get_page("/user/settings?saved=1").await;
    page.assert_exists("#avatar-remove")
        .assert_missing("#avatar-default");
    let src = page.attr("#avatar-image", "src").unwrap();
    assert!(src.starts_with("/-/avatar/alice?v="), "{src}");

    // What anybody downloads is a 256-pixel PNG without the marker or any EXIF block.
    let anonymous = server.client();
    let image = anonymous.get(&src).await;
    image.assert_status(200);
    assert_eq!(image.header("content-type"), Some("image/png"));
    assert!(image.body().starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(!contains(image.body(), marker));
    assert!(!contains(image.body(), "Exif"));
    let decoded = image::load_from_memory(image.body()).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (256, 256));
    // The profile says the same through the service.
    let stored = users::avatar(server.services(), &Actor::Anonymous, "alice".into())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.data, image.body());

    // A file that is no picture is refused with a message; the old avatar stays.
    let refused = upload(&client, b"definitely not an image".to_vec()).await;
    refused.assert_status(422);
    refused.page().assert_exists("#avatar-error");
    anonymous.get(&src).await.assert_status(200);

    post(&client, "/user/settings", "/user/settings/avatar/delete", &[])
        .await
        .assert_status(303);
    let image = anonymous.get("/-/avatar/alice").await;
    assert_eq!(image.header("content-type"), Some("image/svg+xml"));
    assert!(image.text().starts_with("<svg"));
    server.shutdown().await;
}

#[tokio::test]
async fn avatars_default_to_an_identicon_and_unknown_users_have_none() {
    let server = instance().await;
    let client = server.client();
    let alice = client.get("/-/avatar/alice").await;
    alice.assert_status(200);
    assert_eq!(alice.header("content-type"), Some("image/svg+xml"));
    let bob = client.get("/-/avatar/bob").await;
    assert_ne!(alice.text(), bob.text());
    assert_eq!(client.get("/-/avatar/alice").await.text(), alice.text());
    assert!(alice.header("set-cookie").is_none());
    client.get("/-/avatar/nobody").await.assert_status(404);
    server.shutdown().await;
}

#[tokio::test]
async fn the_password_form_needs_the_current_password() {
    let server = instance().await;
    let client = signed_in(&server, "alice").await;
    let page = "/user/settings/account";
    let fields = |current: &'static str, new: &'static str, confirm: &'static str| {
        [
            ("current_password", current),
            ("new_password", new),
            ("password_confirm", confirm),
        ]
    };

    let wrong = post(
        &client,
        page,
        page,
        &fields("not my password", NEW_PASSWORD, NEW_PASSWORD),
    )
    .await;
    wrong.assert_status(422);
    wrong.page().assert_exists("#current-error");
    assert!(!wrong.text().contains(NEW_PASSWORD));
    let mismatch = post(&client, page, page, &fields(PASSWORD, NEW_PASSWORD, "different")).await;
    mismatch.assert_status(422);
    mismatch.page().assert_exists("#confirm-error");
    let weak = post(&client, page, page, &fields(PASSWORD, "short", "short")).await;
    weak.assert_status(422);
    weak.page().assert_exists("#new-error");

    post(&client, page, page, &fields(PASSWORD, NEW_PASSWORD, NEW_PASSWORD))
        .await
        .assert_status(303);
    client
        .get_page("/user/settings/account?saved=1")
        .await
        .assert_exists("#saved");
    let fresh = server.client();
    assert_ne!(sign_in(&fresh, "alice", PASSWORD).await.status(), 303);
    assert_eq!(sign_in(&fresh, "alice", NEW_PASSWORD).await.status(), 303);
    server.shutdown().await;
}

#[tokio::test]
async fn language_and_theme_are_stored_and_applied() {
    let server = instance().await;
    let client = signed_in(&server, "alice").await;
    let page = "/user/settings/appearance";
    let p = client.get_page(page).await;
    p.assert_exists("select#language option[value=''][selected]")
        .assert_exists("input[name=theme][value=system][checked]")
        .assert_missing("html[data-theme]");

    let saved = post(&client, page, page, &[("language", "de"), ("theme", "dark")]).await;
    saved.assert_status(303);
    assert!(saved.header("set-cookie").unwrap().starts_with("cove_lang=de"));
    // The user's setting wins over the browser: German, dark, whatever Accept-Language says.
    let german = client
        .send(
            client
                .reqwest()
                .get(client.url("/user/settings"))
                .header("accept-language", "en"),
        )
        .await;
    german.assert_status(200);
    let p = german.page();
    p.assert_exists("html[lang=de][data-theme=dark]");
    assert_eq!(german.header("content-language"), Some("de"));
    let prefs = users::get_preferences(server.services(), &Actor::System, UserRef::Name("alice".into()))
        .await
        .unwrap();
    assert_eq!(
        (prefs.language.as_deref(), prefs.theme),
        (Some("de"), Theme::Dark)
    );

    // Another user and an anonymous visitor are not affected.
    let bob = signed_in(&server, "bob").await;
    bob.get_page("/")
        .await
        .assert_exists("html[lang=en]")
        .assert_missing("html[data-theme]");

    // Back to automatic: the cookie goes, the page follows the browser again.
    let reset = post(&client, page, page, &[("language", ""), ("theme", "system")]).await;
    reset.assert_status(303);
    assert!(reset.header("set-cookie").unwrap().contains("Max-Age=0"));
    let p = client.get_page("/user/settings").await;
    p.assert_exists("html[lang=en]")
        .assert_missing("html[data-theme]");
    // A forged value is refused.
    post(&client, page, page, &[("language", "xx"), ("theme", "dark")])
        .await
        .assert_status(400);
    server.shutdown().await;
}

#[tokio::test]
async fn access_tokens_are_created_listed_used_and_revoked() {
    let server = instance().await;
    let client = signed_in(&server, "alice").await;
    let page = "/user/settings/applications";
    let p = client.get_page(page).await;
    p.assert_exists("#tokens-empty")
        .assert_exists("select[name=scope_repository]")
        .assert_missing("select[name=scope_admin]");

    // No scope at all, and a name that is not allowed, are field errors.
    let none = post(&client, page, page, &[("name", "ci"), ("expires", "0")]).await;
    none.assert_status(422);
    none.page().assert_exists("#scopes-error");
    assert_eq!(none.page().attr("#token-name", "value").as_deref(), Some("ci"));

    let created = post(
        &client,
        page,
        page,
        &[
            ("name", "ci"),
            ("scope_repository", "write"),
            ("scope_issue", "read"),
            ("scope_user", "none"),
            ("read_only", "1"),
            ("expires", "30"),
        ],
    )
    .await;
    created.assert_status(200);
    assert_eq!(created.header("cache-control"), Some("no-store"));
    let secret = created.page().text("#new-token");
    assert!(secret.starts_with("cove_"), "{secret}");
    // The secret is shown once; the list has its prefix only.
    let listed = client.get_page(page).await;
    listed.assert_missing("#new-token");
    assert_eq!(listed.count(".token-row"), 1);
    assert!(listed.text(".token-row").contains("write:repository"));
    assert!(listed.text(".token-row").contains("read:issue"));
    assert!(!listed.source().contains(&secret));

    // The token works as the service sees it.
    let actor = tokens::authenticate_token(server.services(), &secret)
        .await
        .unwrap();
    assert!(actor.is_read_only());

    // A name is unique per user.
    let again = post(
        &client,
        page,
        page,
        &[("name", "CI"), ("scope_repository", "read"), ("expires", "0")],
    )
    .await;
    again.assert_status(422);
    again.page().assert_exists("#token-name-error");

    // Revoking removes it; another user cannot revoke it.
    let id = tokens::list_tokens(
        server.services(),
        &Actor::System,
        tokens::TokenQuery {
            user: Some("alice".into()),
        },
        Default::default(),
    )
    .await
    .unwrap()
    .items[0]
        .id
        .get();
    let bob = signed_in(&server, "bob").await;
    let revoke = format!("/user/settings/applications/{id}/revoke");
    post(&bob, "/user/settings/applications", &revoke, &[])
        .await
        .assert_status(303);
    assert!(
        tokens::authenticate_token(server.services(), &secret)
            .await
            .is_ok()
    );
    post(&client, page, &revoke, &[]).await.assert_status(303);
    assert!(
        tokens::authenticate_token(server.services(), &secret)
            .await
            .is_err()
    );
    client.get_page(page).await.assert_exists("#tokens-empty");
    server.shutdown().await;
}

#[tokio::test]
async fn administrators_may_pick_the_admin_scope() {
    let server = instance().await;
    let client = signed_in(&server, "root").await;
    client
        .get_page("/user/settings/applications")
        .await
        .assert_exists("select[name=scope_admin]");
    let _: &Ctx = server.services();
    server.shutdown().await;
}

#[tokio::test]
async fn oauth_applications_and_connected_applications_are_managed_on_the_page() {
    let server = instance().await;
    let client = signed_in(&server, "alice").await;
    let page = "/user/settings/applications";
    client
        .get_page(page)
        .await
        .assert_exists("#grants-empty")
        .assert_exists("#apps-empty");

    // A bad redirect address is a field error; the form keeps the name.
    let bad = post(
        &client,
        page,
        "/user/settings/applications/oauth",
        &[("name", "Agent"), ("redirect_uris", "http://evil.example/cb")],
    )
    .await;
    bad.assert_status(422);
    bad.page().assert_exists("#app-redirects-error");
    assert_eq!(bad.page().attr("#app-name", "value").as_deref(), Some("Agent"));

    let created = post(
        &client,
        page,
        "/user/settings/applications/oauth",
        &[
            ("name", "Agent"),
            ("redirect_uris", "https://client.example/cb\nhttp://127.0.0.1/cb"),
            ("confidential", "1"),
        ],
    )
    .await;
    created.assert_status(200);
    assert_eq!(created.header("cache-control"), Some("no-store"));
    let secret = created.page().text("#new-client-secret");
    assert!(secret.starts_with("cove_cs_"), "{secret}");
    let listed = client.get_page(page).await;
    listed.assert_missing("#new-client-secret");
    assert_eq!(listed.count(".app-row"), 1);
    assert!(!listed.source().contains(&secret));

    let href = listed.attr(".app-row a", "href").unwrap();
    let id: i64 = href.rsplit('/').next().unwrap().parse().unwrap();
    let edit = format!("/user/settings/applications/oauth/{id}");
    client.get_page(&edit).await.assert_exists("#app-rotate-form");
    let saved = post(
        &client,
        &edit,
        &edit,
        &[
            ("name", "Agent 2"),
            ("redirect_uris", "https://client.example/cb"),
        ],
    )
    .await;
    saved.assert_status(303);

    // Another user neither sees nor changes it.
    let bob = signed_in(&server, "bob").await;
    bob.get(&edit).await.assert_status(404);
    post(&bob, page, &format!("{edit}/delete"), &[])
        .await
        .assert_status(404);

    let rotated = post(&client, &edit, &format!("{edit}/secret"), &[]).await;
    rotated.assert_status(200);
    assert_ne!(rotated.page().text("#new-client-secret"), secret);

    post(&client, &edit, &format!("{edit}/delete"), &[])
        .await
        .assert_status(303);
    client.get_page(page).await.assert_exists("#apps-empty");
    server.shutdown().await;
}

// ---------------------------------------------------------------------------------------------------
// E04.10: sessions and devices

#[tokio::test]
async fn the_sessions_page_lists_devices_and_revokes_sessions() {
    let server = instance().await;
    let here = signed_in(&server, "alice").await;
    let other = signed_in(&server, "alice").await;
    let page = "/user/settings/sessions";

    let listed = here.get_page(page).await;
    listed
        .assert_count(".session-row", 2)
        .assert_count("#current-session", 1)
        .assert_exists("#revoke-others");

    // The other browser is still signed in; revoking its session signs it out at its next request.
    other
        .get_page("/user/settings")
        .await
        .assert_exists("#avatar-section");
    let sessions = cove_core::sessions::list_sessions(
        server.services(),
        &Actor::System,
        Some(UserRef::Name("alice".into())),
    )
    .await
    .unwrap();
    assert_eq!(sessions.len(), 2);
    let own = here_session_id(&here).await;
    let revoked = sessions.iter().find(|s| s.id != own).unwrap().id;
    post(
        &here,
        page,
        &format!("/user/settings/sessions/{}/revoke", revoked.get()),
        &[],
    )
    .await
    .assert_status(303);
    let after = other.get("/user/settings").await;
    after.assert_status(303);
    assert!(after.header("location").unwrap().starts_with("/user/login"));
    here.get_page(page).await.assert_count(".session-row", 1);
    server.shutdown().await;
}

async fn here_session_id(client: &TestClient) -> cove_core::SessionId {
    // The row marked as current on the page is the one this client uses.
    let page = client.get_page("/user/settings/sessions").await;
    let id = page
        .attr("#current-session", "data-session")
        .expect("the current session is marked with its id");
    cove_core::SessionId::new(id.parse().unwrap())
}

#[tokio::test]
async fn revoking_all_other_sessions_keeps_this_one_and_signing_out_the_current_one_works() {
    let server = instance().await;
    let here = signed_in(&server, "alice").await;
    let a = signed_in(&server, "alice").await;
    let b = signed_in(&server, "alice").await;
    let page = "/user/settings/sessions";

    post(&here, page, "/user/settings/sessions/revoke-others", &[])
        .await
        .assert_status(303);
    for gone in [&a, &b] {
        gone.get("/user/settings").await.assert_status(303);
    }
    here.get_page(page)
        .await
        .assert_count(".session-row", 1)
        .assert_missing("#revoke-others");

    let own = here_session_id(&here).await;
    let response = post(
        &here,
        page,
        &format!("/user/settings/sessions/{}/revoke", own.get()),
        &[],
    )
    .await;
    response.assert_status(303);
    assert!(response.header("set-cookie").unwrap().contains("Max-Age=0"));
    here.get("/user/settings").await.assert_status(303);
    server.shutdown().await;
}

#[tokio::test]
async fn changing_the_password_ends_other_sessions_and_keeps_this_browser_signed_in() {
    let server = instance().await;
    let here = signed_in(&server, "alice").await;
    let elsewhere = signed_in(&server, "alice").await;
    let page = "/user/settings/account";
    let changed = post(
        &here,
        page,
        page,
        &[
            ("current_password", PASSWORD),
            ("new_password", NEW_PASSWORD),
            ("password_confirm", NEW_PASSWORD),
        ],
    )
    .await;
    changed.assert_status(303);
    // A new session value was set for this browser.
    assert!(changed.header("set-cookie").unwrap().contains("cove_session="));
    here.get_page("/user/settings")
        .await
        .assert_exists("#avatar-section");
    elsewhere.get("/user/settings").await.assert_status(303);
    server.shutdown().await;
}

// ---------------------------------------------------------------------------------------------------
// E04.11: account deletion and data export

#[tokio::test]
async fn the_account_can_be_deleted_after_the_form_and_signing_in_cancels_it() {
    let server = instance().await;
    let client = signed_in(&server, "bob").await;
    let page = "/user/settings/account";
    client
        .get_page(page)
        .await
        .assert_exists("#danger-zone #delete-form")
        .assert_missing("#delete-blockers");

    // A wrong name or password changes nothing and says why.
    let wrong_name = post(
        &client,
        page,
        "/user/settings/account/delete",
        &[("confirm", "alice"), ("password", PASSWORD)],
    )
    .await;
    wrong_name.assert_status(303);
    assert_eq!(
        wrong_name.location(),
        Some("/user/settings/account?delete_error=confirm#danger-zone")
    );
    client
        .get_page("/user/settings/account?delete_error=confirm")
        .await
        .assert_exists("#delete-error");
    let wrong_password = post(
        &client,
        page,
        "/user/settings/account/delete",
        &[("confirm", "bob"), ("password", "nope")],
    )
    .await;
    assert!(
        wrong_password
            .location()
            .unwrap()
            .contains("delete_error=password")
    );
    client
        .get_page("/user/settings")
        .await
        .assert_exists("#avatar-section");

    let done = post(
        &client,
        page,
        "/user/settings/account/delete",
        &[("confirm", "Bob"), ("password", PASSWORD)],
    )
    .await;
    done.assert_status(303);
    assert_eq!(done.location(), Some("/user/login"));
    assert!(done.header("set-cookie").unwrap().contains("Max-Age=0"));
    let pending =
        users::account_deletion_status(server.services(), &Actor::System, UserRef::Name("bob".into()))
            .await
            .unwrap();
    assert!(pending.is_some());
    client.get("/user/settings").await.assert_status(303);

    // Signing in during the grace period cancels the deletion.
    let again = server.client();
    sign_in(&again, "bob", PASSWORD).await.assert_status(303);
    again
        .get_page("/user/settings")
        .await
        .assert_exists("#avatar-section");
    let pending =
        users::account_deletion_status(server.services(), &Actor::System, UserRef::Name("bob".into()))
            .await
            .unwrap();
    assert_eq!(pending, None);
    server.shutdown().await;
}

#[tokio::test]
async fn owning_a_repository_blocks_the_deletion_form() {
    let server = instance().await;
    let ctx = server.services();
    let alice = users::user_actor(ctx, &Actor::System, "alice".into())
        .await
        .unwrap();
    cove_core::repos::create_repository(
        ctx,
        &alice,
        cove_core::repos::CreateRepository {
            name: "keep-me".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let client = signed_in(&server, "alice").await;
    let page = client.get_page("/user/settings/account").await;
    page.assert_exists("#delete-blockers")
        .assert_count(".blocker-repository", 1)
        .assert_missing("#delete-form");
    assert_eq!(page.text(".blocker-repository"), "keep-me");
    // Posting anyway is refused by the service.
    let refused = post(
        &client,
        "/user/settings/account",
        "/user/settings/account/delete",
        &[("confirm", "alice"), ("password", PASSWORD)],
    )
    .await;
    assert!(refused.location().unwrap().contains("delete_error=blocked"));
    client
        .get_page("/user/settings")
        .await
        .assert_exists("#avatar-section");
    server.shutdown().await;
}

#[tokio::test]
async fn the_data_export_is_a_json_download_without_secrets() {
    let server = instance().await;
    let client = signed_in(&server, "alice").await;
    client
        .get_page("/user/settings/account")
        .await
        .assert_exists("#export-link[href='/user/settings/account/export']");
    let response = client.get("/user/settings/account/export").await;
    response.assert_status(200);
    assert_eq!(response.header("content-type"), Some("application/json"));
    assert!(
        response
            .header("content-disposition")
            .unwrap()
            .starts_with("attachment")
    );
    assert_eq!(response.header("cache-control"), Some("no-store"));
    let text = response.text();
    let doc: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(doc["account"]["name"], "alice");
    assert!(!text.contains(PASSWORD));
    assert!(!text.contains("argon2"));
    // Anonymous visitors are sent to sign in.
    server
        .client()
        .get("/user/settings/account/export")
        .await
        .assert_status(303);
    server.shutdown().await;
}

const ED25519: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIKu1k9GrmGOYxe1+IrSbhxxdx29GjOQ9Z9Ep5VxXEUBW laptop@home";
const ED25519_FP: &str = "SHA256:Wln6WrajiGElUI/jtyNqEeGEMbne0h9+rcfPsc+nXes";
const RSA2048: &str = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQCzm6725bZ9EnqfpGSBTEXpzE73/LJ9euHIKb0YOh0dagQrIALU7i2CnppAWkbMAC+BDEEqITlZjNloKGEqmpwu8qOXuzIZBY25zBmWyHnHaB18w/pVBT3vlksMZpuy1FAVKDnUz1HwCiJTuU+GQD7gdHAZ42F4leDqwSNJBiq3imasXLuRqvCjhidl+CweQC1LarDZZk0J+mOD1Q3o0J31UcmCFtzDGlJNRBUMHwy/FZbyxEElB1l3ZAQrsOVAXtIBzr80XCZQH6D2NBlbi7XlIeEPVOmtTTAjxtpCntUzH68+E6Yl2rz5MRzi2TijOTf0lm89xokZ43ouStjjT4rj old";

#[tokio::test]
async fn ssh_keys_are_added_listed_and_deleted() {
    let server = instance().await;
    let client = signed_in(&server, "alice").await;
    let page = "/user/settings/keys";
    client
        .get_page(page)
        .await
        .assert_exists("#keys-empty")
        .assert_missing(".key-row");

    // Weak and malformed keys are field errors that keep what was typed.
    let weak = post(&client, page, page, &[("key", RSA2048), ("title", "")]).await;
    weak.assert_status(422);
    weak.page().assert_exists("#key-public-error");
    assert!(weak.page().text("#key-public-error").contains("weak"));
    let junk = post(&client, page, page, &[("key", "hello"), ("title", "x")]).await;
    junk.assert_status(422);
    assert_eq!(junk.page().text("#key-public"), "hello");
    assert_eq!(junk.page().attr("#key-title", "value").as_deref(), Some("x"));

    // A good key: the comment is the title, the fingerprint is shown.
    post(&client, page, page, &[("key", ED25519), ("title", "")])
        .await
        .assert_status(303);
    let listed = client.get_page(page).await;
    assert_eq!(listed.count(".key-row"), 1);
    assert!(listed.text(".key-row").contains("laptop@home"));
    assert!(listed.text(".key-row").contains(ED25519_FP));
    assert!(listed.text(".key-row").contains("ssh-ed25519"));

    // The same key again, here or for another user, is refused.
    let again = post(&client, page, page, &[("key", ED25519), ("title", "")]).await;
    again.assert_status(422);
    assert!(again.page().text("#key-public-error").contains("already"));
    let bob = signed_in(&server, "bob").await;
    post(&bob, page, page, &[("key", ED25519), ("title", "")])
        .await
        .assert_status(422);

    // The page is translated.
    let german = client
        .send(
            client
                .reqwest()
                .get(client.url(page))
                .header("accept-language", "de"),
        )
        .await;
    german
        .page()
        .assert_text("#keys h2", "SSH-Schlüssel")
        .assert_exists("#key-form");

    // Another user cannot delete it; its owner can.
    let id = ssh_keys::list_keys(
        server.services(),
        &Actor::System,
        ssh_keys::SshKeyQuery {
            user: Some("alice".into()),
        },
        Default::default(),
    )
    .await
    .unwrap()
    .items[0]
        .id
        .get();
    let delete = format!("/user/settings/keys/{id}/delete");
    post(&bob, page, &delete, &[]).await.assert_status(303);
    assert_eq!(client.get_page(page).await.count(".key-row"), 1);
    post(&client, page, &delete, &[]).await.assert_status(303);
    client.get_page(page).await.assert_exists("#keys-empty");
    server.shutdown().await;
}
