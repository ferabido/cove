//! Signed commits end to end (E20.4 to E20.7): the branch protection option refuses unsigned pushes over
//! HTTP and SSH (a push of SSH-signed commits is accepted), and git itself verifies a commit the server
//! signed with the published instance key. The git and ssh programs are test clients only; the server
//! starts no process (`assert_no_child_processes`).

use cove_core::Actor;
use cove_core::Scopes;
use cove_core::code_write::{self, CommitFiles, FileData, FileOp};
use cove_core::collaborators::{AddCollaborator, add_collaborator};
use cove_core::protection::{self, CreateProtectionRule, RuleKind};
use cove_core::repos::{self, CreateRepository, RepoRef, Role, Visibility};
use cove_core::signing::{self, AddSigningKey, InstanceRule, UpdateSigningSettings};
use cove_core::ssh_keys::{self, AddSshKey};
use cove_core::tokens::{self, CreateToken};
use cove_core::users::{self, CreateUser, UserRef};
use cove_test::{GitClient, SshClient, TestServer};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unsigned_pushes_are_refused_by_the_rule_over_http_and_ssh() {
    let (Some(git), Some(ssh)) = (GitClient::find(), SshClient::find()) else {
        return;
    };
    let server = TestServer::start().await;
    let ctx = server.services();
    for name in ["alice", "bob"] {
        users::create_user(
            ctx,
            &Actor::System,
            CreateUser {
                name: name.into(),
                email: format!("{name}@example.org"),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }
    let token = tokens::create_token(
        ctx,
        &Actor::System,
        CreateToken {
            user: Some(UserRef::Name("bob".into())),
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
    let alice_token = tokens::create_token(
        ctx,
        &Actor::System,
        CreateToken {
            user: Some(UserRef::Name("alice".into())),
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
    let login = ssh.keygen("bob-login", "ed25519");
    let signer = ssh.keygen("bob-signer", "ed25519");
    ssh_keys::add_key(
        ctx,
        &Actor::System,
        AddSshKey {
            user: Some(UserRef::Name("bob".into())),
            title: None,
            key: login.public.clone(),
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
            visibility: Visibility::Private,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    add_collaborator(
        ctx,
        &Actor::System,
        AddCollaborator {
            repo: RepoRef::name("alice", "demo"),
            user: UserRef::Name("bob".into()),
            role: Role::Write,
        },
    )
    .await
    .unwrap();

    let http = |who: &str, token: &str| {
        server
            .url("/alice/demo.git")
            .replacen("http://", &format!("http://{who}:{token}@"), 1)
    };
    let work = git.env().work_dir().join("local");
    git.run(
        git.env().work_dir(),
        ["init", "-q", "-b", "main", work.to_str().unwrap()],
    );
    let commit = |name: &str, signed: bool| -> String {
        std::fs::write(work.join(format!("{name}.txt")), format!("{name}\n")).unwrap();
        git.run(&work, ["add", "-A"]);
        if signed {
            let key = signer.private.to_str().unwrap();
            git.run(
                &work,
                [
                    "-c",
                    "gpg.format=ssh",
                    "-c",
                    &format!("user.signingkey={key}"),
                    "commit",
                    "-q",
                    "-S",
                    "-m",
                    name,
                ],
            );
        } else {
            git.run(&work, ["commit", "-q", "-m", name]);
        }
        git.run(&work, ["rev-parse", "HEAD"]).trim().to_owned()
    };
    let tip = |branch: &str| {
        let out = git.output(
            &work,
            [
                "ls-remote",
                &http("alice", &alice_token),
                &format!("refs/heads/{branch}"),
            ],
        );
        out.stdout().split_whitespace().next().map(str::to_owned)
    };

    // The first push, before any rule, by the owner (unsigned).
    let base = commit("base", false);
    git.command(&work)
        .args(["push", "-q", &http("alice", &alice_token), "main"])
        .output()
        .assert_success();
    protection::create_protection_rule(ctx, &Actor::System, {
        let mut rule = CreateProtectionRule::new(RepoRef::name("alice", "demo"), RuleKind::Branch, "main");
        rule.require_signed_commits = true;
        rule
    })
    .await
    .unwrap();

    // bob's unsigned commit is refused over HTTP, with the reason.
    let unsigned = commit("unsigned", false);
    let out = git
        .command(&work)
        .args(["push", "-q", &http("bob", &token), "HEAD:refs/heads/main"])
        .output();
    assert!(!out.success(), "{}", out.stderr());
    assert!(
        out.stderr().contains("signed_commits_required"),
        "{}",
        out.stderr()
    );
    assert_eq!(tip("main").as_deref(), Some(base.as_str()));

    // The same commit over SSH.
    let ssh_url = format!("ssh://git@{}/alice/demo.git", server.ssh_addr());
    let out = git
        .command(&work)
        .env("GIT_SSH_COMMAND", ssh.git_ssh_command(&login))
        .args(["push", "-q", &ssh_url, "HEAD:refs/heads/main"])
        .output();
    assert!(!out.success());
    assert!(
        out.stderr().contains("signed_commits_required"),
        "{}",
        out.stderr()
    );

    // A signed commit whose key is not registered is refused too (unknown_key).
    git.run(&work, ["reset", "-q", "--hard", &base]);
    let foreign = commit("foreign", true);
    let out = git
        .command(&work)
        .args(["push", "-q", &http("bob", &token), "HEAD:refs/heads/main"])
        .output();
    assert!(!out.success());
    assert!(out.stderr().contains("unknown_key"), "{}", out.stderr());

    // Once bob registers the key, signed commits pass over HTTP and over SSH.
    signing::add_signing_key(
        ctx,
        &Actor::System,
        AddSigningKey {
            user: Some(UserRef::Name("bob".into())),
            key: Some(signer.public.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    git.command(&work)
        .args(["push", "-q", &http("bob", &token), "HEAD:refs/heads/main"])
        .output()
        .assert_success();
    assert_eq!(tip("main").as_deref(), Some(foreign.as_str()));
    let second = commit("second", true);
    git.command(&work)
        .env("GIT_SSH_COMMAND", ssh.git_ssh_command(&login))
        .args(["push", "-q", &ssh_url, "HEAD:refs/heads/main"])
        .output()
        .assert_success();
    assert_eq!(tip("main").as_deref(), Some(second.as_str()));

    // An unsigned commit on top of signed ones is refused; the administrator is exempt.
    let third = commit("third", false);
    assert!(
        !git.command(&work)
            .args(["push", "-q", &http("bob", &token), "HEAD:refs/heads/main"])
            .output()
            .success()
    );
    git.command(&work)
        .args(["push", "-q", &http("alice", &alice_token), "HEAD:refs/heads/main"])
        .output()
        .assert_success();
    assert_eq!(tip("main").as_deref(), Some(third.as_str()));
    let _ = unsigned;
    server.assert_no_child_processes();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn git_verifies_a_commit_the_server_signed_with_the_published_key() {
    let (Some(git), Some(_ssh)) = (GitClient::find(), SshClient::find()) else {
        return;
    };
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
    let token = tokens::create_token(
        ctx,
        &Actor::System,
        CreateToken {
            user: Some(UserRef::Name("alice".into())),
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
    repos::create_repository(
        ctx,
        &Actor::System,
        CreateRepository {
            owner: Some(UserRef::Name("alice".into())),
            name: "demo".into(),
            visibility: Visibility::Private,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    signing::update_signing_settings(
        ctx,
        &Actor::System,
        UpdateSigningSettings {
            instance_rule: Some(InstanceRule::Always),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let alice = Actor::System;
    let _ = &alice;
    let made = code_write::commit_files(
        ctx,
        &Actor::System,
        CommitFiles {
            repo: RepoRef::name("alice", "demo"),
            branch: "main".into(),
            create_branch: true,
            start: None,
            expected_tip: None,
            files: vec![FileOp::Write {
                path: "a.txt".into(),
                content: FileData::Text("a\n".into()),
                mode: None,
                expect: code_write::ExpectedFile::Absent,
            }],
            message: "From the server".into(),
            signoff: false,
            allow_empty: false,
        },
    )
    .await
    .unwrap();
    let sha = match made {
        code_write::CommitOutcome::Committed(done) => done.commit,
        other => panic!("{other:?}"),
    };
    let published = signing::instance_signing_key(ctx).await.unwrap();

    let work = git.env().work_dir().join("clone");
    let url = server
        .url("/alice/demo.git")
        .replacen("http://", &format!("http://alice:{token}@"), 1);
    git.run(
        git.env().work_dir(),
        ["clone", "-q", &url, work.to_str().unwrap()],
    );
    let allowed = git.env().work_dir().join("allowed_signers");
    std::fs::write(&allowed, format!("{}\n", published.allowed_signers)).unwrap();
    let verify = git
        .command(&work)
        .args([
            "-c",
            "gpg.format=ssh",
            "-c",
            &format!("gpg.ssh.allowedSignersFile={}", allowed.display()),
            "verify-commit",
            &sha,
        ])
        .output();
    verify.assert_success();
    server.assert_no_child_processes();
    server.shutdown().await;
}
