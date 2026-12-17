//! Conda: uploads, repodata.json and downloads of channels. A real client run is
//! `CLIENTS=conda scripts/packages-clients.sh` (micromamba).

use serde_json::{Value, json};

use crate::formats::*;

/// A `.tar.bz2` package made with Python's tarfile (`info/index.json`: hellobz 1.0 build 0, linux-64).
const BZ2: &[u8] = include_bytes!("fixtures/hellobz-1.0-0.tar.bz2");

fn conda_package(name: &str, version: &str, build: &str, subdir: &str) -> Vec<u8> {
    let index = json!({"name": name, "version": version, "build": build, "build_number": 3,
        "depends": ["python >=3.8"], "subdir": subdir, "license": "MIT"})
    .to_string();
    let about = json!({"summary": "A test package", "home": "https://example.com"}).to_string();
    let info = plain_tar(&[
        ("info/index.json", index.as_bytes()),
        ("info/about.json", about.as_bytes()),
    ]);
    let pkg = plain_tar(&[("share/x.txt", b"x")]);
    zip(&[
        ("metadata.json", b"{\"conda_pkg_format_version\": 2}"),
        (
            &format!("pkg-{name}-{version}-{build}.tar.zst"),
            &zstd::encode_all(&pkg[..], 3).unwrap(),
        ),
        (
            &format!("info-{name}-{version}-{build}.tar.zst"),
            &zstd::encode_all(&info[..], 3).unwrap(),
        ),
    ])
}

#[tokio::test]
async fn conda_channels_serve_repodata_and_archives() {
    let server = server_with_alice_and_bob().await;
    let client = server.client();
    let base = "/api/packages/alice/conda";
    let package = conda_package("tool", "2.1", "h1_0", "noarch");

    put(
        &server,
        "bob",
        &format!("{base}/tool-2.1-h1_0.conda"),
        package.clone(),
    )
    .await
    .assert_status(403);
    put(
        &server,
        "alice",
        &format!("{base}/stable/tool-2.1-h1_0.conda"),
        package.clone(),
    )
    .await
    .assert_status(201);
    put(
        &server,
        "alice",
        &format!("{base}/stable/tool-2.1-h1_0.conda"),
        package.clone(),
    )
    .await
    .assert_status(409);
    put(
        &server,
        "alice",
        &format!("{base}/hellobz-1.0-0.tar.bz2"),
        BZ2.to_vec(),
    )
    .await
    .assert_status(201);
    // The file name has to match the package: name, version and build.
    put(
        &server,
        "alice",
        &format!("{base}/hellobz-1.0-1.tar.bz2"),
        BZ2.to_vec(),
    )
    .await
    .assert_status(400);
    put(
        &server,
        "alice",
        &format!("{base}/other-1.0-0.tar.bz2"),
        BZ2.to_vec(),
    )
    .await
    .assert_status(400);
    put(&server, "alice", &format!("{base}/junk-1.0-0.conda"), "junk")
        .await
        .assert_status(400);
    put(&server, "alice", &format!("{base}/readme.txt"), "x")
        .await
        .assert_status(400);

    // The channel `stable` holds the .conda package in noarch; the default channel the .tar.bz2 in linux-64.
    let stable: Value = client
        .get(&format!("{base}/stable/noarch/repodata.json"))
        .await
        .expect_status(200)
        .json();
    assert_eq!(stable["info"]["subdir"], "noarch");
    assert_eq!(stable["repodata_version"], 1);
    assert_eq!(stable["packages"], json!({}));
    let entry = &stable["packages.conda"]["tool-2.1-h1_0.conda"];
    assert_eq!(entry["name"], "tool");
    assert_eq!(entry["version"], "2.1");
    assert_eq!(entry["build"], "h1_0");
    assert_eq!(entry["build_number"], 3);
    assert_eq!(entry["depends"], json!(["python >=3.8"]));
    assert_eq!(entry["sha256"], sha256_hex(&package));
    assert_eq!(entry["size"], package.len());
    assert_eq!(entry["md5"].as_str().unwrap().len(), 32);

    let default: Value = client
        .get(&format!("{base}/linux-64/repodata.json"))
        .await
        .expect_status(200)
        .json();
    let entry = &default["packages"]["hellobz-1.0-0.tar.bz2"];
    assert_eq!(entry["license"], "MIT");
    assert_eq!(entry["depends"], json!(["python >=3.8"]));
    assert_eq!(default["packages.conda"], json!({}));
    // Other subdirectories and channels answer an empty index, not 404 (conda asks for noarch always).
    let empty: Value = client
        .get(&format!("{base}/noarch/repodata.json"))
        .await
        .expect_status(200)
        .json();
    assert_eq!(empty["packages"], json!({}));
    client
        .get(&format!("{base}/stable/linux-64/current_repodata.json"))
        .await
        .assert_status(200);

    let got = client
        .get(&format!("{base}/stable/noarch/tool-2.1-h1_0.conda"))
        .await
        .expect_status(200);
    assert_eq!(got.body(), package.as_slice());
    client
        .get(&format!("{base}/noarch/tool-2.1-h1_0.conda"))
        .await
        .assert_status(404);
    let got = client
        .get(&format!("{base}/linux-64/hellobz-1.0-0.tar.bz2"))
        .await
        .expect_status(200);
    assert_eq!(got.body(), BZ2);

    delete(
        &server,
        "bob",
        &format!("{base}/stable/noarch/tool-2.1-h1_0.conda"),
    )
    .await
    .assert_status(403);
    delete(
        &server,
        "alice",
        &format!("{base}/stable/noarch/tool-2.1-h1_0.conda"),
    )
    .await
    .assert_status(204);
    client
        .get(&format!("{base}/stable/noarch/tool-2.1-h1_0.conda"))
        .await
        .assert_status(404);
    let stable: Value = client
        .get(&format!("{base}/stable/noarch/repodata.json"))
        .await
        .json();
    assert_eq!(stable["packages.conda"], json!({}));
}
