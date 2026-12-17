//! RubyGems: push, the full indexes, quick gemspecs, downloads, yank.

use std::io::{Read, Write};

use crate::formats::*;

fn gz(data: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

fn gunzip(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(data).read_to_end(&mut out).unwrap();
    out
}

fn gem(name: &str, version: &str, platform: &str) -> Vec<u8> {
    let yaml = format!(
        "--- !ruby/object:Gem::Specification\nname: {name}\nversion: !ruby/object:Gem::Version\n  version: {version}\nplatform: {platform}\nauthors:\n- Alice\ndate: 2026-12-17 00:00:00.000000000 Z\ndependencies:\n- !ruby/object:Gem::Dependency\n  name: rake\n  requirement: !ruby/object:Gem::Requirement\n    requirements:\n    - - \">=\"\n      - !ruby/object:Gem::Version\n        version: '1'\n  type: :runtime\n  prerelease: false\n  version_requirements: !ruby/object:Gem::Requirement\n    requirements:\n    - - \">=\"\n      - !ruby/object:Gem::Version\n        version: '1'\ndescription: A gem\nemail: alice@example.com\nhomepage: https://example.com\nlicenses:\n- MIT\nmetadata: {{}}\nrequired_ruby_version: !ruby/object:Gem::Requirement\n  requirements:\n  - - \">=\"\n    - !ruby/object:Gem::Version\n      version: '2.5'\nrequired_rubygems_version: !ruby/object:Gem::Requirement\n  requirements:\n  - - \">=\"\n    - !ruby/object:Gem::Version\n      version: '0'\nrubygems_version: 3.6.9\nspecification_version: 4\nsummary: Sum\n"
    );
    let mut tar = tar::Builder::new(Vec::new());
    for (n, data) in [("metadata.gz", gz(yaml.as_bytes())), ("data.tar.gz", gz(b"x"))] {
        let mut h = tar::Header::new_gnu();
        h.set_size(data.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        tar.append_data(&mut h, n, &data[..]).unwrap();
    }
    tar.into_inner().unwrap()
}

#[tokio::test]
async fn gems_are_pushed_indexed_and_downloaded() {
    let server = server_with_alice_and_bob().await;
    let client = server.client();
    let base = "/api/packages/alice/rubygems";
    let hello = gem("hello", "1.0.0", "ruby");

    post_ct(
        &server,
        "bob",
        &format!("{base}/api/v1/gems"),
        "application/octet-stream",
        hello.clone(),
    )
    .await
    .assert_status(403);
    post_ct(
        &server,
        "alice",
        &format!("{base}/api/v1/gems"),
        "application/octet-stream",
        hello.clone(),
    )
    .await
    .assert_status(200);
    post_ct(
        &server,
        "alice",
        &format!("{base}/api/v1/gems"),
        "application/octet-stream",
        hello.clone(),
    )
    .await
    .assert_status(409);
    post_ct(
        &server,
        "alice",
        &format!("{base}/api/v1/gems"),
        "application/octet-stream",
        b"junk".to_vec(),
    )
    .await
    .assert_status(400);
    for (v, p) in [
        ("1.1.0", "ruby"),
        ("1.2.0.pre1", "ruby"),
        ("1.1.0", "x86_64-linux"),
    ] {
        post_ct(
            &server,
            "alice",
            &format!("{base}/api/v1/gems"),
            "application/octet-stream",
            gem("hello", v, p),
        )
        .await
        .assert_status(200);
    }

    // The indexes are gzip-compressed Ruby Marshal data (4.8).
    let specs = gunzip(
        client
            .get(&format!("{base}/specs.4.8.gz"))
            .await
            .expect_status(200)
            .body(),
    );
    assert!(specs.starts_with(b"\x04\x08[\x08"), "three releases: {specs:?}");
    let text = String::from_utf8_lossy(&specs).into_owned();
    assert!(text.contains("hello") && text.contains("Gem::Version") && text.contains("x86_64-linux"));
    assert!(text.contains("1.1.0") && !text.contains("pre1"));
    let latest = gunzip(client.get(&format!("{base}/latest_specs.4.8.gz")).await.body());
    assert!(
        latest.starts_with(b"\x04\x08[\x07"),
        "latest ruby and latest platform gem: {latest:?}"
    );
    let pre = String::from_utf8_lossy(&gunzip(
        client
            .get(&format!("{base}/prerelease_specs.4.8.gz"))
            .await
            .body(),
    ))
    .into_owned();
    assert!(pre.contains("1.2.0.pre1"));

    // The quick gemspec is a zlib-compressed Gem::Specification.
    let rz = client
        .get(&format!("{base}/quick/Marshal.4.8/hello-1.0.0.gemspec.rz"))
        .await
        .expect_status(200);
    let mut spec = Vec::new();
    flate2::read::ZlibDecoder::new(rz.body())
        .read_to_end(&mut spec)
        .unwrap();
    assert!(spec.starts_with(b"\x04\x08u:\x17Gem::Specification"), "{spec:?}");
    let spec_text = String::from_utf8_lossy(&spec).into_owned();
    assert!(spec_text.contains("Gem::Dependency") && spec_text.contains("alice@example.com"));
    client
        .get(&format!(
            "{base}/quick/Marshal.4.8/hello-1.1.0-x86_64-linux.gemspec.rz"
        ))
        .await
        .assert_status(200);
    client
        .get(&format!("{base}/quick/Marshal.4.8/hello-9.gemspec.rz"))
        .await
        .assert_status(404);

    let got = client
        .get(&format!("{base}/gems/hello-1.0.0.gem"))
        .await
        .expect_status(200);
    assert_eq!(got.body(), hello.as_slice());
    client
        .get(&format!("{base}/gems/hello-1.1.0-x86_64-linux.gem"))
        .await
        .assert_status(200);

    // `gem yank` sends a form body.
    let (ct, body) = (
        "application/x-www-form-urlencoded",
        "gem_name=hello&version=1.0.0".to_owned(),
    );
    let client_http = server.client();
    client_http
        .send(
            as_user(
                client_http
                    .reqwest()
                    .delete(client_http.url(&format!("{base}/api/v1/gems/yank"))),
                "bob",
            )
            .header("content-type", ct)
            .body(body.clone()),
        )
        .await
        .assert_status(403);
    client_http
        .send(
            as_user(
                client_http
                    .reqwest()
                    .delete(client_http.url(&format!("{base}/api/v1/gems/yank"))),
                "alice",
            )
            .header("content-type", ct)
            .body(body),
        )
        .await
        .assert_status(200);
    client
        .get(&format!("{base}/gems/hello-1.0.0.gem"))
        .await
        .assert_status(404);
}
