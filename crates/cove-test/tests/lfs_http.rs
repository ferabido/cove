//! Git LFS over HTTP (E19.1): the batch API and the basic transfer, driven the way the git-lfs client
//! drives them (JSON of the specification, `Authorization` headers, the actions of the answer). Per-repository
//! ownership of objects, the object and quota limits, short-lived tokens, and access (anonymous, wrong
//! user, read-only token). The client tests with the real `git-lfs` live in `lfs_client.rs`.

use cove_core::repos::{self, CreateRepository, Visibility};
use cove_core::tokens::{self, CreateToken};
use cove_core::users::{self, CreateUser, UserRef};
use cove_core::{Actor, Scopes};
use cove_test::TestServer;
use serde_json::{Value, json};

pub fn oid_of(bytes: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, bytes)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub struct Forge {
    pub server: TestServer,
    pub alice: String,
    pub bob: String,
    pub reader: String,
}

async fn token(server: &TestServer, user: &str, scopes: &str, read_only: bool, name: &str) -> String {
    tokens::create_token(
        server.services(),
        &Actor::System,
        CreateToken {
            user: Some(UserRef::Name(user.into())),
            name: name.into(),
            scopes: Scopes::parse(scopes).expect("scopes"),
            read_only,
            ..Default::default()
        },
    )
    .await
    .expect("create a token")
    .secret
    .expose()
    .to_owned()
}

pub async fn repo(server: &TestServer, owner: &str, name: &str, visibility: Visibility) {
    repos::create_repository(
        server.services(),
        &Actor::System,
        CreateRepository {
            owner: Some(UserRef::Name(owner.into())),
            name: name.into(),
            visibility,
            ..Default::default()
        },
    )
    .await
    .expect("create the repository");
}

/// A forge with alice (public repository `open`, private repository `closed`), bob and tokens.
pub async fn forge(settings: impl FnOnce(&mut ferabido_cove::config::Settings)) -> Forge {
    let server = TestServer::builder().settings(settings).start().await;
    for user in ["alice", "bob"] {
        users::create_user(
            server.services(),
            &Actor::System,
            CreateUser {
                name: user.into(),
                email: format!("{user}@example.org"),
                ..Default::default()
            },
        )
        .await
        .expect("create a user");
    }
    repo(&server, "alice", "open", Visibility::Public).await;
    repo(&server, "alice", "closed", Visibility::Private).await;
    repo(&server, "alice", "other", Visibility::Private).await;
    let alice = token(&server, "alice", "write:repository", false, "write").await;
    let reader = token(&server, "alice", "read:repository", true, "read").await;
    let bob = token(&server, "bob", "write:repository", false, "bobs").await;
    Forge {
        server,
        alice,
        bob,
        reader,
    }
}

pub struct Reply {
    pub status: u16,
    pub json: Value,
}

impl Forge {
    pub fn url(&self, path: &str) -> String {
        self.server.url(path)
    }

    pub async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        auth: Option<(&str, &str)>,
        body: Option<Value>,
    ) -> Reply {
        let client = self.server.client();
        let mut request = client.reqwest().request(method, self.url(path));
        if let Some((user, secret)) = auth {
            request = request.basic_auth(user, Some(secret));
        }
        if let Some(body) = body {
            request = request
                .header("content-type", "application/vnd.git-lfs+json")
                .body(body.to_string());
        }
        let response = client.send(request).await;
        let status = response.status();
        let json = serde_json::from_slice(response.body()).unwrap_or(Value::Null);
        Reply { status, json }
    }

    pub async fn batch(
        &self,
        repo: &str,
        operation: &str,
        objects: &[(&str, usize)],
        auth: Option<(&str, &str)>,
    ) -> Reply {
        let objects: Vec<Value> = objects
            .iter()
            .map(|(oid, size)| json!({ "oid": oid, "size": size }))
            .collect();
        self.request(
            reqwest::Method::POST,
            &format!("/alice/{repo}.git/info/lfs/objects/batch"),
            auth,
            Some(json!({ "operation": operation, "transfers": ["basic"], "objects": objects })),
        )
        .await
    }

    /// Uploads `content` with the actions of a batch answer, as the client does: the upload, then the verify.
    pub async fn upload(&self, repo: &str, content: &[u8], auth: (&str, &str)) {
        let oid = oid_of(content);
        let reply = self
            .batch(repo, "upload", &[(&oid, content.len())], Some(auth))
            .await;
        assert_eq!(reply.status, 200, "{:?}", reply.json);
        let object = &reply.json["objects"][0];
        let upload = &object["actions"]["upload"];
        let client = self.server.client();
        let mut put = client
            .reqwest()
            .put(upload["href"].as_str().expect("an upload href"))
            .body(content.to_vec());
        for (name, value) in upload["header"].as_object().expect("headers") {
            put = put.header(name, value.as_str().unwrap());
        }
        assert_eq!(client.send(put).await.status(), 200);
        let verify = &object["actions"]["verify"];
        let mut post = client
            .reqwest()
            .post(verify["href"].as_str().expect("a verify href"))
            .header("content-type", "application/vnd.git-lfs+json")
            .body(json!({ "oid": oid, "size": content.len() }).to_string());
        for (name, value) in verify["header"].as_object().expect("headers") {
            post = post.header(name, value.as_str().unwrap());
        }
        assert_eq!(client.send(post).await.status(), 200);
    }
}

#[tokio::test]
async fn an_object_goes_up_and_comes_down_with_the_actions_of_the_batch() {
    let forge = forge(|_| {}).await;
    let content = b"large file content\n".repeat(1000);
    let oid = oid_of(&content);
    let alice = ("alice", forge.alice.as_str());

    // Not there yet: the upload is asked for, the download refused per object.
    let reply = forge
        .batch("open", "download", &[(&oid, content.len())], Some(alice))
        .await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.json["objects"][0]["error"]["code"], 404);
    forge.upload("open", &content, alice).await;

    // A second upload of the same object needs no action.
    let reply = forge
        .batch("open", "upload", &[(&oid, content.len())], Some(alice))
        .await;
    assert_eq!(reply.json["objects"][0].get("actions"), None);
    assert_eq!(reply.json["objects"][0].get("error"), None);

    let reply = forge
        .batch("open", "download", &[(&oid, content.len())], Some(alice))
        .await;
    let download = &reply.json["objects"][0]["actions"]["download"];
    assert_eq!(reply.json["transfer"], "basic");
    let client = forge.server.client();
    let mut get = client.reqwest().get(download["href"].as_str().unwrap());
    for (name, value) in download["header"].as_object().unwrap() {
        get = get.header(name, value.as_str().unwrap());
    }
    let response = client.send(get).await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.body(), &content[..]);
}

#[tokio::test]
async fn a_wrong_hash_or_size_is_refused_and_stores_nothing() {
    let forge = forge(|_| {}).await;
    let alice = ("alice", forge.alice.as_str());
    let content = b"the real content".to_vec();
    let oid = oid_of(&content);
    let client = forge.server.client();
    let put = |oid: &str, size: usize, body: &[u8]| {
        client
            .reqwest()
            .put(forge.url(&format!("/alice/open.git/info/lfs/objects/{oid}/{size}")))
            .basic_auth("alice", Some(&forge.alice))
            .body(body.to_vec())
    };
    // The bytes are not the object the oid names.
    assert_eq!(
        client.send(put(&oid, 16, b"another content!")).await.status(),
        422
    );
    // More or fewer bytes than announced.
    assert_eq!(
        client.send(put(&oid, 16, b"the real content!")).await.status(),
        422
    );
    assert_eq!(client.send(put(&oid, 16, b"the real")).await.status(), 422);
    // A malformed oid.
    assert_eq!(client.send(put("xyz", 16, &content)).await.status(), 422);
    let reply = forge
        .batch("open", "download", &[(&oid, content.len())], Some(alice))
        .await;
    assert_eq!(reply.json["objects"][0]["error"]["code"], 404);
    // Verify of what is not there.
    let reply = forge
        .request(
            reqwest::Method::POST,
            "/alice/open.git/info/lfs/verify",
            Some(alice),
            Some(json!({ "oid": oid, "size": content.len() })),
        )
        .await;
    assert_eq!(reply.status, 404);
}

#[tokio::test]
async fn objects_belong_to_their_repository() {
    let forge = forge(|_| {}).await;
    let alice = ("alice", forge.alice.as_str());
    let content = b"private bytes".to_vec();
    let oid = oid_of(&content);
    forge.upload("closed", &content, alice).await;

    // The other repository of the same owner does not have it, although the bytes are in the store.
    let reply = forge
        .batch("other", "download", &[(&oid, content.len())], Some(alice))
        .await;
    assert_eq!(reply.json["objects"][0]["error"]["code"], 404);
    let get = forge
        .request(
            reqwest::Method::GET,
            &format!("/alice/other.git/info/lfs/objects/{oid}"),
            Some(alice),
            None,
        )
        .await;
    assert_eq!(get.status, 404);
    // Claiming the oid takes the bytes: the upload there is asked for and checked against the hash.
    let reply = forge
        .batch("other", "upload", &[(&oid, content.len())], Some(alice))
        .await;
    assert!(reply.json["objects"][0]["actions"]["upload"].is_object());
}

#[tokio::test]
async fn access_follows_the_repository() {
    let forge = forge(|_| {}).await;
    let alice = ("alice", forge.alice.as_str());
    let content = b"public bytes".to_vec();
    let oid = oid_of(&content);
    forge.upload("open", &content, alice).await;
    forge.upload("closed", &content, alice).await;

    // Anonymous: reads a public repository, is asked to sign in for a private one and for any upload.
    let reply = forge
        .batch("open", "download", &[(&oid, content.len())], None)
        .await;
    assert_eq!(reply.status, 200);
    assert!(reply.json["objects"][0]["actions"]["download"]["href"].is_string());
    assert_eq!(reply.json["objects"][0]["authenticated"], false);
    assert_eq!(
        forge
            .batch("closed", "download", &[(&oid, content.len())], None)
            .await
            .status,
        401
    );
    assert_eq!(
        forge
            .batch("open", "upload", &[(&oid, content.len())], None)
            .await
            .status,
        401
    );
    let get = forge
        .request(
            reqwest::Method::GET,
            &format!("/alice/open.git/info/lfs/objects/{oid}"),
            None,
            None,
        )
        .await;
    assert_eq!(get.status, 200);

    // Bob sees the public repository and not the private one; he may not upload to alice's repository.
    let bob = ("bob", forge.bob.as_str());
    assert_eq!(
        forge
            .batch("open", "download", &[(&oid, content.len())], Some(bob))
            .await
            .status,
        200
    );
    assert_eq!(
        forge
            .batch("closed", "download", &[(&oid, content.len())], Some(bob))
            .await
            .status,
        404
    );
    assert_eq!(
        forge
            .batch("open", "upload", &[(&oid, content.len())], Some(bob))
            .await
            .status,
        403
    );

    // A read-only token downloads and does not upload.
    let reader = ("alice", forge.reader.as_str());
    assert_eq!(
        forge
            .batch("closed", "download", &[(&oid, content.len())], Some(reader))
            .await
            .status,
        200
    );
    assert_eq!(
        forge
            .batch("closed", "upload", &[(&oid, content.len())], Some(reader))
            .await
            .status,
        403
    );

    // Wrong credentials.
    let wrong = ("alice", "cove_nope");
    assert_eq!(
        forge
            .batch("open", "download", &[(&oid, content.len())], Some(wrong))
            .await
            .status,
        401
    );
}

#[tokio::test]
async fn the_token_of_an_action_works_for_its_repository_and_operation_only() {
    let forge = forge(|_| {}).await;
    let alice = ("alice", forge.alice.as_str());
    let content = b"token bytes".to_vec();
    let oid = oid_of(&content);
    forge.upload("closed", &content, alice).await;

    let reply = forge
        .batch("closed", "download", &[(&oid, content.len())], Some(alice))
        .await;
    let download = &reply.json["objects"][0]["actions"]["download"];
    let bearer = download["header"]["Authorization"].as_str().unwrap().to_owned();
    assert!(bearer.starts_with("Bearer lfs_"), "{bearer}");
    assert!(download["expires_in"].as_u64().unwrap() > 0);
    let client = forge.server.client();
    let with = |method: reqwest::Method, path: &str| {
        client
            .reqwest()
            .request(method, forge.url(path))
            .header("authorization", &bearer)
    };
    // It downloads from the repository it was made for...
    let path = format!("/alice/closed.git/info/lfs/objects/{oid}");
    assert_eq!(client.send(with(reqwest::Method::GET, &path)).await.status(), 200);
    // ... not from another one, and a download token does not upload.
    let other = format!("/alice/other.git/info/lfs/objects/{oid}");
    assert_eq!(
        client.send(with(reqwest::Method::GET, &other)).await.status(),
        401
    );
    let put = format!("/alice/closed.git/info/lfs/objects/{oid}/{}", content.len());
    assert_eq!(
        client
            .send(with(reqwest::Method::PUT, &put).body(content.clone()))
            .await
            .status(),
        401
    );
    // An unknown token.
    let unknown = client
        .reqwest()
        .get(forge.url(&path))
        .header("authorization", "Bearer lfs_0000");
    assert_eq!(client.send(unknown).await.status(), 401);
}

#[tokio::test]
async fn limits_are_answered_per_object() {
    let forge = forge(|s| {
        s.lfs.max_object_mb = 1;
        s.lfs.repository_quota_mb = 2;
    })
    .await;
    let alice = ("alice", forge.alice.as_str());
    let big = vec![1_u8; 1024 * 1024 + 1];
    let a = vec![2_u8; 900 * 1024];
    let b = vec![3_u8; 900 * 1024];
    let c = vec![4_u8; 900 * 1024];
    let (oid_big, oid_a, oid_b, oid_c) = (oid_of(&big), oid_of(&a), oid_of(&b), oid_of(&c));

    let reply = forge
        .batch(
            "open",
            "upload",
            &[
                (&oid_big, big.len()),
                (&oid_a, a.len()),
                (&oid_b, b.len()),
                (&oid_c, c.len()),
            ],
            Some(alice),
        )
        .await;
    assert_eq!(reply.status, 200);
    let objects = reply.json["objects"].as_array().unwrap();
    assert_eq!(objects[0]["error"]["code"], 413, "the object is too large");
    assert!(objects[1]["actions"]["upload"].is_object());
    assert!(objects[2]["actions"]["upload"].is_object());
    assert_eq!(
        objects[3]["error"]["code"], 413,
        "the quota is used up by the objects before"
    );

    // The transfer itself is checked too.
    let client = forge.server.client();
    let put = client
        .reqwest()
        .put(forge.url(&format!(
            "/alice/open.git/info/lfs/objects/{oid_big}/{}",
            big.len()
        )))
        .basic_auth("alice", Some(&forge.alice))
        .body(big.clone());
    assert_eq!(client.send(put).await.status(), 413);
    forge.upload("open", &a, alice).await;
    forge.upload("open", &b, alice).await;
    let put = client
        .reqwest()
        .put(forge.url(&format!("/alice/open.git/info/lfs/objects/{oid_c}/{}", c.len())))
        .basic_auth("alice", Some(&forge.alice))
        .body(c.clone());
    assert_eq!(client.send(put).await.status(), 413);
}

#[tokio::test]
async fn a_bad_request_is_refused() {
    let forge = forge(|_| {}).await;
    let alice = ("alice", forge.alice.as_str());
    let oid = "a".repeat(64);
    let path = "/alice/open.git/info/lfs/objects/batch";
    let post = |body: Value| forge.request(reqwest::Method::POST, path, Some(alice), Some(body));
    assert_eq!(
        post(json!({ "operation": "delete", "objects": [] })).await.status,
        422
    );
    assert_eq!(
        post(json!({ "operation": "download", "transfers": ["tus"], "objects": [] }))
            .await
            .status,
        422
    );
    assert_eq!(
        post(json!({ "operation": "download", "hash_algo": "sha1", "objects": [] }))
            .await
            .status,
        409
    );
    // A malformed object is answered on its own, the rest goes on.
    let reply = post(json!({ "operation": "download", "objects": [{ "oid": "nope", "size": 1 }, { "oid": oid, "size": 1 }] })).await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.json["objects"][0]["error"]["code"], 422);
    assert_eq!(reply.json["objects"][1]["error"]["code"], 404);
    // The path without `.git` works too.
    let reply = forge
        .request(
            reqwest::Method::POST,
            "/alice/open/info/lfs/objects/batch",
            Some(alice),
            Some(json!({ "operation": "download", "objects": [] })),
        )
        .await;
    assert_eq!(reply.status, 200);
}

#[tokio::test]
async fn switched_off_it_answers_501() {
    let forge = forge(|s| s.lfs.enabled = false).await;
    let alice = ("alice", forge.alice.as_str());
    let reply = forge.batch("open", "download", &[], Some(alice)).await;
    assert_eq!(reply.status, 501);
}

// ---- Locks (E19.3) ----

async fn lock(forge: &Forge, repo: &str, path: &str, auth: (&str, &str)) -> Reply {
    forge
        .request(
            reqwest::Method::POST,
            &format!("/alice/{repo}.git/info/lfs/locks"),
            Some(auth),
            Some(json!({ "path": path, "ref": { "name": "refs/heads/main" } })),
        )
        .await
}

async fn unlock(forge: &Forge, auth: (&str, &str), id: &str, force: bool) -> Reply {
    forge
        .request(
            reqwest::Method::POST,
            &format!("/alice/closed.git/info/lfs/locks/{id}/unlock"),
            Some(auth),
            Some(json!({ "force": force })),
        )
        .await
}

async fn collaborate(forge: &Forge, repo: &str, user: &str, role: cove_core::repos::Role) {
    cove_core::collaborators::add_collaborator(
        forge.server.services(),
        &Actor::System,
        cove_core::collaborators::AddCollaborator {
            repo: cove_core::repos::RepoRef::name("alice", repo),
            user: UserRef::Name(user.into()),
            role,
        },
    )
    .await
    .expect("add a collaborator");
}

#[tokio::test]
async fn locks_are_created_listed_verified_and_removed() {
    let forge = forge(|_| {}).await;
    collaborate(&forge, "closed", "bob", cove_core::repos::Role::Write).await;
    let alice = ("alice", forge.alice.as_str());
    let bob = ("bob", forge.bob.as_str());

    let made = lock(&forge, "closed", "assets/model.bin", alice).await;
    assert_eq!(made.status, 201);
    let id = made.json["lock"]["id"].as_str().unwrap().to_owned();
    assert_eq!(made.json["lock"]["path"], "assets/model.bin");
    assert_eq!(made.json["lock"]["owner"]["name"], "alice");
    assert!(made.json["lock"]["locked_at"].as_str().unwrap().ends_with('Z'));

    // The path is taken: the existing lock comes back with 409.
    let again = lock(&forge, "closed", "assets/model.bin", bob).await;
    assert_eq!(again.status, 409);
    assert_eq!(again.json["lock"]["id"], id.as_str());
    // Bad paths.
    for bad in ["", "/abs", "a/../b", "a//b", "a/"] {
        assert_eq!(lock(&forge, "closed", bad, alice).await.status, 422, "{bad:?}");
    }
    assert_eq!(lock(&forge, "closed", "other.bin", bob).await.status, 201);

    // List, filtered and paged.
    let all = forge
        .request(
            reqwest::Method::GET,
            "/alice/closed.git/info/lfs/locks",
            Some(bob),
            None,
        )
        .await;
    assert_eq!(all.json["locks"].as_array().unwrap().len(), 2);
    let one = forge
        .request(
            reqwest::Method::GET,
            "/alice/closed.git/info/lfs/locks?path=other.bin",
            Some(bob),
            None,
        )
        .await;
    assert_eq!(one.json["locks"][0]["owner"]["name"], "bob");
    let paged = forge
        .request(
            reqwest::Method::GET,
            "/alice/closed.git/info/lfs/locks?limit=1",
            Some(bob),
            None,
        )
        .await;
    assert_eq!(paged.json["locks"].as_array().unwrap().len(), 1);
    let cursor = paged.json["next_cursor"].as_str().unwrap();
    let rest = forge
        .request(
            reqwest::Method::GET,
            &format!("/alice/closed.git/info/lfs/locks?limit=1&cursor={cursor}"),
            Some(bob),
            None,
        )
        .await;
    assert_eq!(rest.json["locks"][0]["path"], "other.bin");
    assert_eq!(rest.json.get("next_cursor"), None);

    // Verify tells ours from theirs.
    let verify = forge
        .request(
            reqwest::Method::POST,
            "/alice/closed.git/info/lfs/locks/verify",
            Some(bob),
            Some(json!({})),
        )
        .await;
    assert_eq!(verify.json["ours"][0]["path"], "other.bin");
    assert_eq!(verify.json["theirs"][0]["path"], "assets/model.bin");

    // Only the holder unlocks, unless forced by someone who administers the repository.
    assert_eq!(unlock(&forge, bob, &id, false).await.status, 403);
    assert_eq!(
        unlock(&forge, bob, &id, true).await.status,
        403,
        "a collaborator with write may not force"
    );
    let done = unlock(&forge, alice, &id, false).await;
    assert_eq!(done.status, 200);
    assert_eq!(done.json["lock"]["path"], "assets/model.bin");
    assert_eq!(unlock(&forge, alice, &id, false).await.status, 404);
    let other = forge
        .request(
            reqwest::Method::GET,
            "/alice/closed.git/info/lfs/locks?path=other.bin",
            Some(bob),
            None,
        )
        .await
        .json["locks"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        unlock(&forge, alice, &other, true).await.status,
        200,
        "the owner may force"
    );

    // Anonymous users and read-only tokens do not lock.
    assert_eq!(
        forge
            .request(
                reqwest::Method::POST,
                "/alice/open.git/info/lfs/locks",
                None,
                Some(json!({ "path": "x" }))
            )
            .await
            .status,
        401
    );
    assert_eq!(
        lock(&forge, "closed", "x", ("alice", forge.reader.as_str()))
            .await
            .status,
        403
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_push_that_changes_a_locked_path_is_refused() {
    let Some(git) = cove_test::GitClient::find() else {
        return;
    };
    let forge = forge(|_| {}).await;
    collaborate(&forge, "closed", "bob", cove_core::repos::Role::Write).await;
    let url = |user: &str, secret: &str| {
        forge
            .url("/alice/closed.git")
            .replacen("http://", &format!("http://{user}:{secret}@"), 1)
    };
    let work = git.env().work_dir();
    let local = work.join("local");
    git.run(&work, ["init", "-q", "-b", "main", local.to_str().unwrap()]);
    let commit = |dir: &std::path::Path, file: &str, text: &str| {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        git.run(dir, ["add", "-A"]);
        git.run(dir, ["commit", "-q", "-m", text.trim()]);
    };
    commit(&local, "assets/model.bin", "v1\n");
    commit(&local, "readme.txt", "hello\n");
    git.run(&local, ["push", "-q", &url("alice", &forge.alice), "main"]);

    // Alice locks the model; bob clones.
    let alice = ("alice", forge.alice.as_str());
    assert_eq!(
        lock(&forge, "closed", "assets/model.bin", alice).await.status,
        201
    );
    let bobs = work.join("bobs");
    git.run(
        &work,
        ["clone", "-q", &url("bob", &forge.bob), bobs.to_str().unwrap()],
    );

    // Bob may change other files, not the locked one, whatever the commit it hides in.
    commit(&bobs, "readme.txt", "bob edit\n");
    git.run(&bobs, ["push", "-q", "origin", "main"]);
    commit(&bobs, "assets/model.bin", "bob's model\n");
    commit(&bobs, "other.txt", "later\n");
    let refused = git.output(&bobs, ["push", "origin", "main"]);
    assert!(!refused.success(), "the push must be refused");
    assert!(
        refused.stderr().contains("assets/model.bin is locked by alice"),
        "{}",
        refused.stderr()
    );
    // A new branch with the same commits is refused as well; deleting is not looked at.
    assert!(!git.output(&bobs, ["push", "origin", "main:topic"]).success());

    // The holder pushes the file.
    git.run(&local, ["pull", "-q", &url("alice", &forge.alice), "main"]);
    commit(&local, "assets/model.bin", "v2\n");
    git.run(&local, ["push", "-q", &url("alice", &forge.alice), "main"]);

    // Bob starts again from the current state: still locked, then free.
    git.run(&bobs, ["fetch", "-q", "origin"]);
    git.run(&bobs, ["reset", "-q", "--hard", "origin/main"]);
    commit(&bobs, "assets/model.bin", "bob v3\n");
    assert!(!git.output(&bobs, ["push", "origin", "main"]).success());
    let id = forge
        .request(
            reqwest::Method::GET,
            "/alice/closed.git/info/lfs/locks",
            Some(alice),
            None,
        )
        .await
        .json["locks"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    forge
        .request(
            reqwest::Method::POST,
            &format!("/alice/closed.git/info/lfs/locks/{id}/unlock"),
            Some(alice),
            Some(json!({})),
        )
        .await;
    git.run(&bobs, ["push", "-q", "origin", "main"]);
}

/// The server with its objects in an S3 bucket (opt-in: `COVE_TEST_S3_URL`, see `scripts/test-s3.sh`):
/// an upload lands in the bucket, a download is streamed by the server, and with
/// `storage.s3_presign_downloads` it is a redirect to a pre-signed URL that serves the same bytes.
#[tokio::test]
async fn objects_live_in_the_bucket_and_downloads_can_be_presigned() {
    let Ok(url) = std::env::var("COVE_TEST_S3_URL") else {
        return;
    };
    let mut config = cove_s3::S3Config::new(
        url.clone(),
        "us-east-1",
        "cove-test",
        "covetest",
        "covetest-secret",
    );
    let prefix = format!("lfs-http-{}/", oid_of(url.as_bytes()).get(..8).unwrap());
    config.prefix = prefix.clone();
    cove_s3::S3Client::new(config.clone())
        .unwrap()
        .ensure_bucket()
        .await
        .unwrap();

    for presign in [false, true] {
        let forge = forge(|settings| {
            settings.storage.backend = ferabido_cove::config::StorageBackend::S3;
            settings.storage.s3_endpoint = url.clone();
            settings.storage.s3_bucket = "cove-test".into();
            settings.storage.s3_prefix = prefix.clone();
            settings.storage.s3_access_key = "covetest".into();
            settings.storage.s3_secret_key = Some("covetest-secret".into());
            settings.storage.s3_presign_downloads = presign;
        })
        .await;
        let content = format!("bucket content {presign}\n").repeat(500).into_bytes();
        let oid = oid_of(&content);
        let alice = ("alice", forge.alice.as_str());
        forge.upload("open", &content, alice).await;

        // The object is in the bucket and nowhere in the data directory.
        let client = cove_s3::S3Client::new(config.clone()).unwrap();
        let head = client.head(&format!("{}/{oid}", &oid[..2])).await.unwrap();
        assert_eq!(head.map(|h| h.size), Some(content.len() as u64));

        let reply = forge
            .batch("open", "download", &[(&oid, content.len())], Some(alice))
            .await;
        let download = &reply.json["objects"][0]["actions"]["download"];
        let server = forge.server.client();
        let mut get = server.reqwest().get(download["href"].as_str().unwrap());
        for (name, value) in download["header"].as_object().unwrap() {
            get = get.header(name, value.as_str().unwrap());
        }
        let response = server.send(get).await;
        if presign {
            assert_eq!(response.status(), 302);
            let location = response.location().expect("a location").to_owned();
            assert!(location.contains("X-Amz-Signature="), "{location}");
            let bytes = reqwest::get(&location).await.unwrap().bytes().await.unwrap();
            assert_eq!(&bytes[..], &content[..]);
            // A request with a Range header is served by the server.
            let mut get = server
                .reqwest()
                .get(download["href"].as_str().unwrap())
                .header("range", "bytes=0-9");
            for (name, value) in download["header"].as_object().unwrap() {
                get = get.header(name, value.as_str().unwrap());
            }
            assert_ne!(server.send(get).await.status(), 302);
        } else {
            assert_eq!(response.status(), 200);
            assert_eq!(response.body(), &content[..]);
        }
        client.delete(&format!("{}/{oid}", &oid[..2])).await.unwrap();
    }
}
