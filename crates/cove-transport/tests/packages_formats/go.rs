//! Go modules: upload and the GOPROXY protocol.

use serde_json::Value;

use crate::formats::*;

fn module_zip(module: &str, version: &str, go_mod: &str) -> Vec<u8> {
    let prefix = format!("{module}@{version}");
    zip(&[
        (&format!("{prefix}/go.mod"), go_mod.as_bytes()),
        (&format!("{prefix}/lib.go"), b"package lib\n"),
    ])
}

#[tokio::test]
async fn go_modules_are_uploaded_and_served_as_a_proxy() {
    let server = server_with_alice_and_bob().await;
    let client = server.client();
    let base = "/api/packages/alice/go";
    let v1 = module_zip(
        "example.com/Acme/lib",
        "v1.0.0",
        "module example.com/Acme/lib\n\ngo 1.21\n",
    );

    put(&server, "bob", &format!("{base}/upload"), v1.clone())
        .await
        .assert_status(403);
    put(&server, "alice", &format!("{base}/upload"), v1.clone())
        .await
        .assert_status(201);
    put(&server, "alice", &format!("{base}/upload"), v1.clone())
        .await
        .assert_status(409);
    put(&server, "alice", &format!("{base}/upload"), "junk")
        .await
        .assert_status(400);
    // A go.mod that names another module is refused.
    let wrong = module_zip("example.com/Acme/lib", "v1.1.0", "module example.com/other\n");
    put(&server, "alice", &format!("{base}/upload"), wrong)
        .await
        .assert_status(400);
    let v2 = module_zip(
        "example.com/Acme/lib",
        "v1.2.0-rc.1",
        "module example.com/Acme/lib\n",
    );
    put(&server, "alice", &format!("{base}/upload"), v2)
        .await
        .assert_status(201);
    let v3 = module_zip("example.com/Acme/lib", "v1.10.0", "module example.com/Acme/lib\n");
    put(&server, "alice", &format!("{base}/upload"), v3)
        .await
        .assert_status(201);

    // The module path is case-encoded in URLs.
    let m = "example.com/!acme/lib";
    let list = client
        .get(&format!("{base}/{m}/@v/list"))
        .await
        .assert_status(200)
        .text();
    assert_eq!(list, "v1.0.0\nv1.2.0-rc.1\nv1.10.0\n");
    let info: Value = client
        .get(&format!("{base}/{m}/@v/v1.0.0.info"))
        .await
        .assert_status(200)
        .json();
    assert_eq!(info["Version"], "v1.0.0");
    assert!(info["Time"].as_str().unwrap().ends_with('Z'));
    let latest: Value = client
        .get(&format!("{base}/{m}/@latest"))
        .await
        .assert_status(200)
        .json();
    assert_eq!(latest["Version"], "v1.10.0");
    let go_mod = client
        .get(&format!("{base}/{m}/@v/v1.0.0.mod"))
        .await
        .assert_status(200)
        .text();
    assert!(go_mod.starts_with("module example.com/Acme/lib"));
    let zip_file = client
        .get(&format!("{base}/{m}/@v/v1.0.0.zip"))
        .await
        .expect_status(200);
    assert_eq!(zip_file.body(), v1.as_slice());
    // The unencoded upper case path is not a valid request.
    client
        .get(&format!("{base}/example.com/Acme/lib/@v/list"))
        .await
        .assert_status(404);
    client
        .get(&format!("{base}/{m}/@v/v9.9.9.info"))
        .await
        .assert_status(404);
    client
        .get(&format!("{base}/example.com/!acme/none/@v/list"))
        .await
        .assert_status(404);
}
