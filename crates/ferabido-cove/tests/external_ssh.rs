//! External OpenSSH mode (E06.12): `ferabido-cove authorized-keys` and `ferabido-cove serv` against a server of the
//! harness, reached through its control socket. The host's `sshd` is replaced by a small script that does what
//! sshd does with the forced command (it sets `SSH_ORIGINAL_COMMAND` and runs `serv`); a container test with a
//! real OpenSSH in front is described in docs/dev/git.md (no network or container runtime is used here).

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use cove_core::Actor;
use cove_core::repos::{self, CreateRepository, Visibility};
use cove_core::ssh_keys::{self, AddSshKey};
use cove_core::users::{self, CreateUser, UserRef};
use cove_test::{GitClient, TestServer};

const KEY_TYPE: &str = "ssh-ed25519";
const KEY: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl";

fn binary() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferabido-cove"));
    cmd.env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        cmd.env("PATH", path);
    }
    cmd
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn authorized_keys_prints_a_forced_command_for_known_keys_only() {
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
    let info = ssh_keys::add_key(
        ctx,
        &Actor::System,
        AddSshKey {
            user: Some(UserRef::Name("alice".into())),
            title: None,
            key: format!("{KEY_TYPE} {KEY}"),
        },
    )
    .await
    .unwrap();
    let data = server.data_dir().to_owned();
    let cwd = server.root().join("cwd");
    std::fs::create_dir_all(&cwd).unwrap();

    let known = binary()
        .current_dir(&cwd)
        .args([
            "--data-dir",
            data.to_str().unwrap(),
            "authorized-keys",
            "git",
            KEY_TYPE,
            KEY,
        ])
        .output()
        .unwrap();
    assert!(
        known.status.success(),
        "{}",
        String::from_utf8_lossy(&known.stderr)
    );
    let text = String::from_utf8(known.stdout).unwrap();
    assert!(text.starts_with("command=\""), "{text}");
    assert!(
        text.contains(&format!("serv --fingerprint {}", info.fingerprint)),
        "{text}"
    );
    assert!(text.contains(",restrict ssh-ed25519 AAAA"), "{text}");

    // An unknown key: no line, success (sshd then tries the next source).
    let other = "AAAAC3NzaC1lZDI1NTE5AAAAIHt1NUbJdoDyBEpFQ3dyXWmobsbTV0yUChM3BhEFvCCx";
    let unknown = binary()
        .current_dir(&cwd)
        .args([
            "--data-dir",
            data.to_str().unwrap(),
            "authorized-keys",
            "git",
            KEY_TYPE,
            other,
        ])
        .output()
        .unwrap();
    assert!(unknown.status.success());
    assert!(
        unknown.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&unknown.stdout)
    );

    // No server: a failure on standard error, nothing on standard output.
    let none = binary()
        .current_dir(&cwd)
        .args([
            "--data-dir",
            cwd.join("nothing").to_str().unwrap(),
            "authorized-keys",
            "git",
            KEY_TYPE,
            KEY,
        ])
        .output()
        .unwrap();
    assert!(!none.status.success());
    assert!(none.stdout.is_empty());
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn serv_relays_a_clone_and_a_push_and_refuses_unknown_keys() {
    let Some(git) = GitClient::find() else {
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
    let info = ssh_keys::add_key(
        ctx,
        &Actor::System,
        AddSshKey {
            user: Some(UserRef::Name("alice".into())),
            title: None,
            key: format!("{KEY_TYPE} {KEY}"),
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
    let data = server.data_dir().to_owned();
    let bin = env!("CARGO_BIN_EXE_ferabido-cove");
    let script = |name: &str, fingerprint: &str| {
        let path = server.root().join(name);
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\n# What sshd does with a forced command: the client's command line goes into SSH_ORIGINAL_COMMAND.\nfor last; do :; done\nSSH_ORIGINAL_COMMAND=\"$last\" exec env -i PATH=\"$PATH\" SSH_ORIGINAL_COMMAND=\"$last\" '{bin}' --data-dir '{}' serv --fingerprint '{fingerprint}'\n",
                data.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    };
    let good = script("ssh-good.sh", &info.fingerprint);
    let bad = script("ssh-bad.sh", "SHA256:unknownunknownunknownunknownunknownunknown0");
    let url = "ssh://git@localhost/alice/demo.git";

    // Push through the relay.
    let work = git.env().work_dir().join("work");
    git.run(
        git.env().work_dir(),
        ["init", "-q", "-b", "main", work.to_str().unwrap()],
    );
    std::fs::write(work.join("a.txt"), "hello\n").unwrap();
    git.run(&work, ["add", "-A"]);
    git.run(&work, ["commit", "-q", "-m", "one"]);
    git.command(&work)
        .args(["push", url, "main"])
        .env("GIT_SSH_COMMAND", &good)
        .output()
        .assert_success();

    // Clone it back.
    let copy = git.env().work_dir().join("copy");
    git.command(git.env().work_dir())
        .args(["clone", "-q", url, copy.to_str().unwrap()])
        .env("GIT_SSH_COMMAND", &good)
        .output()
        .assert_success();
    assert_eq!(std::fs::read_to_string(copy.join("a.txt")).unwrap(), "hello\n");

    // A key the server does not know gets nothing.
    let refused = git
        .command(git.env().work_dir())
        .args(["ls-remote", url])
        .env("GIT_SSH_COMMAND", &bad)
        .output();
    refused.assert_failure();
    assert!(
        refused.stderr().contains("the key is not known"),
        "{}",
        refused.stderr()
    );

    // A command that is no git command is refused by the server's rules.
    let status = Command::new(&good).arg("localhost").arg("ls /").output().unwrap();
    assert!(!status.status.success());
    assert!(String::from_utf8_lossy(&status.stderr).contains("only git-upload-pack"));
    server.shutdown().await;
}
