//! The admin, organization and user operations of E09.16: cron, e-mail lists, user management, badges,
//! catalogs, markup, NodeInfo, blocks, organization labels, avatars and the settings of the user.

use base64ct::{Base64, Encoding};
use cove_test::contract::Case;
use serde_json::{Value, json};

use crate::support::{Auth, PASSWORD, World, body};

/// A call whose answer the description types differently from what is sent (HTML text, a single object).
async fn typed(
    w: &mut World,
    method: &str,
    template: &str,
    body: Option<Value>,
    auth: Auth<'_>,
    schema: Value,
) -> cove_test::TestResponse {
    let r = w
        .call(
            method,
            template,
            &[],
            "",
            body,
            auth,
            Case {
                schema: Some(schema),
                ..Case::default()
            },
        )
        .await;
    assert_eq!(r.status(), 200, "{method} {template}: {}", r.text());
    r
}

fn html() -> Value {
    json!({"type": "file"})
}

fn settings_schema() -> Value {
    json!({"$ref": "#/definitions/UserSettings"})
}

const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAgAAAAICAIAAABLbSncAAAAEklEQVR4nGP4z8CAFWEXHbQSACj/P8Fu7N9hAAAAAElFTkSuQmCC";

fn key_line() -> String {
    let mut blob = Vec::new();
    blob.extend_from_slice(&11u32.to_be_bytes());
    blob.extend_from_slice(b"ssh-ed25519");
    blob.extend_from_slice(&32u32.to_be_bytes());
    blob.extend((0u8..32).map(|n| n.wrapping_mul(11).wrapping_add(5)));
    format!("ssh-ed25519 {} admin-api-test", Base64::encode_string(&blob))
}

pub async fn run(w: &mut World) {
    let alice = w.alice.clone();
    let bob = w.bob.clone();
    let root = w.root.clone();
    let a = Auth::Token(&alice);
    let b = Auth::Token(&bob);
    let rt = Auth::Token(&root);

    // Cron.
    let r = w.expect(200, "GET", "/admin/cron", &[], "", None, rt).await;
    let tasks = body(&r);
    let task = tasks[0]["name"].as_str().expect("a task").to_owned();
    w.expect(403, "GET", "/admin/cron", &[], "", None, b).await;
    w.expect(
        204,
        "POST",
        "/admin/cron/{task}",
        &[("task", &task)],
        "",
        None,
        rt,
    )
    .await;
    w.expect(
        404,
        "POST",
        "/admin/cron/{task}",
        &[("task", "nothing")],
        "",
        None,
        rt,
    )
    .await;

    // E-mail addresses, organizations, registration token.
    let r = w.expect(200, "GET", "/admin/emails", &[], "", None, rt).await;
    assert!(body(&r).as_array().unwrap().len() >= 3);
    let r = w
        .expect(200, "GET", "/admin/emails/search", &[], "q=alice", None, rt)
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 1);
    w.expect(403, "GET", "/admin/emails", &[], "", None, b).await;
    let r = w.expect(200, "GET", "/admin/orgs", &[], "", None, rt).await;
    assert!(
        body(&r)
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["username"] == "acme")
    );
    let r = w
        .expect(200, "GET", "/admin/runners/registration-token", &[], "", None, rt)
        .await;
    assert!(body(&r)["token"].is_string());

    // Users.
    w.expect(200, "GET", "/admin/users", &[], "", None, rt).await;
    w.expect(403, "GET", "/admin/users", &[], "", None, a).await;
    for name in ["carol", "dave"] {
        w.expect(
            201,
            "POST",
            "/admin/users",
            &[],
            "",
            Some(json!({
                "username": name,
                "email": format!("{name}@example.org"),
                "password": PASSWORD,
                "full_name": name,
                "login_name": name,
                "source_id": 0,
                "must_change_password": false,
            })),
            rt,
        )
        .await;
    }
    let r = w
        .expect(
            200,
            "PATCH",
            "/admin/users/{username}",
            &[("username", "carol")],
            "",
            Some(json!({
                "login_name": "carol",
                "source_id": 0,
                "full_name": "Carol Changed",
                "email": "carol.changed@example.org",
                "active": true,
                "website": "https://example.org",
            })),
            rt,
        )
        .await;
    assert_eq!(body(&r)["full_name"], "Carol Changed");

    // Badges.
    let carol = [("username", "carol")];
    w.expect(
        204,
        "POST",
        "/admin/users/{username}/badges",
        &carol,
        "",
        Some(json!({"badge_slugs": ["tester", "early-adopter"]})),
        rt,
    )
    .await;
    let r = w
        .expect(200, "GET", "/admin/users/{username}/badges", &carol, "", None, rt)
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 2);
    w.expect(
        204,
        "DELETE",
        "/admin/users/{username}/badges",
        &carol,
        "",
        Some(json!({"badge_slugs": ["tester"]})),
        rt,
    )
    .await;

    // Keys.
    let r = w
        .expect(
            201,
            "POST",
            "/admin/users/{username}/keys",
            &carol,
            "",
            Some(json!({"title": "admin key", "key": key_line()})),
            rt,
        )
        .await;
    let key_id = body(&r)["id"].as_i64().unwrap().to_string();
    w.expect(
        204,
        "DELETE",
        "/admin/users/{username}/keys/{id}",
        &[("username", "carol"), ("id", &key_id)],
        "",
        None,
        rt,
    )
    .await;

    // An organization and a repository for the user, then the rename.
    w.expect(
        201,
        "POST",
        "/admin/users/{username}/orgs",
        &carol,
        "",
        Some(json!({"username": "carolorg", "full_name": "Carol Org"})),
        rt,
    )
    .await;
    w.expect(
        201,
        "POST",
        "/admin/users/{username}/repos",
        &carol,
        "",
        Some(json!({"name": "carolrepo", "private": false})),
        rt,
    )
    .await;
    w.expect(
        204,
        "POST",
        "/admin/users/{username}/rename",
        &carol,
        "",
        Some(json!({"new_username": "carol2"})),
        rt,
    )
    .await;
    let carol2 = [("username", "carol2")];
    // The user owns a repository: 422 until purged.
    w.expect(422, "DELETE", "/admin/users/{username}", &carol2, "", None, rt)
        .await;
    w.expect(
        403,
        "DELETE",
        "/admin/users/{username}",
        &[("username", "dave")],
        "",
        None,
        b,
    )
    .await;
    w.expect(
        204,
        "DELETE",
        "/admin/users/{username}",
        &[("username", "dave")],
        "",
        None,
        rt,
    )
    .await;

    // Catalogs.
    let r = w
        .expect(200, "GET", "/gitignore/templates", &[], "", None, Auth::None)
        .await;
    let first = body(&r)[0].as_str().unwrap().to_owned();
    w.expect(
        200,
        "GET",
        "/gitignore/templates/{name}",
        &[("name", &first)],
        "",
        None,
        Auth::None,
    )
    .await;
    w.expect(
        404,
        "GET",
        "/gitignore/templates/{name}",
        &[("name", "NoSuchTemplate")],
        "",
        None,
        Auth::None,
    )
    .await;
    let r = w.expect(200, "GET", "/label/templates", &[], "", None, a).await;
    let set = body(&r)[0].as_str().unwrap().to_owned();
    let r = w
        .expect(
            200,
            "GET",
            "/label/templates/{name}",
            &[("name", &set)],
            "",
            None,
            a,
        )
        .await;
    assert!(!body(&r).as_array().unwrap().is_empty());
    let r = w.expect(200, "GET", "/licenses", &[], "", None, Auth::None).await;
    let key = body(&r)[0]["key"].as_str().unwrap().to_owned();
    let r = w
        .expect(
            200,
            "GET",
            "/licenses/{name}",
            &[("name", &key)],
            "",
            None,
            Auth::None,
        )
        .await;
    assert!(!body(&r)["body"].as_str().unwrap().is_empty());

    // Markup.
    let r = typed(
        w,
        "POST",
        "/markdown",
        Some(json!({"Text": "# Title\n\n<script>x</script>", "Mode": "markdown"})),
        a,
        html(),
    )
    .await;
    let page = r.text();
    assert!(page.contains("<h1") && !page.contains("<script"), "{page}");
    let r = typed(
        w,
        "POST",
        "/markdown/raw",
        Some(Value::String("**bold**".into())),
        a,
        html(),
    )
    .await;
    assert!(r.text().contains("bold"), "{}", r.text());
    typed(
        w,
        "POST",
        "/markup",
        Some(json!({"Text": "# T", "Mode": "file", "FilePath": "README.md"})),
        a,
        html(),
    )
    .await;
    let r = w.expect(200, "GET", "/nodeinfo", &[], "", None, Auth::None).await;
    assert_eq!(body(&r)["software"]["name"], "ferabido-cove");

    // An organization's repository through the alias.
    w.expect(
        201,
        "POST",
        "/org/{org}/repos",
        &[("org", "acme")],
        "",
        Some(json!({"name": "extra", "private": false})),
        a,
    )
    .await;

    // Avatars.
    let acme = [("org", "acme")];
    w.expect(
        204,
        "POST",
        "/orgs/{org}/avatar",
        &acme,
        "",
        Some(json!({"image": PNG})),
        a,
    )
    .await;
    w.expect(204, "DELETE", "/orgs/{org}/avatar", &acme, "", None, a)
        .await;
    w.expect(
        204,
        "POST",
        "/user/avatar",
        &[],
        "",
        Some(json!({"image": PNG})),
        b,
    )
    .await;
    w.expect(204, "DELETE", "/user/avatar", &[], "", None, b).await;

    // Blocks of the user and of the organization.
    let bobname = [("username", "bob")];
    w.expect(404, "GET", "/user/blocks/{username}", &bobname, "", None, a)
        .await;
    w.expect(
        204,
        "PUT",
        "/user/blocks/{username}",
        &bobname,
        "note=spam",
        None,
        a,
    )
    .await;
    w.expect(204, "GET", "/user/blocks/{username}", &bobname, "", None, a)
        .await;
    let r = w.expect(200, "GET", "/user/blocks", &[], "", None, a).await;
    assert_eq!(body(&r)[0]["login"], "bob");
    w.expect(204, "DELETE", "/user/blocks/{username}", &bobname, "", None, a)
        .await;
    let org_bob = [("org", "acme"), ("username", "bob")];
    w.expect(
        204,
        "PUT",
        "/orgs/{org}/blocks/{username}",
        &org_bob,
        "note=x",
        None,
        a,
    )
    .await;
    w.expect(204, "GET", "/orgs/{org}/blocks/{username}", &org_bob, "", None, a)
        .await;
    let r = w
        .expect(200, "GET", "/orgs/{org}/blocks", &acme, "", None, a)
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 1);
    w.expect(403, "PUT", "/orgs/{org}/blocks/{username}", &org_bob, "", None, b)
        .await;
    w.expect(
        204,
        "DELETE",
        "/orgs/{org}/blocks/{username}",
        &org_bob,
        "",
        None,
        a,
    )
    .await;

    // Organization labels.
    let r = w
        .expect(
            201,
            "POST",
            "/orgs/{org}/labels",
            &acme,
            "",
            Some(json!({"name": "triage", "color": "00aabb", "description": "to look at"})),
            a,
        )
        .await;
    let label = body(&r)["id"].as_i64().unwrap().to_string();
    let one = [("org", "acme"), ("id", &label)];
    w.expect(200, "GET", "/orgs/{org}/labels", &acme, "", None, a)
        .await;
    w.expect(200, "GET", "/orgs/{org}/labels/{id}", &one, "", None, a)
        .await;
    w.expect(
        200,
        "PATCH",
        "/orgs/{org}/labels/{id}",
        &one,
        "",
        Some(json!({"color": "#ff0000"})),
        a,
    )
    .await;
    w.expect(403, "DELETE", "/orgs/{org}/labels/{id}", &one, "", None, b)
        .await;
    w.expect(204, "DELETE", "/orgs/{org}/labels/{id}", &one, "", None, a)
        .await;

    // Teams.
    let r = w
        .expect(200, "GET", "/orgs/{org}/teams/search", &acme, "q=own", None, a)
        .await;
    let found = body(&r);
    assert_eq!(found["ok"], true);
    let team = found["data"][0]["id"].as_i64().unwrap().to_string();
    w.expect(
        200,
        "GET",
        "/teams/{id}/activities/feeds",
        &[("id", &team)],
        "",
        None,
        a,
    )
    .await;
    let r = w.expect(200, "GET", "/user/teams", &[], "", None, a).await;
    assert!(!body(&r).as_array().unwrap().is_empty());

    // Hooks of the user.
    let r = w
        .expect(
            201,
            "POST",
            "/user/hooks",
            &[],
            "",
            Some(json!({
                "type": "gitea",
                "config": {"url": "http://127.0.0.1:9/hook", "content_type": "json"},
                "events": ["push"],
                "active": true,
            })),
            a,
        )
        .await;
    let hook = body(&r)["id"].as_i64().unwrap().to_string();
    let hook_vars = [("id", hook.as_str())];
    w.expect(200, "GET", "/user/hooks", &[], "", None, a).await;
    w.expect(200, "GET", "/user/hooks/{id}", &hook_vars, "", None, a)
        .await;
    w.expect(
        200,
        "PATCH",
        "/user/hooks/{id}",
        &hook_vars,
        "",
        Some(json!({"active": false})),
        a,
    )
    .await;
    w.expect(204, "DELETE", "/user/hooks/{id}", &hook_vars, "", None, a)
        .await;

    // Settings and lists of the user.
    typed(w, "GET", "/user/settings", None, a, settings_schema()).await;
    let r = typed(
        w,
        "PATCH",
        "/user/settings",
        Some(json!({"full_name": "Alice Changed", "theme": "dark", "language": "de", "hide_activity": true})),
        a,
        settings_schema(),
    )
    .await;
    let settings = body(&r);
    assert_eq!(settings["theme"], "dark");
    assert_eq!(settings["hide_activity"], true);
    typed(
        w,
        "PATCH",
        "/user/settings",
        Some(json!({"hide_activity": false})),
        a,
        settings_schema(),
    )
    .await;
    w.expect(200, "GET", "/user/times", &[], "", None, a).await;
    let r = w
        .expect(
            200,
            "GET",
            "/users/{username}/orgs",
            &[("username", "alice")],
            "",
            None,
            a,
        )
        .await;
    assert!(
        body(&r)
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["username"] == "acme")
    );
    w.expect(
        200,
        "GET",
        "/users/{username}/subscriptions",
        &[("username", "alice")],
        "",
        None,
        a,
    )
    .await;
}
