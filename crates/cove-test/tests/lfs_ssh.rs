//! Git LFS over SSH (E19.2): `git-lfs-authenticate` hands out the address of the LFS API and a short-lived
//! bearer token to a client that signed in with an SSH key; the token then drives the batch API. The SSH
//! client is the machine's OpenSSH in an isolated environment (skipped when it is missing).

use cove_core::Actor;
use cove_core::repos::{self, CreateRepository, Visibility};
use cove_core::ssh_keys::{self, AddSshKey};
use cove_core::users::{self, CreateUser, UserRef};
use cove_test::{ClientKey, SshClient, TestServer};
use serde_json::{Value, json};

struct Lab {
    server: TestServer,
    ssh: SshClient,
    alice: ClientKey,
    bob: ClientKey,
}

async fn lab() -> Option<Lab> {
    let ssh = SshClient::find()?;
    let server = TestServer::start().await;
    let ctx = server.services();
    let mut keys = Vec::new();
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
        let key = ssh.keygen(name, "ed25519");
        ssh_keys::add_key(
            ctx,
            &Actor::System,
            AddSshKey {
                user: Some(UserRef::Name(name.into())),
                title: None,
                key: key.public.clone(),
            },
        )
        .await
        .unwrap();
        keys.push(key);
    }
    for (name, visibility) in [("pub", Visibility::Public), ("priv", Visibility::Private)] {
        repos::create_repository(
            ctx,
            &Actor::System,
            CreateRepository {
                owner: Some(UserRef::Name("alice".into())),
                name: name.into(),
                visibility,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }
    let bob = keys.pop()?;
    let alice = keys.pop()?;
    Some(Lab {
        server,
        ssh,
        alice,
        bob,
    })
}

impl Lab {
    async fn authenticate(&self, key: &ClientKey, repo: &str, operation: &str) -> (i32, Value, String) {
        let command = format!("git-lfs-authenticate 'alice/{repo}' {operation}");
        let out = self
            .ssh
            .run(self.server.ssh_addr(), Some(key), &[], &[command.as_str()])
            .await;
        let json = serde_json::from_str(&out.stdout).unwrap_or(Value::Null);
        (out.status, json, out.stderr)
    }
}

#[tokio::test]
async fn the_token_of_git_lfs_authenticate_drives_the_api() {
    let Some(lab) = lab().await else { return };
    let (status, answer, _) = lab.authenticate(&lab.alice, "priv", "upload").await;
    assert_eq!(status, 0);
    let href = answer["href"].as_str().unwrap().to_owned();
    assert_eq!(href, lab.server.url("/alice/priv.git/info/lfs"));
    let bearer = answer["header"]["Authorization"].as_str().unwrap().to_owned();
    assert!(bearer.starts_with("Bearer lfs_"));
    assert!(answer["expires_in"].as_u64().unwrap() > 0);

    // The token uploads and downloads through the HTTP API, with no other credentials.
    let content = b"over ssh".to_vec();
    let oid: String = ring::digest::digest(&ring::digest::SHA256, &content)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let client = lab.server.client();
    let batch = |operation: &str| {
        client
            .reqwest()
            .post(format!("{href}/objects/batch"))
            .header("authorization", &bearer)
            .header("content-type", "application/vnd.git-lfs+json")
            .body(
                json!({ "operation": operation, "objects": [{ "oid": oid, "size": content.len() }] })
                    .to_string(),
            )
    };
    let reply = client.send(batch("upload")).await;
    assert_eq!(reply.status(), 200);
    let reply: Value = reply.json();
    let put = client
        .reqwest()
        .put(reply["objects"][0]["actions"]["upload"]["href"].as_str().unwrap())
        .header("authorization", &bearer)
        .body(content.clone());
    assert_eq!(client.send(put).await.status(), 200);
    let reply = client.send(batch("download")).await;
    assert!(reply.json::<Value>()["objects"][0]["actions"]["download"].is_object());

    // A download token does not upload.
    let (_, answer, _) = lab.authenticate(&lab.alice, "priv", "download").await;
    let weak = answer["header"]["Authorization"].as_str().unwrap().to_owned();
    let reply = client
        .send(
            client
                .reqwest()
                .post(format!("{href}/objects/batch"))
                .header("authorization", &weak)
                .body(json!({ "operation": "upload", "objects": [] }).to_string()),
        )
        .await;
    assert_eq!(reply.status(), 401);
}

#[tokio::test]
async fn access_is_the_access_of_git() {
    let Some(lab) = lab().await else { return };
    // Bob may read the public repository and not write it; the private one is not there for him.
    let (status, _, _) = lab.authenticate(&lab.bob, "pub", "download").await;
    assert_eq!(status, 0);
    let (status, answer, stderr) = lab.authenticate(&lab.bob, "pub", "upload").await;
    assert_ne!(status, 0);
    assert_eq!(answer, Value::Null);
    assert!(stderr.contains("access denied"), "{stderr}");
    let (status, _, stderr) = lab.authenticate(&lab.bob, "priv", "download").await;
    assert_ne!(status, 0);
    assert!(stderr.contains("not found"), "{stderr}");
    // A bad operation is a refused command.
    let (status, _, _) = lab.authenticate(&lab.alice, "priv", "delete").await;
    assert_ne!(status, 0);
}
