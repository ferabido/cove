//! E11.33: a push to `refs/for/<branch>` (the AGit flow) is refused with a clear message and stores nothing; see
//! docs/dev/git.md for the library gap behind it.

use std::path::PathBuf;

use cove_core::repos::{self, CreateRepository, Visibility};
use cove_core::tokens::{self, CreateToken};
use cove_core::users::{self, CreateUser, UserRef};
use cove_core::{Actor, Scopes};
use cove_test::{GitClient, TestServer};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_push_to_refs_for_is_refused_and_leaves_no_reference() {
    let Some(git) = GitClient::find() else { return };
    let server = TestServer::start().await;
    let ctx = server.services();
    users::create_user(
        ctx,
        &Actor::System,
        CreateUser {
            name: "alice".into(),
            email: "alice@example.org".into(),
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
            user: Some(UserRef::Name("alice".into())),
            name: "push".into(),
            scopes: Scopes::parse("write:repository").expect("scopes"),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .secret
    .expose()
    .to_owned();
    let url = server
        .url("/alice/demo.git")
        .replacen("http://", &format!("http://alice:{token}@"), 1);
    let work: PathBuf = git.env().work_dir().join("work");
    git.run(
        git.env().work_dir(),
        ["init", "-q", "-b", "main", work.to_str().unwrap()],
    );
    std::fs::write(work.join("a.txt"), "a\n").unwrap();
    git.run(&work, ["add", "-A"]);
    git.run(&work, ["commit", "-q", "-m", "one"]);
    git.command(&work)
        .args(["push", &url, "main"])
        .output()
        .assert_success();

    let refused = git
        .command(&work)
        .args(["push", &url, "HEAD:refs/for/main"])
        .output();
    assert!(!refused.success(), "{refused:?}");
    assert!(
        refused.stderr().contains("AGit pull requests"),
        "{}",
        refused.stderr()
    );
    let listed = git.command(&work).args(["ls-remote", &url]).output();
    assert!(!listed.stdout().contains("refs/for/"), "{}", listed.stdout());
}
