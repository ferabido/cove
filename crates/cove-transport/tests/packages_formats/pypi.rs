//! PyPI: twine uploads, the simple index, downloads.

use crate::formats::*;

fn upload_parts<'a>(
    name: &'a str,
    version: &'a str,
    filename: &'a str,
    content: &'a [u8],
    digest: &'a str,
) -> Vec<(&'a str, Option<&'a str>, Vec<u8>)> {
    vec![
        (":action", None, b"file_upload".to_vec()),
        ("protocol_version", None, b"1".to_vec()),
        ("name", None, name.as_bytes().to_vec()),
        ("version", None, version.as_bytes().to_vec()),
        ("filetype", None, b"sdist".to_vec()),
        ("summary", None, b"A demo".to_vec()),
        ("requires_python", None, b">=3.8".to_vec()),
        ("sha256_digest", None, digest.as_bytes().to_vec()),
        ("content", Some(filename), content.to_vec()),
    ]
}

fn body(parts: &[(&str, Option<&str>, Vec<u8>)]) -> (String, Vec<u8>) {
    let refs: Vec<(&str, Option<&str>, &[u8])> =
        parts.iter().map(|(n, f, d)| (*n, *f, d.as_slice())).collect();
    multipart(&refs)
}

#[tokio::test]
async fn pypi_files_are_uploaded_listed_and_downloaded() {
    let server = server_with_alice_and_bob().await;
    let client = server.client();
    let base = "/api/packages/alice/pypi";
    let sdist = tar_gz(&[("My_Pkg-1.0/PKG-INFO", b"Metadata-Version: 2.1")]);
    let wheel = zip(&[("my_pkg/__init__.py", b"x = 1")]);
    let digest = sha256_hex(&sdist);

    let (ct, data) = body(&upload_parts(
        "My_Pkg",
        "1.0",
        "My_Pkg-1.0.tar.gz",
        &sdist,
        &digest,
    ));
    post_ct(&server, "bob", base, &ct, data.clone())
        .await
        .assert_status(403);
    let anonymous = client
        .send(
            client
                .reqwest()
                .post(client.url(base))
                .header("content-type", &ct)
                .body(data.clone()),
        )
        .await;
    anonymous.assert_status(401);
    post_ct(&server, "alice", base, &ct, data.clone())
        .await
        .assert_status(200);
    // The same file again is a conflict; a wrong digest is refused.
    post_ct(&server, "alice", base, &ct, data)
        .await
        .assert_status(409);
    let (ct, bad) = body(&upload_parts("My_Pkg", "1.1", "My_Pkg-1.1.tar.gz", &sdist, "00"));
    post_ct(&server, "alice", base, &ct, bad).await.assert_status(400);
    // A wheel joins the same version.
    let (ct, data) = body(&upload_parts(
        "my.pkg",
        "1.0",
        "My_Pkg-1.0-py3-none-any.whl",
        &wheel,
        &sha256_hex(&wheel),
    ));
    post_ct(&server, "alice", base, &ct, data)
        .await
        .assert_status(200);
    // A second version.
    let (ct, data) = body(&upload_parts(
        "my-pkg",
        "2.0",
        "My_Pkg-2.0.tar.gz",
        &sdist,
        &digest,
    ));
    post_ct(&server, "alice", base, &ct, data)
        .await
        .assert_status(200);

    // The simple index: root, project with any spelling, links with digests and requires-python.
    let root = client.get(&format!("{base}/simple/")).await.expect_status(200);
    assert!(root.header("content-type").unwrap().starts_with("text/html"));
    assert!(root.text().contains(">my-pkg</a>"));
    for spelling in ["my-pkg", "My_Pkg", "my.pkg", "MY-PKG"] {
        let page = client
            .get(&format!("{base}/simple/{spelling}/"))
            .await
            .assert_status(200)
            .text();
        assert!(page.contains("My_Pkg-1.0.tar.gz</a>"), "{page}");
        assert!(page.contains("My_Pkg-1.0-py3-none-any.whl</a>"));
        assert!(page.contains("My_Pkg-2.0.tar.gz</a>"));
        assert!(page.contains(&format!("#sha256={digest}")));
        assert!(page.contains("data-requires-python=\"&gt;=3.8\""));
    }
    client
        .get(&format!("{base}/simple/nothing/"))
        .await
        .assert_status(404);
    client
        .get(&format!("{base}/simple/my-pkg"))
        .await
        .assert_status(200);

    // The link of the page downloads the file.
    let page = client.get(&format!("{base}/simple/my-pkg/")).await.text();
    let href = page.split("href=\"").nth(1).unwrap().split('#').next().unwrap();
    let path = href
        .split_once("/api/")
        .map(|(_, p)| format!("/api/{p}"))
        .unwrap();
    let got = client.get(&path).await.expect_status(200);
    assert!(got.body().len() > 10);
    let got = client
        .get(&format!("{base}/files/my-pkg/1.0/My_Pkg-1.0.tar.gz"))
        .await;
    assert_eq!(got.body(), sdist.as_slice());
}
