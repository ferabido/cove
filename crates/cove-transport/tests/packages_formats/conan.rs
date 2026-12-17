//! Conan 2: the requests of the Conan client (ping, authenticate, revisions, files, search, delete),
//! replayed by hand. A real client round trip is `CLIENTS=conan scripts/packages-clients.sh`.

use serde_json::Value;

use crate::formats::*;

const RREV: &str = "0123456789abcdef0123456789abcdef";
const PID: &str = "63fead0844576fc02943e16909f08fcdddd6f44b";
const PREV: &str = "a69e47eaed7bfbb5796ad405f4ba0721";
const BASE: &str = "/api/packages/alice/conan/v2/conans";

async fn upload_hello(server: &cove_test::TestServer, reference: &str, rrev: &str, prev: &str) {
    for (file, body) in [
        ("conanfile.py", &b"class Hello: pass\n"[..]),
        ("conanmanifest.txt", b"1700000000\n"),
        ("conan_export.tgz", b"export"),
    ] {
        put(
            server,
            "alice",
            &format!("{BASE}/{reference}/revisions/{rrev}/files/{file}"),
            body.to_vec(),
        )
        .await
        .assert_status(201);
    }
    let info = "[settings]\n    arch=x86_64\n    os=Linux\n\n[requires]\n    zlib/1.3\n\n[options]\n    shared=False\n\n[recipe_hash]\n    abc123\n";
    for (file, body) in [
        ("conaninfo.txt", info.as_bytes()),
        ("conanmanifest.txt", b"1700000001\n"),
        ("conan_package.tgz", b"package"),
    ] {
        put(
            server,
            "alice",
            &format!("{BASE}/{reference}/revisions/{rrev}/packages/{PID}/revisions/{prev}/files/{file}"),
            body.to_vec(),
        )
        .await
        .assert_status(201);
    }
}

#[tokio::test]
async fn conan_remote_ping_login_upload_list_download_search_and_delete() {
    let server = server_with_alice_and_bob().await;
    let client = server.client();
    let root = "/api/packages/alice/conan";

    // The client first asks for the capabilities; revisions are the only one it needs.
    let ping = client.get(&format!("{root}/v1/ping")).await.expect_status(200);
    assert_eq!(ping.header("x-conan-server-capabilities"), Some("revisions"));

    // Login: Basic credentials give a token that works as a Bearer token.
    client
        .get(&format!("{root}/v2/users/authenticate"))
        .await
        .assert_status(401);
    client
        .get(&format!("{root}/v2/users/check_credentials"))
        .await
        .assert_status(401);
    let token = client
        .send(as_user(
            client
                .reqwest()
                .get(client.url(&format!("{root}/v2/users/authenticate"))),
            "alice",
        ))
        .await
        .expect_status(200)
        .text();
    assert!(!token.is_empty());
    client
        .send(
            client
                .reqwest()
                .get(client.url(&format!("{root}/v2/users/check_credentials")))
                .bearer_auth(&token),
        )
        .await
        .assert_status(200);

    // Upload as bob is refused, as alice (with the token) works.
    put(
        &server,
        "bob",
        &format!("{BASE}/hello/1.0/_/_/revisions/{RREV}/files/conanfile.py"),
        "x",
    )
    .await
    .assert_status(403);
    client
        .send(
            client
                .reqwest()
                .put(client.url(&format!(
                    "{BASE}/hello/1.0/_/_/revisions/{RREV}/files/conanfile.py"
                )))
                .bearer_auth(&token)
                .body("class Hello: pass\n"),
        )
        .await
        .assert_status(201);
    // Same content again is fine (retries), a bad revision or path is not.
    put(
        &server,
        "alice",
        &format!("{BASE}/hello/1.0/_/_/revisions/{RREV}/files/conanfile.py"),
        "class Hello: pass\n",
    )
    .await
    .assert_status(201);
    put(
        &server,
        "alice",
        &format!("{BASE}/hello/1.0/_/_/revisions/x!/files/conanfile.py"),
        "x",
    )
    .await
    .assert_status(400);
    put(
        &server,
        "alice",
        &format!("{BASE}/hello/1.0/_/_/revisions/{RREV}/files/a%2F..%2Fb"),
        "x",
    )
    .await
    .assert_status(400);
    delete(&server, "alice", &format!("{BASE}/hello/1.0/_/_"))
        .await
        .assert_status(200);

    upload_hello(&server, "hello/1.0/_/_", RREV, PREV).await;
    upload_hello(
        &server,
        "hello/1.0/team/stable",
        "fedcba9876543210fedcba9876543210",
        PREV,
    )
    .await;

    let latest: Value = client
        .get(&format!("{BASE}/hello/1.0/_/_/latest"))
        .await
        .expect_status(200)
        .json();
    assert_eq!(latest["revision"], RREV);
    assert!(latest["time"].as_str().unwrap().ends_with('Z'));
    client
        .get(&format!("{BASE}/hello/2.0/_/_/latest"))
        .await
        .assert_status(404);

    // A second revision is newer: it becomes the latest and both are listed.
    let second = "ffffffffffffffffffffffffffffffff";
    std::thread::sleep(std::time::Duration::from_millis(5));
    put(
        &server,
        "alice",
        &format!("{BASE}/hello/1.0/_/_/revisions/{second}/files/conanfile.py"),
        "class Hello2: pass\n",
    )
    .await
    .assert_status(201);
    let revisions: Value = client
        .get(&format!("{BASE}/hello/1.0/_/_/revisions"))
        .await
        .expect_status(200)
        .json();
    assert_eq!(revisions["reference"], "hello/1.0");
    assert_eq!(revisions["revisions"][0]["revision"], second);
    assert_eq!(revisions["revisions"][1]["revision"], RREV);
    let latest: Value = client.get(&format!("{BASE}/hello/1.0/_/_/latest")).await.json();
    assert_eq!(latest["revision"], second);

    let files: Value = client
        .get(&format!("{BASE}/hello/1.0/_/_/revisions/{RREV}/files"))
        .await
        .expect_status(200)
        .json();
    let names: Vec<&String> = files["files"].as_object().unwrap().keys().collect();
    assert_eq!(names, ["conan_export.tgz", "conanfile.py", "conanmanifest.txt"]);
    client
        .get(&format!(
            "{BASE}/hello/1.0/_/_/revisions/{RREV}/files/conan_export.tgz"
        ))
        .await
        .expect_status(200);
    let got = client
        .get(&format!(
            "{BASE}/hello/1.0/_/_/revisions/{RREV}/files/conanfile.py"
        ))
        .await
        .expect_status(200);
    assert_eq!(got.body(), b"class Hello: pass\n");
    // The recipe files do not leak into the package revision and the other way round.
    client
        .get(&format!(
            "{BASE}/hello/1.0/_/_/revisions/{RREV}/packages/{PID}/revisions/{PREV}/files/conanfile.py"
        ))
        .await
        .assert_status(404);

    // Package revisions, latest and files.
    let prevs: Value = client
        .get(&format!(
            "{BASE}/hello/1.0/_/_/revisions/{RREV}/packages/{PID}/revisions"
        ))
        .await
        .expect_status(200)
        .json();
    assert_eq!(prevs["revisions"][0]["revision"], PREV);
    let latest: Value = client
        .get(&format!(
            "{BASE}/hello/1.0/_/_/revisions/{RREV}/packages/{PID}/latest"
        ))
        .await
        .expect_status(200)
        .json();
    assert_eq!(latest["revision"], PREV);
    let pfiles: Value = client
        .get(&format!(
            "{BASE}/hello/1.0/_/_/revisions/{RREV}/packages/{PID}/revisions/{PREV}/files"
        ))
        .await
        .expect_status(200)
        .json();
    assert!(
        pfiles["files"]
            .as_object()
            .unwrap()
            .contains_key("conan_package.tgz")
    );
    let pkg = client
        .get(&format!(
            "{BASE}/hello/1.0/_/_/revisions/{RREV}/packages/{PID}/revisions/{PREV}/files/conan_package.tgz"
        ))
        .await
        .expect_status(200);
    assert_eq!(pkg.body(), b"package");

    // Search: recipes by glob, binaries with the settings of conaninfo.txt.
    let found: Value = client
        .get(&format!("{BASE}/search?q=hel*"))
        .await
        .expect_status(200)
        .json();
    assert_eq!(
        found["results"],
        serde_json::json!(["hello/1.0", "hello/1.0@team/stable"])
    );
    let none: Value = client.get(&format!("{BASE}/search?q=zlib*")).await.json();
    assert_eq!(none["results"], serde_json::json!([]));
    let case: Value = client
        .get(&format!("{BASE}/search?q=HEL*&ignorecase=False"))
        .await
        .json();
    assert_eq!(case["results"], serde_json::json!([]));
    let binaries: Value = client
        .get(&format!("{BASE}/hello/1.0/_/_/revisions/{RREV}/search"))
        .await
        .expect_status(200)
        .json();
    assert_eq!(binaries[PID]["settings"]["os"], "Linux");
    assert_eq!(binaries[PID]["requires"], serde_json::json!(["zlib/1.3"]));
    assert_eq!(binaries[PID]["recipe_hash"], "abc123");
    let listed: Value = client
        .get(&format!(
            "{BASE}/hello/1.0/_/_/revisions/{RREV}/search?list_only=True"
        ))
        .await
        .json();
    assert_eq!(listed[PID], serde_json::json!({}));

    // Deleting: one package revision, a recipe revision with its binaries, the rest.
    delete(&server, "bob", &format!("{BASE}/hello/1.0/_/_/revisions/{RREV}"))
        .await
        .assert_status(403);
    delete(
        &server,
        "alice",
        &format!("{BASE}/hello/1.0/_/_/revisions/{RREV}/packages/{PID}/revisions/{PREV}"),
    )
    .await
    .assert_status(200);
    client
        .get(&format!(
            "{BASE}/hello/1.0/_/_/revisions/{RREV}/packages/{PID}/revisions"
        ))
        .await
        .assert_status(404);
    delete(
        &server,
        "alice",
        &format!("{BASE}/hello/1.0/_/_/revisions/{RREV}"),
    )
    .await
    .assert_status(200);
    delete(
        &server,
        "alice",
        &format!("{BASE}/hello/1.0/_/_/revisions/{RREV}"),
    )
    .await
    .assert_status(404);
    let revisions: Value = client
        .get(&format!("{BASE}/hello/1.0/_/_/revisions"))
        .await
        .json();
    assert_eq!(revisions["revisions"].as_array().unwrap().len(), 1);
    delete(&server, "alice", &format!("{BASE}/hello/1.0/_/_"))
        .await
        .assert_status(200);
    client
        .get(&format!("{BASE}/hello/1.0/_/_/revisions"))
        .await
        .assert_status(404);
    // The other reference is untouched.
    client
        .get(&format!("{BASE}/hello/1.0/team/stable/latest"))
        .await
        .assert_status(200);
}
