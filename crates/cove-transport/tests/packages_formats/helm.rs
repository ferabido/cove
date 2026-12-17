//! Helm: chart push, index.yaml, download, delete.

use crate::formats::*;

fn chart(name: &str, version: &str) -> Vec<u8> {
    let chart_yaml = format!(
        "apiVersion: v2\nname: {name}\nversion: {version}\ndescription: A chart\nappVersion: \"2.0\"\nkeywords:\n  - web\n"
    );
    tar_gz(&[
        (&format!("{name}/Chart.yaml"), chart_yaml.as_bytes()),
        (&format!("{name}/values.yaml"), b"replicas: 1\n"),
        (&format!("{name}/templates/NOTES.txt"), b"hi"),
    ])
}

#[tokio::test]
async fn helm_charts_are_pushed_indexed_and_pulled() {
    let server = server_with_alice_and_bob().await;
    let client = server.client();
    let base = "/api/packages/alice/helm";
    let empty = client
        .get(&format!("{base}/index.yaml"))
        .await
        .assert_status(200)
        .text();
    assert!(empty.contains("entries: {}"));

    let v1 = chart("web-app", "1.0.0");
    let (ct, body) = multipart(&[("chart", Some("web-app-1.0.0.tgz"), v1.as_slice())]);
    post_ct(&server, "bob", &format!("{base}/api/charts"), &ct, body.clone())
        .await
        .assert_status(403);
    post_ct(&server, "alice", &format!("{base}/api/charts"), &ct, body.clone())
        .await
        .assert_status(201);
    post_ct(&server, "alice", &format!("{base}/api/charts"), &ct, body)
        .await
        .assert_status(409);
    let v2 = chart("web-app", "1.1.0");
    let (ct, body) = multipart(&[("chart", Some("x.tgz"), v2.as_slice())]);
    post_ct(&server, "alice", &format!("{base}/api/charts"), &ct, body)
        .await
        .assert_status(201);
    let (ct, junk) = multipart(&[("chart", Some("x.tgz"), b"junk".as_slice())]);
    post_ct(&server, "alice", &format!("{base}/api/charts"), &ct, junk)
        .await
        .assert_status(400);

    let index = client
        .get(&format!("{base}/index.yaml"))
        .await
        .assert_status(200)
        .text();
    assert!(index.starts_with("apiVersion: v1\nentries:\n"), "{index}");
    assert!(index.contains("\"web-app\":"));
    // Newest first, with digest and URL.
    let first = index.find("1.1.0").unwrap();
    let second = index.find("1.0.0").unwrap();
    assert!(first < second);
    assert!(index.contains(&sha256_hex(&v1)));
    assert!(index.contains("/api/packages/alice/helm/web-app-1.0.0.tgz"));
    assert!(index.contains("\"appVersion\":\"2.0\""));
    // The index is YAML the helm client reads: every entry line is a JSON mapping.
    let entry = index.lines().find(|l| l.starts_with("  - ")).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&entry[4..]).unwrap();
    assert_eq!(parsed["name"], "web-app");

    let got = client
        .get(&format!("{base}/web-app-1.0.0.tgz"))
        .await
        .expect_status(200);
    assert_eq!(got.body(), v1.as_slice());
    client
        .get(&format!("{base}/web-app-9.0.0.tgz"))
        .await
        .assert_status(404);

    delete(&server, "alice", &format!("{base}/api/charts/web-app/1.0.0"))
        .await
        .assert_status(200);
    client
        .get(&format!("{base}/web-app-1.0.0.tgz"))
        .await
        .assert_status(404);
}
