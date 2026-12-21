//! The data directory (E01.7): layout of docs/concept/07-setup-and-operations.md, the instance lock, the
//! instance secret key and the layout version stamp.

use std::fmt;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use fs4::fs_std::FileExt;

/// Layout version this binary writes and understands.
pub const LAYOUT_VERSION: u32 = 1;

const VERSION_FILE: &str = "VERSION";
const LOCK_FILE: &str = "lock";
const SECRET_FILE: &str = "secret.key";
const DB_FILE: &str = "ferabido-cove.db";
const SUBDIRS: [&str; 6] = ["repos", "cache", "ssh", "attachments", "backups", "trash"];
const SECRET_LEN: usize = 32;

/// Errors of [`DataDir::open`].
#[derive(Debug, thiserror::Error)]
pub enum DataDirError {
    /// Another instance holds the lock.
    #[error("another ferabido-cove instance is using {}", .0.display())]
    Locked(PathBuf),
    /// A non-empty directory without a `VERSION` file.
    #[error("{} is not an ferabido-cove data directory (it is not empty and has no VERSION file)", .0.display())]
    Foreign(PathBuf),
    /// The path exists but is not a directory.
    #[error("{} is not a directory", .0.display())]
    NotADirectory(PathBuf),
    /// The data directory was written by a newer ferabido-cove.
    #[error("{} has layout version {found}, but this ferabido-cove knows up to {supported}; upgrade ferabido-cove", .path.display())]
    TooNew {
        /// The directory.
        path: PathBuf,
        /// Version found.
        found: u32,
        /// Highest version this binary knows.
        supported: u32,
    },
    /// `VERSION` does not hold a number.
    #[error("{} is damaged: it must contain a layout version number", .0.display())]
    BadVersion(PathBuf),
    /// `secret.key` is accessible by group or others.
    #[error("{} has mode {mode:04o}; it must be readable by its owner only (chmod 600)", .path.display())]
    InsecureSecret {
        /// The file.
        path: PathBuf,
        /// Its permission bits.
        mode: u32,
    },
    /// `secret.key` does not hold 32 bytes.
    #[error("{} is damaged: expected {SECRET_LEN} bytes", .0.display())]
    BadSecret(PathBuf),
    /// Any other file system failure.
    #[error("{what} {}: {source}", .path.display())]
    Io {
        /// What was attempted.
        what: &'static str,
        /// The path involved.
        path: PathBuf,
        /// Cause.
        source: std::io::Error,
    },
}

fn io<'a>(what: &'static str, path: &'a Path) -> impl FnOnce(std::io::Error) -> DataDirError + 'a {
    move |source| DataDirError::Io {
        what,
        path: path.to_owned(),
        source,
    }
}

/// The instance secret: 32 random bytes. `Debug` never shows them.
pub struct SecretKey([u8; SECRET_LEN]);

impl SecretKey {
    /// The key bytes. Handle with care; never log them.
    pub fn as_bytes(&self) -> &[u8; SECRET_LEN] {
        &self.0
    }
}

impl fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretKey(..)")
    }
}

/// An opened data directory. Holds the exclusive instance lock until dropped.
#[derive(Debug)]
pub struct DataDir {
    root: PathBuf,
    created: bool,
    secret: SecretKey,
    // Released explicitly on drop (see the Drop impl).
    lock: File,
}

impl Drop for DataDir {
    /// Unlocks before the file closes. A lock taken with `flock` belongs to the open file description, so
    /// closing our descriptor does not release it while a process forked at that moment (a test spawning a
    /// git client, before its exec) still holds a copy; unlocking releases it for every copy at once.
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.lock);
    }
}

impl DataDir {
    /// Create the directory and its layout, or validate an existing one, and take the instance lock.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, DataDirError> {
        let root = path.as_ref().to_owned();
        match fs::metadata(&root) {
            Ok(m) if !m.is_dir() => return Err(DataDirError::NotADirectory(root)),
            Ok(_) => {
                // Foreign check before we add files of our own.
                let version_exists = root.join(VERSION_FILE).exists();
                if !version_exists {
                    let mut entries = fs::read_dir(&root).map_err(io("cannot read", &root))?;
                    let foreign = entries.any(|e| e.map_or(true, |e| e.file_name() != LOCK_FILE));
                    if foreign {
                        return Err(DataDirError::Foreign(root));
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&root)
                    .map_err(io("cannot create", &root))?;
            }
            Err(e) => return Err(io("cannot access", &root)(e)),
        }

        let lock_path = root.join(LOCK_FILE);
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(&lock_path)
            .map_err(io("cannot open", &lock_path))?;
        match FileExt::try_lock_exclusive(&lock) {
            Ok(true) => {}
            Ok(false) => return Err(DataDirError::Locked(root)),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                return Err(DataDirError::Locked(root));
            }
            Err(e) => return Err(io("cannot lock", &lock_path)(e)),
        }

        let created = check_or_write_version(&root)?;
        for sub in SUBDIRS {
            let dir = root.join(sub);
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&dir)
                .map_err(io("cannot create", &dir))?;
        }
        let secret = load_or_create_secret(&root.join(SECRET_FILE))?;
        Ok(Self {
            root,
            created,
            secret,
            lock,
        })
    }

    /// The data directory itself.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Whether this open created the layout: the directory was missing or empty (no `VERSION` file).
    pub fn created(&self) -> bool {
        self.created
    }

    /// The SQLite database file; created by the database layer.
    pub fn db_path(&self) -> PathBuf {
        self.root.join(DB_FILE)
    }

    /// Bare repositories, stored by id.
    pub fn repos_dir(&self) -> PathBuf {
        self.root.join("repos")
    }

    /// Derived data; may be deleted at any time.
    pub fn cache_dir(&self) -> PathBuf {
        self.root.join("cache")
    }

    /// SSH host keys.
    pub fn ssh_dir(&self) -> PathBuf {
        self.root.join("ssh")
    }

    /// Content-addressed files.
    pub fn attachments_dir(&self) -> PathBuf {
        self.root.join("attachments")
    }

    /// Automatic database copies before migrations.
    pub fn backups_dir(&self) -> PathBuf {
        self.root.join("backups")
    }

    /// Deleted repositories until the grace period ends.
    pub fn trash_dir(&self) -> PathBuf {
        self.root.join("trash")
    }

    /// The instance secret key.
    pub fn secret_key(&self) -> &SecretKey {
        &self.secret
    }
}

/// Checks the layout version stamp, or writes it when it is missing. Returns whether it was written.
fn check_or_write_version(root: &Path) -> Result<bool, DataDirError> {
    let path = root.join(VERSION_FILE);
    match fs::read_to_string(&path) {
        Ok(text) => {
            let found: u32 = text
                .trim()
                .parse()
                .map_err(|_| DataDirError::BadVersion(path.clone()))?;
            if found > LAYOUT_VERSION {
                return Err(DataDirError::TooNew {
                    path: root.to_owned(),
                    found,
                    supported: LAYOUT_VERSION,
                });
            }
            Ok(false)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // Write to a temporary file and rename, so a crash never leaves a partial stamp.
            let tmp = root.join("VERSION.tmp");
            fs::write(&tmp, format!("{LAYOUT_VERSION}\n")).map_err(io("cannot write", &tmp))?;
            fs::rename(&tmp, &path).map_err(io("cannot write", &path))?;
            Ok(true)
        }
        Err(e) => Err(io("cannot read", &path)(e)),
    }
}

fn load_or_create_secret(path: &Path) -> Result<SecretKey, DataDirError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            let mode = meta.permissions().mode() & 0o777;
            if mode & 0o077 != 0 {
                return Err(DataDirError::InsecureSecret {
                    path: path.to_owned(),
                    mode,
                });
            }
            let mut bytes = Vec::new();
            File::open(path)
                .and_then(|mut f| f.read_to_end(&mut bytes))
                .map_err(io("cannot read", path))?;
            let key: [u8; SECRET_LEN] = bytes
                .try_into()
                .map_err(|_| DataDirError::BadSecret(path.to_owned()))?;
            Ok(SecretKey(key))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut key = [0u8; SECRET_LEN];
            getrandom::fill(&mut key).map_err(|e| DataDirError::Io {
                what: "cannot get random bytes for",
                path: path.to_owned(),
                source: std::io::Error::other(e.to_string()),
            })?;
            // `mode` applies at creation: the file is never readable by others, not even briefly.
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
                .map_err(io("cannot create", path))?;
            file.write_all(&key)
                .and_then(|()| file.sync_all())
                .map_err(io("cannot write", path))?;
            Ok(SecretKey(key))
        }
        Err(e) => Err(io("cannot access", path)(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(p: &Path) -> u32 {
        fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn creates_missing_directory_with_layout() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("a/b/data");
        let d = DataDir::open(&root).unwrap();
        assert_eq!(d.root(), root);
        assert!(d.created());
        for dir in [
            d.repos_dir(),
            d.cache_dir(),
            d.ssh_dir(),
            d.attachments_dir(),
            d.backups_dir(),
            d.trash_dir(),
        ] {
            assert!(dir.is_dir(), "{}", dir.display());
            assert_eq!(mode(&dir), 0o700);
        }
        assert_eq!(mode(&root), 0o700);
        assert_eq!(d.db_path(), root.join("ferabido-cove.db"));
        assert_eq!(fs::read_to_string(root.join("VERSION")).unwrap().trim(), "1");
        assert_eq!(mode(&root.join("secret.key")), 0o600);
        assert_eq!(fs::read(root.join("secret.key")).unwrap().len(), 32);
    }

    #[test]
    fn secret_is_stable_and_debug_hides_it() {
        let tmp = tempfile::tempdir().unwrap();
        let first = *DataDir::open(tmp.path()).unwrap().secret_key().as_bytes();
        let d = DataDir::open(tmp.path()).unwrap();
        assert!(!d.created());
        assert_eq!(&first, d.secret_key().as_bytes());
        assert_ne!(first, [0u8; 32]);
        assert_eq!(format!("{:?}", d.secret_key()), "SecretKey(..)");
    }

    #[test]
    fn second_instance_is_refused_until_the_first_is_dropped() {
        let tmp = tempfile::tempdir().unwrap();
        let first = DataDir::open(tmp.path()).unwrap();
        let err = DataDir::open(tmp.path()).unwrap_err();
        assert!(matches!(err, DataDirError::Locked(_)));
        let text = err.to_string();
        assert!(text.contains("another ferabido-cove instance is using"), "{text}");
        assert!(text.contains(&tmp.path().display().to_string()), "{text}");
        drop(first);
        DataDir::open(tmp.path()).unwrap();
    }

    #[test]
    fn empty_directory_is_adopted() {
        let tmp = tempfile::tempdir().unwrap();
        DataDir::open(tmp.path()).unwrap();
    }

    #[test]
    fn foreign_directory_is_refused_and_left_alone() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("photo.jpg"), b"x").unwrap();
        let err = DataDir::open(tmp.path()).unwrap_err();
        assert!(matches!(err, DataDirError::Foreign(_)));
        assert!(err.to_string().contains("is not an ferabido-cove data directory"));
        let mut names: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        assert_eq!(names, ["photo.jpg"]);
    }

    #[test]
    fn file_is_not_a_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("f");
        fs::write(&f, b"x").unwrap();
        assert!(matches!(DataDir::open(&f), Err(DataDirError::NotADirectory(_))));
    }

    #[test]
    fn newer_layout_version_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        drop(DataDir::open(tmp.path()).unwrap());
        fs::write(tmp.path().join("VERSION"), "2\n").unwrap();
        assert!(matches!(
            DataDir::open(tmp.path()),
            Err(DataDirError::TooNew {
                found: 2,
                supported: 1,
                ..
            })
        ));
        fs::write(tmp.path().join("VERSION"), "x").unwrap();
        assert!(matches!(
            DataDir::open(tmp.path()),
            Err(DataDirError::BadVersion(_))
        ));
    }

    #[test]
    fn group_readable_secret_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        drop(DataDir::open(tmp.path()).unwrap());
        let key = tmp.path().join("secret.key");
        fs::set_permissions(&key, fs::Permissions::from_mode(0o640)).unwrap();
        let err = DataDir::open(tmp.path()).unwrap_err();
        assert!(matches!(err, DataDirError::InsecureSecret { mode: 0o640, .. }));
        assert!(err.to_string().contains("secret.key"));
        fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&key, b"short").unwrap();
        assert!(matches!(
            DataDir::open(tmp.path()),
            Err(DataDirError::BadSecret(_))
        ));
    }
}
