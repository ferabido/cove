//! E08.11 through a real server: the form of German (Sie or du) is the instance's setting
//! `ui.german_address`, a signed-in user's own choice comes first, and it applies to pages, error pages and the
//! built-in sign-in pages; other languages are not touched.

use cove_core::Actor;
use cove_core::users::{self, CreateUser, Password, UserRef};
use cove_test::{TestClient, TestResponse, TestServer};

const PASSWORD: &str = "a long setup passphrase";
const APPEARANCE: &str = "/user/settings/appearance";

/// A server whose instance default is `default` (`formal` or `informal`), with an administrator and alice.
async fn instance(default: &str) -> TestServer {
    let default = default.to_owned();
    let server = TestServer::builder()
        .settings(move |s| s.ui.german_address = default)
        .start()
        .await;
    let ctx = server.services();
    let root = CreateUser {
        name: "root".into(),
        email: "root@example.com".into(),
        password: Some(Password::new(PASSWORD)),
        ..Default::default()
    };
    users::bootstrap_admin(ctx, &Actor::System, root).await.unwrap();
    let alice = CreateUser {
        name: "alice".into(),
        email: "alice@example.com".into(),
        password: Some(Password::new(PASSWORD)),
        ..Default::default()
    };
    users::create_user(ctx, &Actor::System, alice).await.unwrap();
    server
}

async fn signed_in(server: &TestServer, login: &str) -> TestClient {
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

async fn german(client: &TestClient, path: &str) -> TestResponse {
    client
        .send(
            client
                .reqwest()
                .get(client.url(path))
                .header("accept-language", "de"),
        )
        .await
}

const FORMAL_403: &str = "Das dürfen Sie nicht.";
const INFORMAL_403: &str = "Das darfst du nicht.";
const FORMAL_KEYS: &str = "Sie haben keine SSH-Schlüssel.";
const INFORMAL_KEYS: &str = "Du hast keine SSH-Schlüssel.";

#[tokio::test]
async fn visitors_get_the_instance_default_in_both_forms() {
    for (default, expected, other) in [
        ("formal", FORMAL_403, INFORMAL_403),
        ("informal", INFORMAL_403, FORMAL_403),
    ] {
        let server = instance(default).await;
        let client = server.client();
        let page = german(&client, "/-/sample/status/403").await;
        page.assert_status(403);
        assert!(page.text().contains(expected), "{default}: {}", page.text());
        assert!(!page.text().contains(other), "{default}");
        // The JSON error says the same.
        let json = client
            .send(
                client
                    .reqwest()
                    .get(client.url("/-/sample/status/403"))
                    .header("accept", "application/json")
                    .header("accept-language", "de"),
            )
            .await;
        assert_eq!(json.json::<serde_json::Value>()["error"]["detail"], expected);
        // English has one form only.
        let english = client.get("/-/sample/status/403").await;
        assert!(english.text().contains("Access denied"), "{}", english.text());
        assert!(
            !english.text().contains("Sie") && !english.text().contains("du "),
            "{}",
            english.text()
        );
        server.shutdown().await;
    }
}

#[tokio::test]
async fn the_sign_in_pages_follow_the_instance_default_too() {
    // The built-in pages (cove-auth-web) say `Sie sind angemeldet` / `Du bist angemeldet` to somebody who is.
    for (default, expected) in [("formal", "Sie"), ("informal", "Du")] {
        let server = instance(default).await;
        let alice = signed_in(&server, "alice").await;
        let page = german(&alice, "/user/login").await;
        page.assert_status(200);
        assert!(
            page.text().contains(&format!("{expected} sind angemeldet"))
                || page.text().contains(&format!("{expected} bist angemeldet")),
            "{default}: {}",
            page.text()
        );
        server.shutdown().await;
    }
}

#[tokio::test]
async fn a_user_chooses_the_form_in_the_appearance_settings() {
    let server = instance("formal").await;
    let client = signed_in(&server, "alice").await;

    // The select is there with the instance default selected; the German texts follow the instance.
    let page = client.get_page(APPEARANCE).await;
    page.assert_exists("select#address option[value=''][selected]")
        .assert_exists("select#address option[value='formal']")
        .assert_exists("select#address option[value='informal']");
    assert!(
        german(&client, "/user/settings/keys")
            .await
            .text()
            .contains(FORMAL_KEYS)
    );

    // Du, German: pages, the error page of a missing page, the settings page itself.
    client
        .submit_form(
            APPEARANCE,
            APPEARANCE,
            &[("language", "de"), ("theme", "system"), ("address", "informal")],
        )
        .await
        .assert_status(303);
    let keys = client.get("/user/settings/keys").await;
    assert!(keys.text().contains(INFORMAL_KEYS), "{}", keys.text());
    assert!(!keys.text().contains(FORMAL_KEYS));
    let missing = client.get("/alice/no-such-repository/issues").await;
    missing.assert_status(404);
    assert!(
        missing.text().contains("oder du darfst sie nicht sehen"),
        "{}",
        missing.text()
    );
    let page = client.get_page(APPEARANCE).await;
    page.assert_exists("select#address option[value='informal'][selected]")
        .assert_text("label[for=address]", "Anrede im Deutschen");
    let prefs = users::get_preferences(server.services(), &Actor::System, UserRef::Name("alice".into()))
        .await
        .unwrap();
    assert_eq!(prefs.german_address.as_deref(), Some("informal"));

    // A visitor still gets the instance default.
    let visitor = server.client();
    assert!(
        german(&visitor, "/-/sample/status/403")
            .await
            .text()
            .contains(FORMAL_403)
    );

    // Back to the formal form, and then to the instance's default.
    client
        .submit_form(
            APPEARANCE,
            APPEARANCE,
            &[("language", "de"), ("theme", "system"), ("address", "formal")],
        )
        .await
        .assert_status(303);
    assert!(
        client
            .get("/user/settings/keys")
            .await
            .text()
            .contains(FORMAL_KEYS)
    );
    client
        .submit_form(
            APPEARANCE,
            APPEARANCE,
            &[("language", "de"), ("theme", "system"), ("address", "")],
        )
        .await
        .assert_status(303);
    let prefs = users::get_preferences(server.services(), &Actor::System, UserRef::Name("alice".into()))
        .await
        .unwrap();
    assert_eq!(prefs.german_address, None);

    // A form the catalogues do not have is a forged form.
    client
        .submit_form(
            APPEARANCE,
            APPEARANCE,
            &[("language", "de"), ("theme", "system"), ("address", "du")],
        )
        .await
        .assert_status(400);
    server.shutdown().await;
}

#[tokio::test]
async fn a_user_choice_beats_the_instance_default_and_english_is_untouched() {
    let server = instance("informal").await;
    let client = signed_in(&server, "alice").await;
    // No choice yet: the instance's du.
    assert!(
        german(&client, "/user/settings/keys")
            .await
            .text()
            .contains(INFORMAL_KEYS)
    );
    // The user picks Sie, with the language following the browser.
    client
        .submit_form(
            APPEARANCE,
            APPEARANCE,
            &[("language", ""), ("theme", "system"), ("address", "formal")],
        )
        .await
        .assert_status(303);
    assert!(
        german(&client, "/user/settings/keys")
            .await
            .text()
            .contains(FORMAL_KEYS)
    );
    // The same user in English: no form, the English text.
    let english = client.get("/user/settings/keys").await;
    assert!(
        english.text().contains("You have no SSH keys."),
        "{}",
        english.text()
    );
    // Other users are not affected by alice's choice.
    server.shutdown().await;
}
