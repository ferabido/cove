//! Migration and mirrors (E09.15): `/repos/migrate`, `mirror-sync` and the push mirrors, against a second
//! test server that holds a public repository.

use cove_core::Actor;
use cove_core::code_write::{self, CommitFiles, ExpectedFile, FileData, FileOp};
use cove_core::repos::{self, CreateRepository, RepoRef, Visibility};
use cove_core::users::{self, CreateUser};
use cove_test::TestServer;
use cove_test::contract::Case;
use serde_json::json;

use crate::support::{Auth, World, body};

pub async fn run(w: &mut World) {
    let bob = w.bob.clone();
    let alice = w.alice.clone();
    let b = Auth::Token(&bob);
    let a = Auth::Token(&alice);

    // The source: a public repository on another server.
    let source = TestServer::start().await;
    users::create_user(
        source.services(),
        &Actor::System,
        CreateUser {
            name: "carol".into(),
            email: "carol@example.org".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let made = repos::create_repository(
        source.services(),
        &Actor::System,
        CreateRepository {
            owner: Some("carol".into()),
            name: "origin".into(),
            visibility: Visibility::Public,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    code_write::commit_files(
        source.services(),
        &Actor::System,
        CommitFiles {
            repo: RepoRef::Id(made.id),
            branch: "main".into(),
            create_branch: true,
            start: None,
            expected_tip: None,
            files: vec![FileOp::Write {
                path: "a.txt".into(),
                content: FileData::Text("a".into()),
                mode: None,
                expect: ExpectedFile::Any,
            }],
            message: "one".into(),
            signoff: false,
            allow_empty: false,
        },
    )
    .await
    .unwrap();
    let url = source.url("/carol/origin.git");

    // Migrate: other platforms run in the migration tests (cove-test/tests/migrate.rs); an unknown one is refused.
    w.expect(
        422,
        "POST",
        "/repos/migrate",
        &[],
        "",
        Some(json!({"clone_addr": url, "repo_name": "m", "service": "onedev"})),
        b,
    )
    .await;
    w.expect(
        422,
        "POST",
        "/repos/migrate",
        &[],
        "",
        Some(json!({"clone_addr": url, "repo_name": "m", "issues": true})),
        b,
    )
    .await;
    w.expect(
        422,
        "POST",
        "/repos/migrate",
        &[],
        "",
        Some(json!({"clone_addr": "file:///etc", "repo_name": "m"})),
        b,
    )
    .await;
    let r = w
        .expect(
            201,
            "POST",
            "/repos/migrate",
            &[],
            "",
            Some(
                json!({"clone_addr": url, "repo_name": "migrated", "service": "git", "mirror": true,
                "mirror_interval": "2h0m0s", "private": false}),
            ),
            b,
        )
        .await;
    assert_eq!(body(&r)["full_name"], "bob/migrated");
    assert_eq!(body(&r)["mirror"], true);
    assert_eq!(body(&r)["empty"], false);
    w.expect(
        409,
        "POST",
        "/repos/migrate",
        &[],
        "",
        Some(json!({"clone_addr": url, "repo_name": "migrated"})),
        b,
    )
    .await;
    w.expect(
        401,
        "POST",
        "/repos/migrate",
        &[],
        "",
        Some(json!({"clone_addr": url, "repo_name": "x"})),
        Auth::None,
    )
    .await;
    let migrated = [("owner", "bob"), ("repo", "migrated")];
    w.expect(
        200,
        "POST",
        "/repos/{owner}/{repo}/mirror-sync",
        &migrated,
        "",
        None,
        b,
    )
    .await;
    w.expect(
        403,
        "POST",
        "/repos/{owner}/{repo}/mirror-sync",
        &migrated,
        "",
        None,
        a,
    )
    .await;
    w.expect(
        404,
        "POST",
        "/repos/{owner}/{repo}/mirror-sync",
        &[("owner", "alice"), ("repo", "demo")],
        "",
        None,
        a,
    )
    .await;

    // Push mirrors of the migrated repository (its own address is as good a remote as any).
    let r = w
        .expect(
            200,
            "POST",
            "/repos/{owner}/{repo}/push_mirrors",
            &migrated,
            "",
            Some(
                json!({"remote_address": url, "remote_username": "carol", "remote_password": "secret-1",
                "interval": "1h0m0s", "sync_on_commit": true}),
            ),
            b,
        )
        .await;
    let remote_name = body(&r)["remote_name"].as_str().unwrap().to_owned();
    assert_eq!(body(&r)["interval"], "1h0m0s");
    assert!(!String::from_utf8_lossy(r.body()).contains("secret-1"));
    let r = w
        .call(
            "POST",
            "/repos/{owner}/{repo}/push_mirrors",
            &migrated,
            "",
            Some(json!({"remote_address": "ftp://example.org/x.git"})),
            b,
            Case {
                extra_statuses: vec![422],
                ..Case::default()
            },
        )
        .await;
    assert_eq!(r.status(), 422);
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/push_mirrors",
            &migrated,
            "",
            None,
            b,
        )
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 1);
    let named = [
        ("owner", "bob"),
        ("repo", "migrated"),
        ("name", remote_name.as_str()),
    ];
    w.expect(
        200,
        "GET",
        "/repos/{owner}/{repo}/push_mirrors/{name}",
        &named,
        "",
        None,
        b,
    )
    .await;
    w.expect(
        200,
        "POST",
        "/repos/{owner}/{repo}/push_mirrors-sync",
        &migrated,
        "",
        None,
        b,
    )
    .await;
    w.expect(
        404,
        "GET",
        "/repos/{owner}/{repo}/push_mirrors/{name}",
        &[("owner", "bob"), ("repo", "migrated"), ("name", "nope")],
        "",
        None,
        b,
    )
    .await;
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/push_mirrors/{name}",
        &named,
        "",
        None,
        b,
    )
    .await;
    w.expect(204, "DELETE", "/repos/{owner}/{repo}", &migrated, "", None, b)
        .await;
    source.shutdown().await;
}
