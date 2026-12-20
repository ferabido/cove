//! Backup and restore (E14.4): a consistent snapshot of a running instance in one `.tar.gz` file, and the
//! rebuild of a data directory from it.
//!
//! **What is in the archive** (paths relative to the data directory unless noted):
//!
//! | Entry | Content |
//! |---|---|
//! | `MANIFEST.json` | format version, creation time, program version, schema version, counts |
//! | `database/ferabido-cove.db` | a snapshot of the database (`VACUUM INTO`, one committed state) |
//! | `VERSION`, `secret.key` | the layout stamp and the instance secret |
//! | `ssh/` | the SSH host keys |
//! | `attachments/` | content-addressed files |
//! | `repos/`, `pools/` | the bare repositories |
//!
//! Not saved: `cache/` (derived), `trash/` (deleted repositories), `backups/` (the copies made before a
//! migration and earlier backups), `lock` and `control.sock` (runtime).
//!
//! **Order, and why it keeps references consistent.** The database snapshot comes first; the repositories
//! follow. A repository created or pushed to after the snapshot is then in the archive, but not (or less
//! far) in the database: `doctor` reports the first as an orphan directory and the second is only more
//! recent data. The other order would leave database rows without a repository. Inside a repository the
//! references (`HEAD`, `packed-refs`, `refs/`) are read before the objects: a push writes its objects
//! before it moves a reference, so every reference in the archive finds its objects. Garbage collection and
//! backups exclude each other (`Ctx::operations_gate`), so no pack disappears while it is read. Pushes
//! are never blocked.
//!
//! **Restore** ([`restore_archive`]) works on a stopped instance and only into a directory that does not
//! exist or is empty. It refuses entries that would leave the directory, unknown top-level names, a
//! format or schema newer than this binary knows, and writes the database last, so a restore that stops
//! half way leaves no database and the directory is refused as foreign next time. Run `ferabido-cove doctor`
//! afterwards.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde::{Deserialize, Serialize};

use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::instance::administer;
use crate::security_log::{NewEntry, kinds};
use crate::{Access, Timestamp};

/// The version of the archive format this binary writes and reads.
pub const FORMAT_VERSION: u32 = 1;

const MANIFEST: &str = "MANIFEST.json";
const DATABASE: &str = "database/ferabido-cove.db";
const DATABASE_FILE: &str = "ferabido-cove.db";
/// The top-level names of the data directory that are saved.
const SAVED_FILES: [&str; 2] = ["VERSION", "secret.key"];
const SAVED_DIRS: [&str; 4] = ["ssh", "attachments", "repos", "pools"];
/// The directories restore creates besides the saved ones.
const EMPTY_DIRS: [&str; 3] = ["cache", "backups", "trash"];

/// The manifest at the start of every archive.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// [`FORMAT_VERSION`].
    pub format: u32,
    /// The program version that wrote the archive.
    pub program_version: String,
    /// When the snapshot was taken (Unix milliseconds, UTC).
    pub created_at_ms: i64,
    /// The newest migration of the database snapshot.
    pub schema_version: i64,
    /// Repository directories in the archive.
    pub repositories: u64,
}

/// What a backup wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupOutcome {
    /// The archive file.
    pub path: PathBuf,
    /// Its size in bytes.
    pub bytes: u64,
    /// Repository directories saved.
    pub repositories: u64,
    /// Files saved, all together.
    pub files: u64,
    /// Files that vanished while they were read (a push or a cleanup removed them) and were skipped.
    pub skipped: u64,
    /// The newest migration of the saved database.
    pub schema_version: i64,
}

/// Where a backup is written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackupTarget {
    /// `<data directory>/backups/ferabido-cove-backup-<time>.tar.gz`.
    Default,
    /// This file, which must not exist yet.
    File(PathBuf),
}

/// Takes a backup of the running instance (administrators and `System`; a token needs `write:admin`).
///
/// A remote caller (an MCP tool) uses [`BackupTarget::Default`] only: the services never let a request
/// choose where the server writes.
///
/// Errors: `Unauthenticated`, `Forbidden`, `Conflict` (`already_exists`: the file exists), `Internal`.
pub async fn create_backup(ctx: &Ctx, actor: &Actor, target: BackupTarget) -> Result<BackupOutcome, Error> {
    administer(actor, Access::Write)?;
    let data_dir = ctx.data_dir();
    let out = match target {
        BackupTarget::File(path) => path,
        BackupTarget::Default => data_dir.join("backups").join(format!(
            "ferabido-cove-backup-{}.tar.gz",
            Timestamp::now().to_compact_string()
        )),
    };
    if out.exists() {
        return Err(Error::Conflict {
            code: crate::codes::ALREADY_EXISTS,
        });
    }
    // Exclude garbage collection for the whole copy.
    let _gate = ctx.operations_gate().lock().await;
    let internal = |what: &str, error: &dyn std::fmt::Display| {
        tracing::error!(%error, "backup: {what}");
        Error::Internal
    };
    if let Some(parent) = out.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| internal("cannot create the directory", &e))?;
    }
    let snapshot = data_dir
        .join("cache")
        .join(format!("backup-{}.db", Timestamp::now().to_compact_string()));
    if let Some(parent) = snapshot.parent() {
        fs::create_dir_all(parent).map_err(|e| internal("cannot create cache/", &e))?;
    }
    ctx.store()
        .snapshot_to(&snapshot)
        .await
        .map_err(|e| internal("cannot snapshot the database", &e))?;
    let schema_version = ctx.store().migration_report().schema_version;
    let created = ctx.now();
    let (src, dst, snap) = (data_dir.clone(), out.clone(), snapshot.clone());
    let written = tokio::task::spawn_blocking(move || {
        let result = write_archive(&src, &snap, &dst, created, schema_version);
        let _ = fs::remove_file(&snap);
        if result.is_err() {
            let _ = fs::remove_file(&dst);
        }
        result
    })
    .await
    .map_err(|e| internal("the archive task failed", &e))?
    .map_err(|e| internal("cannot write the archive", &e))?;
    let mut uow = ctx.write(actor).await?;
    uow.audit(
        NewEntry::new(kinds::BACKUP_CREATED)
            .detail("repositories", written.repositories.to_string())
            .detail("bytes", written.bytes.to_string()),
    );
    uow.commit().await?;
    tracing::info!(path = %out.display(), bytes = written.bytes, repositories = written.repositories, "backup written");
    Ok(written)
}

/// Writes the archive. Blocking.
fn write_archive(
    data_dir: &Path,
    snapshot: &Path,
    out: &Path,
    created: Timestamp,
    schema_version: i64,
) -> io::Result<BackupOutcome> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(out)?;
    let mut tar = tar::Builder::new(GzEncoder::new(io::BufWriter::new(file), Compression::fast()));
    tar.follow_symlinks(false);
    let mut stats = Stats::default();

    // The database first.
    append_file(&mut tar, snapshot, DATABASE, &mut stats)?;
    for name in SAVED_FILES {
        append_if_exists(&mut tar, &data_dir.join(name), name, &mut stats)?;
    }
    for name in ["ssh", "attachments", "pools"] {
        append_tree(&mut tar, &data_dir.join(name), name, &mut stats)?;
    }
    // Repositories: references before objects.
    let repos = data_dir.join("repos");
    let mut repositories = 0;
    for shard in sorted_dirs(&repos)? {
        append_dir(&mut tar, &shard, &relative(data_dir, &shard))?;
        for repo in sorted_dirs(&shard)? {
            repositories += 1;
            let rel = relative(data_dir, &repo);
            for name in ["HEAD", "config", "packed-refs"] {
                append_if_exists(&mut tar, &repo.join(name), &format!("{rel}/{name}"), &mut stats)?;
            }
            append_dir(&mut tar, &repo, &rel)?;
            append_tree_except(
                &mut tar,
                &repo,
                &rel,
                &["objects", "HEAD", "config", "packed-refs"],
                &mut stats,
            )?;
            append_tree(
                &mut tar,
                &repo.join("objects"),
                &format!("{rel}/objects"),
                &mut stats,
            )?;
        }
    }
    // The manifest last: its counts are known now. Readers find it by name, not by position.
    let manifest = Manifest {
        format: FORMAT_VERSION,
        program_version: crate::system::VERSION.to_owned(),
        created_at_ms: created.as_unix_millis(),
        schema_version,
        repositories,
    };
    let bytes = serde_json::to_vec_pretty(&manifest).map_err(io::Error::other)?;
    let mut header = tar::Header::new_gnu();
    header.set_size(bytes.len() as u64);
    header.set_mode(0o600);
    header.set_mtime(u64::try_from(created.as_unix_millis() / 1000).unwrap_or(0));
    tar.append_data(&mut header, MANIFEST, bytes.as_slice())?;
    let gz = tar.into_inner()?;
    let mut buffered = gz.finish()?;
    buffered.flush()?;
    let file = buffered.into_inner().map_err(|e| e.into_error())?;
    file.sync_all()?;
    Ok(BackupOutcome {
        path: out.to_owned(),
        bytes: file.metadata()?.len(),
        repositories,
        files: stats.files,
        skipped: stats.skipped,
        schema_version,
    })
}

#[derive(Default)]
struct Stats {
    files: u64,
    skipped: u64,
}

fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// The subdirectories of `dir`, sorted; none when `dir` does not exist.
fn sorted_dirs(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    match fs::read_dir(dir) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    found.push(entry.path());
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    found.sort();
    Ok(found)
}

fn append_if_exists<W: Write>(
    tar: &mut tar::Builder<W>,
    path: &Path,
    name: &str,
    stats: &mut Stats,
) -> io::Result<()> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => append_file(tar, path, name, stats),
        _ => Ok(()),
    }
}

/// Whether a file is a temporary one of a writer in progress.
fn is_scratch(name: &str) -> bool {
    name.starts_with("tmp_") || name.starts_with("incoming-") || name.ends_with(".lock")
}

fn append_file<W: Write>(
    tar: &mut tar::Builder<W>,
    path: &Path,
    name: &str,
    stats: &mut Stats,
) -> io::Result<()> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            stats.skipped += 1;
            return Ok(());
        }
        Err(e) => return Err(e),
    };
    let meta = file.metadata()?;
    let mut header = tar::Header::new_gnu();
    header.set_metadata(&meta);
    // Read exactly what the header promises; a file that grew since is saved up to that size.
    let size = meta.len();
    let mut limited = (&mut file).take(size);
    let mut content = Vec::new();
    if size <= 4 * 1024 * 1024 {
        limited.read_to_end(&mut content)?;
        if content.len() as u64 != size {
            stats.skipped += 1;
            return Ok(());
        }
        tar.append_data(&mut header, name, content.as_slice())?;
    } else {
        tar.append_data(&mut header, name, limited)?;
    }
    stats.files += 1;
    Ok(())
}

/// A directory entry, so that empty directories (`refs/heads` of a new repository) come back too.
fn append_dir<W: Write>(tar: &mut tar::Builder<W>, path: &Path, name: &str) -> io::Result<()> {
    match path.metadata() {
        Ok(meta) => {
            let mut header = tar::Header::new_gnu();
            header.set_metadata(&meta);
            header.set_entry_type(tar::EntryType::Directory);
            header.set_size(0);
            tar.append_data(&mut header, format!("{name}/"), io::empty())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn append_tree<W: Write>(
    tar: &mut tar::Builder<W>,
    dir: &Path,
    name: &str,
    stats: &mut Stats,
) -> io::Result<()> {
    if dir.is_dir() {
        append_dir(tar, dir, name)?;
    }
    append_tree_except(tar, dir, name, &[], stats)
}

/// The files below `dir` in name order as `<name>/...`, without the top-level entries in `skip`;
/// symbolic links and scratch files are left out.
fn append_tree_except<W: Write>(
    tar: &mut tar::Builder<W>,
    dir: &Path,
    name: &str,
    skip: &[&str],
    stats: &mut Stats,
) -> io::Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let mut entries: Vec<_> = entries.collect::<Result<_, _>>()?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let file_name = entry.file_name();
        let Some(file_name) = file_name.to_str() else {
            continue;
        };
        if skip.contains(&file_name) || is_scratch(file_name) {
            continue;
        }
        let Ok(kind) = entry.file_type() else { continue };
        let child = format!("{name}/{file_name}");
        if kind.is_dir() {
            append_dir(tar, &entry.path(), &child)?;
            append_tree_except(tar, &entry.path(), &child, &[], stats)?;
        } else if kind.is_file() {
            append_file(tar, &entry.path(), &child, stats)?;
        }
    }
    Ok(())
}

/// What a restore rebuilt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoreOutcome {
    /// The manifest of the archive.
    pub manifest: Manifest,
    /// Files written.
    pub files: u64,
}

/// Why a restore was refused or failed.
#[derive(Debug, thiserror::Error)]
pub enum RestoreError {
    /// The target directory exists and holds something.
    #[error("{} is not empty; restore only into a new or empty directory", .0.display())]
    NotEmpty(PathBuf),
    /// The archive is not a backup of ferabido-cove, or is damaged.
    #[error("not a valid backup: {0}")]
    Invalid(String),
    /// The archive was written by a newer format.
    #[error("the backup has format {found}, this ferabido-cove reads up to {supported}")]
    TooNew {
        /// The format of the archive.
        found: u32,
        /// The newest format this binary reads.
        supported: u32,
    },
    /// A file system failure.
    #[error("{0}")]
    Io(#[from] io::Error),
}

/// Rebuilds a data directory at `dest` from the archive `file`. `dest` must not exist or be empty. Blocking.
///
/// # Errors
/// [`RestoreError`]; nothing but the files extracted so far is left behind, and without a database the
/// directory is not an instance.
pub fn restore_archive(file: &Path, dest: &Path) -> Result<RestoreOutcome, RestoreError> {
    match fs::read_dir(dest) {
        Ok(mut entries) => {
            if entries.next().is_some() {
                return Err(RestoreError::NotEmpty(dest.to_owned()));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    // First pass: the manifest, so a wrong or too new archive is refused before anything is written.
    let manifest = read_manifest(file)?;
    if manifest.format > FORMAT_VERSION {
        return Err(RestoreError::TooNew {
            found: manifest.format,
            supported: FORMAT_VERSION,
        });
    }
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().recursive(true).mode(0o700).create(dest)?;
    }
    let mut archive = tar::Archive::new(GzDecoder::new(io::BufReader::new(File::open(file)?)));
    let mut files = 0;
    let mut database_seen = false;
    for entry in archive.entries().map_err(invalid)? {
        let mut entry = entry.map_err(invalid)?;
        let name = entry.path().map_err(invalid)?.into_owned();
        let Some(name_text) = name.to_str().map(str::to_owned) else {
            return Err(RestoreError::Invalid("a path is not valid UTF-8".into()));
        };
        if name_text == MANIFEST {
            continue;
        }
        if entry.header().entry_type().is_dir() {
            use std::os::unix::fs::DirBuilderExt;
            let target = safe_target(dest, Path::new(name_text.trim_end_matches('/')))?;
            fs::DirBuilder::new().recursive(true).mode(0o700).create(target)?;
            continue;
        }
        if !entry.header().entry_type().is_file() {
            return Err(RestoreError::Invalid(format!(
                "{name_text}: only files and directories are expected"
            )));
        }
        let target = if name_text == DATABASE {
            database_seen = true;
            // Written under another name first; moved last.
            dest.join(format!("{DATABASE_FILE}.restoring"))
        } else {
            safe_target(dest, &name)?
        };
        if let Some(parent) = target.parent() {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().recursive(true).mode(0o700).create(parent)?;
        }
        let mode = entry.header().mode().unwrap_or(0o600) & 0o777;
        {
            use std::os::unix::fs::OpenOptionsExt;
            let mut out = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(mode)
                .open(&target)?;
            io::copy(&mut entry, &mut out).map_err(invalid)?;
            out.sync_all()?;
        }
        files += 1;
    }
    if !database_seen {
        return Err(RestoreError::Invalid("the archive holds no database".into()));
    }
    for name in EMPTY_DIRS.into_iter().chain(SAVED_DIRS) {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dest.join(name))?;
    }
    fs::rename(
        dest.join(format!("{DATABASE_FILE}.restoring")),
        dest.join(DATABASE_FILE),
    )?;
    Ok(RestoreOutcome { manifest, files })
}

fn invalid(error: io::Error) -> RestoreError {
    RestoreError::Invalid(error.to_string())
}

/// `dest/<name>` for a path inside the archive, refusing everything that is not a saved top-level name or
/// that would leave `dest`.
fn safe_target(dest: &Path, name: &Path) -> Result<PathBuf, RestoreError> {
    let mut parts = Vec::new();
    for component in name.components() {
        match component {
            Component::Normal(part) => parts.push(part),
            _ => {
                return Err(RestoreError::Invalid(format!(
                    "{}: the path leaves the data directory",
                    name.display()
                )));
            }
        }
    }
    let Some(first) = parts.first().and_then(|p| p.to_str()) else {
        return Err(RestoreError::Invalid("an empty path".into()));
    };
    let known = (SAVED_FILES.contains(&first) && parts.len() == 1) || SAVED_DIRS.contains(&first);
    if !known {
        return Err(RestoreError::Invalid(format!(
            "{}: not a part of a data directory",
            name.display()
        )));
    }
    Ok(parts.iter().fold(dest.to_owned(), |path, part| path.join(part)))
}

/// Reads the manifest of an archive (it is the last entry, so this reads the whole file once).
pub fn read_manifest(file: &Path) -> Result<Manifest, RestoreError> {
    let mut archive = tar::Archive::new(GzDecoder::new(io::BufReader::new(File::open(file)?)));
    for entry in archive.entries().map_err(invalid)? {
        let mut entry = entry.map_err(invalid)?;
        if entry.path().map_err(invalid)?.to_str() == Some(MANIFEST) {
            let mut text = String::new();
            entry.read_to_string(&mut text).map_err(invalid)?;
            return serde_json::from_str(&text).map_err(|e| RestoreError::Invalid(e.to_string()));
        }
    }
    Err(RestoreError::Invalid("the archive has no manifest".into()))
}
