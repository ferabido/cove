//! Language statistics of a running server (E07.19): a push to the default branch queues the job, the job
//! computes the statistics of the tip with the attributes of its own `.gitattributes`, and they come back
//! in the repository summary and in MCP `get_repository`. Pushes to other branches queue nothing.

use std::time::Duration;

use cove_core::jobs::{self, JobQuery};
use cove_core::repos::{self, CreateRepository, RepoRef, Visibility};
use cove_core::tokens::{self, CreateToken};
use cove_core::users::{self, CreateUser, UserRef};
use cove_core::{Actor, Ctx, PageRequest, Scopes};
use cove_test::{GitClient, TestServer};
use serde_json::json;

async fn languages_of(ctx: &Ctx) -> Option<cove_core::languages::LanguageStats> {
    repos::get_repository(ctx, &Actor::System, RepoRef::name("alice", "demo"))
        .await
        .unwrap()
        .languages
}

async fn wait_for(ctx: &Ctx, what: &str, check: impl Fn(&cove_core::languages::LanguageStats) -> bool) {
    for _ in 0..200 {
        if let Some(stats) = languages_of(ctx).await
            && check(&stats)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting for {what}");
}

async fn queued(ctx: &Ctx) -> usize {
    jobs::list_jobs(
        ctx,
        &Actor::System,
        JobQuery {
            name: Some(cove_core::languages::JOB.to_owned()),
            ..Default::default()
        },
        PageRequest::first().with_limit(100),
    )
    .await
    .unwrap()
    .items
    .len()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_push_to_the_default_branch_updates_the_statistics() {
    let Some(git) = GitClient::find() else { return };
    let server = TestServer::builder()
        .settings(|s| s.jobs.poll_interval_ms = 50)
        .start()
        .await;
    let ctx = server.services();
    users::create_user(
        ctx,
        &Actor::System,
        CreateUser {
            name: "alice".into(),
            email: "alice@example.com".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    repos::create_repository(
        ctx,
        &Actor::System,
        CreateRepository {
            owner: Some(UserRef::Name("alice".into())),
            name: "demo".into(),
            visibility: Visibility::Public,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let token = tokens::create_token(
        ctx,
        &Actor::System,
        CreateToken {
            user: Some("alice".into()),
            name: "t".into(),
            scopes: Scopes::parse("all").unwrap(),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .secret
    .expose()
    .to_owned();

    // Nothing pushed: no statistics.
    assert_eq!(languages_of(ctx).await, None);

    let work = git.env().work_dir();
    git.run(&work, ["init", "-q", "-b", "main", "demo"]);
    let local = work.join("demo");
    let write = |path: &str, text: &str| {
        let file = local.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    };
    write(".gitattributes", "generated/** linguist-generated\n");
    write("src/main.rs", &"fn main() {}\n".repeat(20));
    write("generated/big.rs", &"// generated\n".repeat(1000));
    write("vendor/lib.go", &"package lib\n".repeat(500));
    write("README.md", "# demo\n");
    git.run(&local, ["add", "-A"]);
    git.run(&local, ["commit", "-q", "-m", "first"]);
    let url =
        server
            .url("/alice/demo.git")
            .replacen("http://", &format!("http://x-access-token:{token}@"), 1);
    git.run(&local, ["push", "-q", &url, "main"]);

    wait_for(ctx, "the first statistics", |_| true).await;
    let stats = languages_of(ctx).await.unwrap();
    let names: Vec<_> = stats.languages.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(
        names,
        ["Rust"],
        "generated, vendored and prose files do not count"
    );
    assert_eq!(stats.languages[0].files, 1);
    assert_eq!(stats.branch, "main");
    let first_commit = stats.commit.clone();

    // MCP: the summary carries the languages.
    let client = cove_test::McpClient::connect(&server.url("/mcp?toolsets=all"), Some(&token)).await;
    let summary = client
        .call(
            "get_repository",
            json!({"repository": {"owner": "alice", "name": "demo"}}),
        )
        .await
        .unwrap();
    assert_eq!(summary["languages"][0]["name"], "Rust");
    assert_eq!(summary["languages"][0]["percent"], 100.0);
    assert!(summary["languages"][0]["bytes"].as_u64().unwrap() > 0);

    // A push to another branch queues no job and changes nothing.
    git.run(&local, ["switch", "-q", "-c", "side"]);
    write("side.py", "print(1)\n");
    git.run(&local, ["add", "-A"]);
    git.run(&local, ["commit", "-q", "-m", "side"]);
    git.run(&local, ["push", "-q", &url, "side"]);
    ctx.events().wait_idle().await;
    assert_eq!(queued(ctx).await, 0);
    assert_eq!(languages_of(ctx).await.unwrap().commit, first_commit);

    // A push to the default branch recomputes.
    git.run(&local, ["switch", "-q", "main"]);
    write("tool.py", &"print(1)\n".repeat(100));
    git.run(&local, ["add", "-A"]);
    git.run(&local, ["commit", "-q", "-m", "python"]);
    git.run(&local, ["push", "-q", &url, "main"]);
    wait_for(ctx, "the second statistics", |s| s.commit != first_commit).await;
    let names: Vec<_> = languages_of(ctx)
        .await
        .unwrap()
        .languages
        .iter()
        .map(|l| l.name.clone())
        .collect();
    assert_eq!(names, ["Python", "Rust"]);
}
