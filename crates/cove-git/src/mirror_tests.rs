//! Import, pull and push through the library's connector (E02.14 as used by E18): the "SSH server" is the
//! library's own upload-pack and receive-pack on threads of this process, behind an in-memory pipe, so the
//! tests need neither a network nor a program.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::fork::pipe;
use crate::mirror::{Remote, SshAccess, SshDialer, SshKeyPair, SshRequest, SshStreams};
use crate::{ExecutorOptions, GitError, GitExecutor, InitRepository, ObjectFormat, RepoStorage};

const LONG: Duration = Duration::from_secs(60);

/// Serves the repository at `root/<path in the command>` and records what it was asked.
struct PipeServer {
    root: PathBuf,
    seen: Mutex<Vec<(String, String)>>,
}

impl SshDialer for PipeServer {
    fn generate_key(&self, _comment: &str) -> Result<SshKeyPair, String> {
        Err("not needed".to_owned())
    }

    fn dial(&self, request: &SshRequest) -> io::Result<SshStreams> {
        let command = request.command.clone();
        self.seen
            .lock()
            .unwrap()
            .push((request.host.clone(), command.clone()));
        *request.seen_host_key.lock().unwrap() = Some("SHA256:test".to_owned());
        let path = command
            .split('\'')
            .nth(1)
            .ok_or_else(|| io::Error::other("no path"))?
            .trim_start_matches('/')
            .to_owned();
        let repo = ferabido::OpenOptions::isolated()
            .open(self.root.join(path))
            .map_err(io::Error::other)?;
        let upload = command.starts_with("git-upload-pack");
        let protocol = ferabido::serve::Protocol::from_git_protocol(request.git_protocol.as_deref());
        let (client_in, server_out) = pipe();
        let (server_in, client_out) = pipe();
        std::thread::spawn(move || {
            let cancel = ferabido::Cancel::new();
            if upload {
                let mut options = ferabido::serve::UploadPackOptions::default();
                options.protocol = protocol;
                let _ = ferabido::serve::upload_pack(&repo, &options, server_in, server_out, &cancel);
            } else {
                let mut options = ferabido::serve::ReceivePackOptions::default();
                options.protocol = protocol;
                let _ = ferabido::serve::receive_pack(
                    &repo,
                    &options,
                    &ferabido::serve::AcceptAll,
                    server_in,
                    server_out,
                    &cancel,
                );
            }
        });
        Ok(SshStreams {
            reader: Box::new(client_in),
            writer: Box::new(client_out),
        })
    }
}

fn storage(dir: &Path) -> RepoStorage {
    RepoStorage::new(
        GitExecutor::new(ExecutorOptions::new()),
        dir.join("repos"),
        dir.join("trash"),
    )
}

fn me(i: i64) -> ferabido::Signature {
    ferabido::Signature::new("Cove Test", "test@cove.invalid").with_time(ferabido::Time {
        seconds: 1_767_225_600 + i,
        offset_minutes: 0,
    })
}

fn commit(path: &Path, branch: &str, file: &str, at: i64) -> String {
    let repo = ferabido::OpenOptions::isolated().open(path).unwrap();
    let blob = repo.write_blob(format!("content {at}").as_bytes()).unwrap();
    let full = format!("refs/heads/{branch}");
    let parent = repo.find_reference(&full).unwrap().and_then(|r| r.id);
    let base = parent.map(|p| repo.find_commit(&p).unwrap().tree);
    let mut editor = repo.tree_editor(base.as_ref()).unwrap();
    editor.set(file, ferabido::EntryMode::BLOB, blob).unwrap();
    let tree = editor.write().unwrap();
    let commit = repo
        .commit_tree(ferabido::NewCommit::new(tree, me(at), me(at), format!("commit {at}\n")).parents(parent))
        .unwrap();
    repo.transaction()
        .update(&full, commit, ferabido::Expected::Any)
        .commit()
        .unwrap();
    commit.to_hex()
}

async fn init(storage: &RepoStorage, id: i64) {
    storage
        .init(
            id,
            InitRepository {
                object_format: ObjectFormat::Sha1,
                default_branch: "main".to_owned(),
            },
            LONG,
        )
        .await
        .unwrap();
}

fn remote(server: &Arc<PipeServer>, path: &str) -> Remote {
    Remote {
        url: format!("ssh://git@upstream.invalid/{path}"),
        auth: None,
        ssh: Some(SshAccess {
            dialer: server.clone(),
            private_key: "unused".to_owned(),
            host_key: None,
            seen_host_key: Arc::default(),
        }),
    }
}

fn tip(path: &Path, branch: &str) -> Option<String> {
    let repo = ferabido::OpenOptions::isolated().open(path).unwrap();
    repo.find_reference(format!("refs/heads/{branch}"))
        .unwrap()
        .and_then(|r| r.id)
        .map(|id| id.to_hex())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn import_pull_and_push_run_over_a_connector_backed_by_a_pipe() {
    let dir = tempfile::tempdir().unwrap();
    let s = storage(dir.path());
    // The "remote" is repository 1; the server resolves paths below the repos directory.
    init(&s, 1).await;
    let upstream = s.path(1.into());
    let server = Arc::new(PipeServer {
        root: PathBuf::from("/"),
        seen: Mutex::default(),
    });
    let url_path = upstream.to_string_lossy().trim_start_matches('/').to_owned();
    let main1 = commit(&upstream, "main", "a.txt", 1);
    commit(&upstream, "side", "b.txt", 2);
    let r = remote(&server, &url_path);

    // Import: a repository of its own with the branches and the default branch.
    let found = s.import_remote("imp1", r.clone(), None, LONG).await.unwrap();
    assert_eq!(found.default_branch.as_deref(), Some("main"));
    assert!(!found.empty);
    s.install_import("imp1", 2, LONG).await.unwrap();
    assert!(!s.staging_exists("imp1"));
    assert_eq!(tip(&s.path(2.into()), "main"), Some(main1.clone()));
    assert!(tip(&s.path(2.into()), "side").is_some());

    // Pull: a new commit, a deleted branch and a forced (rewritten) branch.
    let main2 = commit(&upstream, "main", "a.txt", 3);
    ferabido::OpenOptions::isolated()
        .open(&upstream)
        .unwrap()
        .transaction()
        .delete("refs/heads/side", ferabido::Expected::Any)
        .commit()
        .unwrap();
    let pulled = s.pull_remote(2, r.clone(), None, LONG).await.unwrap();
    assert_eq!(tip(&s.path(2.into()), "main"), Some(main2.clone()));
    assert_eq!(tip(&s.path(2.into()), "side"), None);
    assert!(
        pulled
            .changes
            .iter()
            .any(|c| c.name == "refs/heads/main" && c.new.as_ref().map(|n| n.to_hex()) == Some(main2.clone()))
    );
    assert!(
        pulled
            .changes
            .iter()
            .any(|c| c.name == "refs/heads/side" && c.new.is_none())
    );
    // Rewritten history: main moves to a commit that is not a descendant.
    let forced = {
        let repo = ferabido::OpenOptions::isolated().open(&upstream).unwrap();
        let old = repo
            .find_reference("refs/heads/main")
            .unwrap()
            .unwrap()
            .id
            .unwrap();
        let base = repo.find_commit(&old).unwrap();
        let _ = base;
        let blob = repo.write_blob(b"rewritten").unwrap();
        let mut editor = repo.tree_editor(None).unwrap();
        editor.set("z.txt", ferabido::EntryMode::BLOB, blob).unwrap();
        let tree = editor.write().unwrap();
        let c = repo
            .commit_tree(ferabido::NewCommit::new(
                tree,
                me(9),
                me(9),
                "rewritten\n".to_owned(),
            ))
            .unwrap();
        repo.transaction()
            .update("refs/heads/main", c, ferabido::Expected::Any)
            .commit()
            .unwrap();
        c.to_hex()
    };
    s.pull_remote(2, r.clone(), None, LONG).await.unwrap();
    assert_eq!(tip(&s.path(2.into()), "main"), Some(forced.clone()));

    // Push: a second repository receives everything through the connector.
    init(&s, 3).await;
    let target_path = s
        .path(3.into())
        .to_string_lossy()
        .trim_start_matches('/')
        .to_owned();
    let to = remote(&server, &target_path);
    let pushed = s.push_remote(2, to.clone(), LONG).await.unwrap();
    assert!(pushed.updated >= 1);
    assert_eq!(tip(&s.path(3.into()), "main"), Some(forced));
    let again = s.push_remote(2, to, LONG).await.unwrap();
    assert_eq!(again.updated, 0);
    let seen = server.seen.lock().unwrap();
    assert!(seen.iter().any(|(_, c)| c.starts_with("git-receive-pack")));
    assert!(seen.iter().all(|(host, _)| host == "upstream.invalid"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ssh_without_a_dialer_and_other_schemes_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let s = storage(dir.path());
    for url in ["ssh://git@example.org/x.git", "git@example.org:x.git"] {
        let err = s
            .import_remote(
                "x1",
                Remote {
                    url: url.to_owned(),
                    auth: None,
                    ssh: None,
                },
                None,
                LONG,
            )
            .await
            .unwrap_err();
        assert!(
            matches!(&err, GitError::Remote { kind: crate::RemoteFailure::Unsupported, detail } if detail.contains("ssh remotes are not supported")),
            "{err}"
        );
    }
    for url in ["file:///tmp/x", "/tmp/x", "git://example.org/x.git"] {
        let err = s
            .import_remote(
                "x2",
                Remote {
                    url: url.to_owned(),
                    auth: None,
                    ssh: None,
                },
                None,
                LONG,
            )
            .await
            .unwrap_err();
        assert!(
            matches!(&err, GitError::Remote { kind: crate::RemoteFailure::Unsupported, detail } if detail.contains("only http")),
            "{err}"
        );
    }
    assert!(!s.staging_exists("x1"));
}
