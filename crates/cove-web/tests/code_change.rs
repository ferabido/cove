//! E07.29 through a real server: new files, uploads, delete and rename, the branch
//! blob conflicts.

mod history_support;

use cove_core::Actor;
use cove_core::code::{self, ReadFile};
use cove_core::protection::{CreateProtectionRule, RuleKind, create_protection_rule};
use cove_core::repos::RepoRef;
use cove_test::TestClient;
use history_support::{sign_in, world};

const NOTES: &str = "docs/notes.txt";
const EDIT: &str = "/alice/hist/_edit/branch/main/docs/notes.txt";

async fn read(w: &history_support::World, rev: &str, path: &str) -> Option<String> {
    code::read_file(
        w.server.services(),
        &Actor::System,
        ReadFile {
            repo: RepoRef::name("alice", "hist"),
            rev: Some(rev.to_owned()),
            path: path.to_owned(),
            lines: None,
            max_bytes: None,
        },
    )
    .await
    .ok()
    .and_then(|c| c.text)
}

async fn alice(w: &history_support::World) -> TestClient {
    let client = w.server.client();
    sign_in(&client, "alice").await;
    client
}

async fn blob_of(client: &TestClient, url: &str) -> String {
    let page = client.get_page(url).await;
    page.attr("input[name=blob]", "value").expect("a blob field")
}

fn commit_fields<'a>(message: &'a str) -> Vec<(&'a str, &'a str)> {
    vec![
        ("message", message),
        ("description", ""),
        ("target", "direct"),
        ("new_branch", ""),
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn new_files_are_created_with_their_folders() {
    let Some(w) = world().await else { return };
    let client = alice(&w).await;
    let url = "/alice/hist/_new/branch/main/docs";
    let page = client.get_page(url).await;
    assert_eq!(page.attr("#path", "value").as_deref(), Some("docs/"));
    let token = client.csrf_token(url).await;
    let mut fields = commit_fields("");
    fields.push(("path", "docs/deep/er/new.md"));
    fields.push(("content", "# New\r\n"));
    let response = client.post_form_csrf(url, &token, &fields).await;
    response.assert_status(303);
    assert_eq!(
        response.location(),
        Some("/alice/hist/src/branch/main/docs/deep/er/new.md")
    );
    assert_eq!(
        read(&w, "main", "docs/deep/er/new.md").await.as_deref(),
        Some("# New\n")
    );
    // An existing path is a conflict, an invalid one is refused; nothing is written.
    let mut exists = commit_fields("again");
    exists.push(("path", NOTES));
    exists.push(("content", "x"));
    let response = client.post_form_csrf(url, &token, &exists).await;
    response.assert_status(422);
    assert!(response.page().text("#form-error").contains("exists already"));
    let mut bad = commit_fields("bad");
    bad.push(("path", "a/../b.txt"));
    bad.push(("content", "x"));
    client.post_form_csrf(url, &token, &bad).await.assert_status(422);
    assert_eq!(
        read(&w, "main", NOTES).await.as_deref(),
        Some("one\nTWO\nthree\nfour\n")
    );
    w.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn files_are_renamed_and_deleted_after_a_confirmation() {
    let Some(w) = world().await else { return };
    let client = alice(&w).await;
    // Rename.
    let url = "/alice/hist/_rename/branch/main/docs/notes.txt";
    let blob = blob_of(&client, url).await;
    let token = client.csrf_token(url).await;
    let mut fields = commit_fields("");
    fields.push(("new_path", "archive/old notes.txt"));
    fields.push(("blob", &blob));
    let response = client.post_form_csrf(url, &token, &fields).await;
    response.assert_status(303);
    assert_eq!(
        response.location(),
        Some("/alice/hist/src/branch/main/archive/old%20notes.txt")
    );
    assert_eq!(read(&w, "main", NOTES).await, None);
    assert_eq!(
        read(&w, "main", "archive/old notes.txt").await.as_deref(),
        Some("one\nTWO\nthree\nfour\n")
    );
    // Delete: the page asks first, the stale blob is a conflict, the right one deletes.
    let url = "/alice/hist/_delete/branch/main/README.md";
    let page = client.get_page(url).await;
    assert!(page.text(".page-header h1").contains("README.md"));
    let blob = blob_of(&client, url).await;
    let token = client.csrf_token(url).await;
    let stale = "0123456789012345678901234567890123456789";
    let mut fields = commit_fields("");
    fields.push(("blob", stale));
    client
        .post_form_csrf(url, &token, &fields)
        .await
        .assert_status(422);
    assert!(read(&w, "main", "README.md").await.is_some());
    let mut fields = commit_fields("");
    fields.push(("blob", &blob));
    let response = client.post_form_csrf(url, &token, &fields).await;
    response.assert_status(303);
    assert_eq!(response.location(), Some("/alice/hist/src/branch/main"));
    assert_eq!(read(&w, "main", "README.md").await, None);
    w.server.shutdown().await;
}

fn part(boundary: &str, name: &str, value: &str) -> Vec<u8> {
    format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").into_bytes()
}

fn file_part(boundary: &str, name: &str, bytes: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"files\"; filename=\"{name}\"\r\n\
         Content-Type: application/octet-stream\r\n\r\n"
    )
    .into_bytes();
    out.extend_from_slice(bytes);
    out.extend_from_slice(b"\r\n");
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn several_files_are_uploaded_in_one_commit() {
    let Some(w) = world().await else { return };
    let client = alice(&w).await;
    let url = "/alice/hist/_upload/branch/main/docs";
    let page = client.get_page(url).await;
    page.assert_exists("#upload-form").assert_exists("#files");
    let action = page.attr("#upload-form", "action").unwrap();
    assert!(action.starts_with(url) && action.contains("_csrf="), "{action}");
    let boundary = "----covetestboundary";
    let binary = [0u8, 159, 146, 150, 255, 10];
    let mut body = Vec::new();
    body.extend(part(boundary, "message", ""));
    body.extend(part(boundary, "target", "direct"));
    body.extend(file_part(boundary, "a.txt", b"alpha\n"));
    body.extend(file_part(boundary, "../evil/b.bin", &binary));
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    let request = client
        .reqwest()
        .post(client.url(&action))
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body);
    let response = client.send(request).await;
    response.assert_status(303);
    assert_eq!(read(&w, "main", "docs/a.txt").await.as_deref(), Some("alpha\n"));
    // The directory part of a file name is dropped: the file lands in the target directory.
    let raw = client.get("/alice/hist/raw/branch/main/docs/b.bin").await;
    raw.assert_status(200);
    assert_eq!(raw.body(), binary);
    assert_eq!(read(&w, "main", "evil/b.bin").await, None);
    w.server.shutdown().await;
}

