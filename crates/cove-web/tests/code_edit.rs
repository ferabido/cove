//! E07.28 and E07.29 through a real server: the editor, new files, uploads, delete and rename, the branch
//! choice, conflicts, protected branches and the permissions.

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
async fn a_file_is_edited_and_committed_with_its_own_line_endings() {
    let Some(w) = world().await else { return };
    let client = alice(&w).await;
    let page = client.get_page(EDIT).await;
    assert!(page.text("#content").contains("TWO"));
    page.assert_exists("#commit-form").assert_exists("#editor-tabs");
    assert_eq!(
        page.attr("#message", "value").as_deref(),
        Some("Update notes.txt")
    );
    let blob = blob_of(&client, EDIT).await;
    let token = client.csrf_token(EDIT).await;
    // A browser sends the text area with CRLF line breaks.
    let mut fields = commit_fields("Edit in the browser");
    fields.push(("content", "one\r\nTWO\r\nthree\r\nfour\r\nfive\r\n"));
    fields.push(("blob", &blob));
    let response = client.post_form_csrf(EDIT, &token, &fields).await;
    response.assert_status(303);
    assert_eq!(
        response.location(),
        Some("/alice/hist/src/branch/main/docs/notes.txt")
    );
    assert_eq!(
        read(&w, "main", NOTES).await.as_deref(),
        Some("one\nTWO\nthree\nfour\nfive\n")
    );
    // Posting the same blob again is a conflict: the file changed meanwhile. The typed text stays.
    let again = client.post_form_csrf(EDIT, &token, &fields).await;
    again.assert_status(422);
    let page = again.page();
    assert!(
        page.text("#form-error").contains("changed by someone else"),
        "{}",
        page.text("#form-error")
    );
    assert!(page.text("#content").contains("five"));
    // The history shows the author and the message.
    let log = client.get_page("/alice/hist/commits/branch/main").await;
    assert!(log.text("body").contains("Edit in the browser"));
    w.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_can_go_on_a_new_branch_and_leads_to_the_compare_page() {
    let Some(w) = world().await else { return };
    let client = alice(&w).await;
    let blob = blob_of(&client, EDIT).await;
    let token = client.csrf_token(EDIT).await;
    let fields = [
        ("message", "Proposal"),
        ("description", "Why"),
        ("target", "new"),
        ("new_branch", "alice-patch-1"),
        ("content", "one\nTWO\nthree\nfour\nproposal\n"),
        ("blob", blob.as_str()),
    ];
    let response = client.post_form_csrf(EDIT, &token, &fields).await;
    response.assert_status(303);
    assert_eq!(
        response.location(),
        Some("/alice/hist/compare/main...alice-patch-1")
    );
    assert_eq!(
        read(&w, "main", NOTES).await.as_deref(),
        Some("one\nTWO\nthree\nfour\n")
    );
    assert!(
        read(&w, "alice-patch-1", NOTES)
            .await
            .unwrap()
            .ends_with("proposal\n")
    );
    client.get_page("/alice/hist/compare/main...alice-patch-1").await;
    w.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_protected_branch_refuses_a_direct_commit_but_takes_a_branch() {
    let Some(w) = world().await else { return };
    let mut rule = CreateProtectionRule::new(RepoRef::name("alice", "hist"), RuleKind::Branch, "main");
    rule.require_pull_request = true;
    rule.enforce_admins = true;
    create_protection_rule(w.server.services(), &Actor::System, rule)
        .await
        .unwrap();
    let client = alice(&w).await;
    let blob = blob_of(&client, EDIT).await;
    let token = client.csrf_token(EDIT).await;
    let mut fields = commit_fields("Direct");
    fields.push(("content", "changed\n"));
    fields.push(("blob", &blob));
    let refused = client.post_form_csrf(EDIT, &token, &fields).await;
    refused.assert_status(422);
    assert!(!refused.page().text("#form-error").is_empty());
    assert_eq!(
        read(&w, "main", NOTES).await.as_deref(),
        Some("one\nTWO\nthree\nfour\n")
    );
    let fields = [
        ("message", "Via branch"),
        ("target", "new"),
        ("new_branch", "fix"),
        ("content", "changed\n"),
        ("blob", blob.as_str()),
    ];
    client
        .post_form_csrf(EDIT, &token, &fields)
        .await
        .assert_status(303);
    assert_eq!(read(&w, "fix", NOTES).await.as_deref(), Some("changed\n"));
    w.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_writers_see_the_buttons_and_reach_the_pages() {
    let Some(w) = world().await else { return };
    let owner = alice(&w).await;
    let file = owner.get_page("/alice/hist/src/branch/main/docs/notes.txt").await;
    file.assert_exists("#edit-button")
        .assert_exists("#rename-button")
        .assert_exists("#delete-button");
    let tree = owner.get_page("/alice/hist/src/branch/main/docs").await;
    assert_eq!(
        tree.attr("#new-file", "href").as_deref(),
        Some("/alice/hist/_new/branch/main/docs")
    );
    tree.assert_exists("#upload-files");
    // A tag or a commit cannot be changed.
    owner
        .get("/alice/hist/_edit/tag/v1/docs/notes.txt")
        .await
        .assert_status(404);
    let reader = w.server.client();
    sign_in(&reader, "bob").await;
    let file = reader
        .get_page("/alice/hist/src/branch/main/docs/notes.txt")
        .await;
    file.assert_missing("#edit-button")
        .assert_missing("#delete-button");
    reader
        .get_page("/alice/hist/src/branch/main/docs")
        .await
        .assert_missing("#new-file");
    for url in [
        EDIT,
        "/alice/hist/_new/branch/main",
        "/alice/hist/_upload/branch/main",
        "/alice/hist/_delete/branch/main/docs/notes.txt",
        "/alice/hist/_rename/branch/main/docs/notes.txt",
    ] {
        reader.get(url).await.assert_status(403);
    }
    let token = reader.csrf_token("/alice/hist").await;
    let mut fields = commit_fields("evil");
    fields.push(("content", "evil"));
    fields.push(("blob", "0123456789012345678901234567890123456789"));
    reader
        .post_form_csrf(EDIT, &token, &fields)
        .await
        .assert_status(403);
    let anonymous = w.server.client();
    assert_ne!(anonymous.get(EDIT).await.status(), 200);
    assert_eq!(
        read(&w, "main", NOTES).await.as_deref(),
        Some("one\nTWO\nthree\nfour\n")
    );
    w.server.shutdown().await;
}

