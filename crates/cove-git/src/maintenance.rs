//! Repository maintenance through the library (E14.9): garbage collection, the commit-graph, an integrity
//! check, the size of the object storage and the list of repository directories on disk.
//!
//! Every operation runs on the executor (bounded pool, deadline, cancellation) and takes one repository
//! at a time. `gc` keeps unreachable objects younger than the prune date (two weeks by default), so an
//! object a concurrent push has written but not yet referenced is never removed; a push is therefore not
//! blocked and loses nothing.

use std::path::Path;

use crate::{Deadline, GitError, RepoKey, RepoStorage};

/// What a maintenance run of one repository does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaintenanceTask {
    /// `gc`: pack references and objects, drop old unreachable objects, expire reflogs, write the
    /// commit-graph.
    Gc,
    /// Write the commit-graph only.
    CommitGraph,
}

/// What a maintenance run did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MaintenanceReport {
    /// Whether the task ran (a `gc` that finds another gc running does not).
    pub ran: bool,
    /// Packs written.
    pub packs_written: u64,
    /// Packs deleted.
    pub packs_deleted: u64,
    /// Commits in the commit-graph written (0: none).
    pub commit_graph_commits: u32,
    /// Bytes of the object storage after the run.
    pub size_bytes: u64,
}

/// When a push leaves a repository worth packing (E24.9). A push of fewer objects than
/// `receive.unpackLimit` is stored loose, one file per object; every later read and every clone then
/// pays for them, and `gc` runs only weekly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutoPackLimits {
    /// Loose objects above which they are packed (`git repack -d -l`).
    pub loose: u64,
    /// Packs above which everything is repacked into one (`git repack -a -d -l`).
    pub packs: u64,
}

impl Default for AutoPackLimits {
    fn default() -> Self {
        AutoPackLimits {
            loose: 100,
            packs: 20,
        }
    }
}

/// What [`RepoStorage::auto_pack`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AutoPackReport {
    /// Loose objects found.
    pub loose_before: u64,
    /// Packs found.
    pub packs_before: u64,
    /// Whether the loose objects were packed.
    pub packed: bool,
    /// Whether all packs were combined into one.
    pub consolidated: bool,
    /// Loose objects left.
    pub loose_after: u64,
    /// Packs left.
    pub packs_after: u64,
    /// Bytes of the object storage after the run.
    pub size_bytes: u64,
}

/// The result of an integrity check of one repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IntegrityReport {
    /// Objects checked.
    pub objects: u64,
    /// Findings at the error level.
    pub errors: u64,
    /// Findings at the warning level.
    pub warnings: u64,
    /// Whether nothing is wrong.
    pub ok: bool,
}

/// A repository directory found on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskRepository {
    /// The repository id from the directory name.
    pub id: i64,
    /// Bytes of its files (all files below the directory).
    pub bytes: u64,
}

impl RepoStorage {
    /// Runs `task` on repository `id`.
    ///
    /// # Errors
    /// [`GitError::NotFound`], [`GitError::DeadlineExceeded`], [`GitError::Cancelled`],
    /// [`GitError::Closed`], [`GitError::Library`].
    pub async fn maintain(
        &self,
        id: impl Into<RepoKey>,
        task: MaintenanceTask,
        deadline: impl Into<Deadline>,
    ) -> Result<MaintenanceReport, GitError> {
        let key = id.into();
        self.executor()
            .with_repo(key, self.path(key), "maintain", deadline, move |repo, cancel| {
                let mut report = MaintenanceReport::default();
                match task {
                    MaintenanceTask::Gc => {
                        let done = repo.gc(&ferabido::GcOptions::new().cancel(cancel.clone()))?;
                        report.ran = done.ran;
                        report.packs_written = done.repack.packs.len() as u64;
                        report.packs_deleted = done.repack.deleted_packs;
                        report.commit_graph_commits = done.commit_graph.commits;
                    }
                    MaintenanceTask::CommitGraph => {
                        let done = repo.commit_graph_write(
                            &ferabido::CommitGraphOptions::new().cancel(cancel.clone()),
                        )?;
                        report.ran = true;
                        report.commit_graph_commits = done.commits;
                    }
                }
                let counts = repo.count_objects()?;
                report.size_bytes = counts.loose_size.saturating_add(counts.pack_size);
                Ok(report)
            })
            .await
    }

    /// Packs the loose objects of repository `id` when there are more than `limits.loose`, and combines
    /// the packs into one when there are more than `limits.packs`. Objects written by a concurrent push
    /// are packed or left alone, never lost: only reachable loose objects go into the pack, and unreachable
    /// ones are not deleted (that is `gc`'s job, with its prune date).
    ///
    /// # Errors
    /// As [`RepoStorage::maintain`].
    pub async fn auto_pack(
        &self,
        id: impl Into<RepoKey>,
        limits: AutoPackLimits,
        deadline: impl Into<Deadline>,
    ) -> Result<AutoPackReport, GitError> {
        let key = id.into();
        self.executor()
            .with_repo(key, self.path(key), "auto_pack", deadline, move |repo, cancel| {
                let before = repo.count_objects()?;
                let mut report = AutoPackReport {
                    loose_before: before.loose,
                    packs_before: before.packs,
                    ..AutoPackReport::default()
                };
                if limits.packs > 0 && before.packs > limits.packs {
                    repo.repack(
                        &ferabido::RepackOptions::new()
                            .all(true)
                            .delete(true)
                            .local(true)
                            .cancel(cancel.clone()),
                    )?;
                    report.consolidated = true;
                    report.packed = true;
                } else if before.loose > limits.loose {
                    repo.repack(
                        &ferabido::RepackOptions::new()
                            .delete(true)
                            .local(true)
                            .cancel(cancel.clone()),
                    )?;
                    report.packed = true;
                }
                let after = repo.count_objects()?;
                report.loose_after = after.loose;
                report.packs_after = after.packs;
                report.size_bytes = after.loose_size.saturating_add(after.pack_size);
                Ok(report)
            })
            .await
    }

    /// Checks every object and the connectivity of repository `id` (`fsck`).
    ///
    /// # Errors
    /// As [`RepoStorage::maintain`].
    pub async fn check_integrity(
        &self,
        id: impl Into<RepoKey>,
        deadline: impl Into<Deadline>,
    ) -> Result<IntegrityReport, GitError> {
        let key = id.into();
        self.executor()
            .with_repo(key, self.path(key), "fsck", deadline, move |repo, cancel| {
                let report = repo.fsck(&ferabido::FsckOptions::new().cancel(cancel.clone()))?;
                Ok(IntegrityReport {
                    objects: report.objects,
                    errors: report.errors,
                    warnings: report.warnings,
                    ok: report.is_ok(),
                })
            })
            .await
    }

    /// Bytes of the object storage of repository `id` (loose objects and packs).
    ///
    /// # Errors
    /// As [`RepoStorage::maintain`].
    pub async fn object_storage_size(
        &self,
        id: impl Into<RepoKey>,
        deadline: impl Into<Deadline>,
    ) -> Result<u64, GitError> {
        Ok(self.facts(id, deadline).await?.size_bytes)
    }

    /// The repository directories below `repos/` (`<shard>/<id>.git`), by id, with the bytes they take.
    /// Entries that do not follow the layout are skipped.
    ///
    /// # Errors
    /// [`GitError::Library`] when `repos/` cannot be read, [`GitError::DeadlineExceeded`],
    /// [`GitError::Closed`].
    pub async fn list_disk_repositories(
        &self,
        deadline: impl Into<Deadline>,
    ) -> Result<Vec<DiskRepository>, GitError> {
        let repos_dir = self.repos_dir().to_owned();
        self.executor()
            .run("list_disk_repositories", deadline, move |cancel| {
                let mut found = Vec::new();
                let shards = match std::fs::read_dir(&repos_dir) {
                    Ok(shards) => shards,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(found),
                    Err(e) => {
                        return Err(GitError::Library(format!(
                            "cannot read {}: {e}",
                            repos_dir.display()
                        )));
                    }
                };
                for shard in shards.flatten() {
                    if cancel.is_cancelled() {
                        return Err(GitError::Cancelled);
                    }
                    let Ok(entries) = std::fs::read_dir(shard.path()) else {
                        continue;
                    };
                    for entry in entries.flatten() {
                        let name = entry.file_name();
                        let Some(id) = name
                            .to_str()
                            .and_then(|n| n.strip_suffix(".git"))
                            .and_then(|n| n.parse::<i64>().ok())
                        else {
                            continue;
                        };
                        found.push(DiskRepository {
                            id,
                            bytes: directory_bytes(&entry.path()),
                        });
                    }
                }
                found.sort_by_key(|r| r.id);
                Ok(found)
            })
            .await
    }
}

/// The sum of the sizes of all files below `dir` (symbolic links are not followed).
fn directory_bytes(dir: &Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![dir.to_owned()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                total += meta.len();
            }
        }
    }
    total
}
