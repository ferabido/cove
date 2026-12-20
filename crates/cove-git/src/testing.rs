//! Test support (feature `test-support`): a library call that only ends through its [`ferabido::Cancel`]
//! token, so tests of the interfaces can prove that cancelling a request or reaching its deadline stops
//! the library work under it. Never part of a production build.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::executor::Deadline;
use crate::{GitError, RepoStorage};

/// What a [`RepoStorage::wait_for_cancel`] call saw, shared with the test that started it.
#[derive(Clone, Debug, Default)]
pub struct CancelProbe {
    inner: Arc<ProbeState>,
}

#[derive(Debug, Default)]
struct ProbeState {
    started: AtomicBool,
    cancelled: AtomicBool,
}

impl CancelProbe {
    /// A probe that has seen nothing yet.
    #[must_use]
    pub fn new() -> CancelProbe {
        CancelProbe::default()
    }

    /// Whether the library call has started on the blocking pool.
    #[must_use]
    pub fn started(&self) -> bool {
        self.inner.started.load(Ordering::SeqCst)
    }

    /// Whether the library call ended because its `Cancel` token fired.
    #[must_use]
    pub fn cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
    }
}

impl RepoStorage {
    /// A library call on the executor that waits until its `Cancel` token fires (the deadline passed or
    /// the caller dropped the future), then records that in `probe` and ends with
    /// [`GitError::Cancelled`] (the executor reports [`GitError::DeadlineExceeded`] when the deadline
    /// fired it).
    ///
    /// # Errors
    /// Always: [`GitError::DeadlineExceeded`], [`GitError::Cancelled`] or [`GitError::Closed`].
    pub async fn wait_for_cancel(
        &self,
        deadline: impl Into<Deadline>,
        probe: CancelProbe,
    ) -> Result<(), GitError> {
        self.executor()
            .run("wait_for_cancel", deadline, move |cancel| {
                probe.inner.started.store(true, Ordering::SeqCst);
                while !cancel.is_cancelled() {
                    std::thread::sleep(Duration::from_millis(2));
                }
                probe.inner.cancelled.store(true, Ordering::SeqCst);
                Err(GitError::Cancelled)
            })
            .await
    }
}

impl RepoStorage {
    /// Writes a commit into repository `id` without a work tree: `changes` are applied to the tree of
    /// `parent` (`None`: the empty tree) as `(path, Some(content))` for a file written and
    /// `(path, None)` for one removed; the commit has the author time `seconds`. No reference moves.
    /// Returns the commit id (hex).
    ///
    /// # Errors
    /// [`GitError::NotFound`], [`GitError::DeadlineExceeded`], [`GitError::Closed`], [`GitError::Library`].
    pub async fn test_commit(
        &self,
        id: impl Into<crate::RepoKey>,
        parent: Option<&str>,
        changes: &[(&str, Option<&str>)],
        seconds: i64,
        message: &str,
    ) -> Result<String, GitError> {
        let key = id.into();
        let parent = parent.map(str::to_owned);
        let changes: Vec<(String, Option<String>)> = changes
            .iter()
            .map(|(path, content)| ((*path).to_owned(), content.map(str::to_owned)))
            .collect();
        let message = message.to_owned();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "test_commit",
                Duration::from_secs(60),
                move |repo, _cancel| {
                    let parent = match &parent {
                        Some(hex) => Some(
                            ferabido::ObjectId::from_hex_any(hex.as_bytes())
                                .map_err(|e| GitError::Library(e.to_string()))?,
                        ),
                        None => None,
                    };
                    let base = match &parent {
                        Some(p) => Some(repo.find_commit(p)?.tree),
                        None => None,
                    };
                    let mut editor = repo.tree_editor(base.as_ref())?;
                    for (path, content) in &changes {
                        match content {
                            Some(content) => {
                                let blob = repo.write_blob(content.as_bytes())?;
                                editor.set(path, ferabido::EntryMode::BLOB, blob)?;
                            }
                            None => {
                                editor.remove(path)?;
                            }
                        }
                    }
                    let tree = editor.write()?;
                    let who =
                        ferabido::Signature::new("Test", "test@example.com").with_time(ferabido::Time {
                            seconds,
                            offset_minutes: 0,
                        });
                    let mut commit = ferabido::NewCommit::new(tree, who.clone(), who, message);
                    if let Some(parent) = parent {
                        commit = commit.parent(parent);
                    }
                    Ok(repo.commit_tree(commit)?.to_hex())
                },
            )
            .await
    }
}
