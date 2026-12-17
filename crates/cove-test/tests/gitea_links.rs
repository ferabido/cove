//! URL compatibility for migrated instances (E18.10): the corpus `fixtures/links/gitea.txt` lists links in
//! Gitea's shapes; each must give the page (or the redirect) the corpus names.

use cove_core::Actor;
use cove_core::code_write::{self, CommitFiles, ExpectedFile, FileData, FileOp};
use cove_core::issues::{self, CreateIssue};
use cove_core::releases::{self, CreateRelease};
use cove_core::repos::{self, CreateRepository, RepoRef, Visibility};
use cove_core::users::{self, CreateUser, UserRef};
use cove_test::TestServer;

#[tokio::test]
async fn gitea_link_corpus() {
    let server = TestServer::start().await;
    let ctx = server.services();
    // Without an administrator every page leads to the setup.
    users::bootstrap_admin(
        ctx,
        &Actor::System,
        CreateUser {
            name: "alice".into(),
            email: "a@example.org".into(),
            password: Some(users::Password::new("a long setup passphrase")),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let repo = repos::create_repository(
        ctx,
        &Actor::System,
        CreateRepository {
            owner: Some(UserRef::Name("alice".into())),
            name: "proj".into(),
            visibility: Visibility::Public,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    code_write::commit_files(
        ctx,
        &Actor::System,
        CommitFiles {
            repo: RepoRef::Id(repo.id),
            branch: "trunk".into(),
            create_branch: true,
            start: None,
            expected_tip: None,
            files: vec![FileOp::Write {
                path: "f.txt".into(),
                content: FileData::Text("x\n".into()),
                mode: None,
                expect: ExpectedFile::Any,
            }],
            message: "m".into(),
            signoff: false,
            allow_empty: false,
        },
    )
    .await
    .unwrap();
    let tip = cove_core::code::list_commits(
        ctx,
        &Actor::System,
        cove_core::code::ListCommits::new(RepoRef::Id(repo.id), Some("trunk".into())),
    )
    .await
    .unwrap()
    .commits
    .items
    .remove(0)
    .id;
    let alice = users::user_actor(ctx, &Actor::System, UserRef::Name("alice".into()))
        .await
        .unwrap();
    let release = releases::create_release(
        ctx,
        &alice,
        CreateRelease {
            repo: RepoRef::Id(repo.id),
            tag_name: "v1.0".into(),
            target: Some("trunk".into()),
            title: None,
            body: None,
            draft: false,
            prerelease: false,
        },
    )
    .await
    .unwrap();
    releases::upload_release_asset(
        ctx,
        &alice,
        RepoRef::Id(repo.id),
        release.id,
        "tool.bin",
        None,
        b"hello",
    )
    .await
    .unwrap();
    issues::create_issue(
        ctx,
        &alice,
        CreateIssue {
            repo: RepoRef::Id(repo.id),
            title: "t".into(),
            body: String::new(),
        },
    )
    .await
    .unwrap();

    let client = server.client();
    let corpus = include_str!("../fixtures/links/gitea.txt");
    let mut failures = Vec::new();
    for line in corpus
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
    {
        let mut parts = line.split_whitespace();
        let path = parts.next().unwrap().replace("{sha}", &tip);
        let want: u16 = parts.next().unwrap().parse().unwrap();
        let got = client.get(&path).await;
        let ok = got.status() == want;
        if !ok {
            failures.push(format!(
                "{path}: wanted {want}, got {} {:?}",
                got.status(),
                got.location()
            ));
        }
    }
    server.shutdown().await;
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}
