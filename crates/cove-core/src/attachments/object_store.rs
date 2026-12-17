//! The object store behind the attachments (E15.1): content-addressed blobs, by the lowercase hexadecimal
//! SHA-256 of their content. The interface is what an S3-compatible back end needs too (M47): put a
//! finished file, read, delete, list a shard. [`LocalObjectStore`] keeps the objects in a directory of the
//! data directory.

use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::SystemTime;

use tokio::io::AsyncRead;

/// A boxed future, so the store can be used as `Arc<dyn ObjectStore>`.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A reader of one object.
pub type ObjectReader = Box<dyn AsyncRead + Send + Unpin>;

/// What the store knows of one object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectInfo {
    /// The key: 64 lowercase hexadecimal digits.
    pub key: String,
    /// When the object was last written (or found again by a second upload of the same content).
    pub modified: SystemTime,
    /// Its size in bytes.
    pub size: u64,
}

/// A content-addressed object store. Keys are lowercase hexadecimal SHA-256 digests (64 characters);
/// anything else is refused with `InvalidInput`.
pub trait ObjectStore: Send + Sync + 'static {
    /// A path in the store's staging area for a new upload. The caller writes the upload there, then hands
    /// the finished file to [`put`](Self::put). A store that has no local disk returns a path in the
    /// system's temporary directory.
    fn staging_path(&self) -> PathBuf;

    /// Takes the finished file `from` as the object `key`. When the object exists already the file is
    /// removed and the object's time is refreshed (the content is the same by construction). The file is
    /// gone afterwards in both cases.
    fn put<'a>(&'a self, key: &'a str, from: &'a Path) -> BoxFuture<'a, io::Result<()>>;

    /// Opens an object for reading; `NotFound` when there is none.
    fn open<'a>(&'a self, key: &'a str) -> BoxFuture<'a, io::Result<ObjectReader>>;

    /// Deletes an object; returns whether there was one.
    fn delete<'a>(&'a self, key: &'a str) -> BoxFuture<'a, io::Result<bool>>;

    /// The objects whose key starts with the two hexadecimal digits `shard` (`00` to `ff`).
    fn list_shard<'a>(&'a self, shard: &'a str) -> BoxFuture<'a, io::Result<Vec<ObjectInfo>>>;

    /// A URL that downloads the object straight from the back end without credentials until `ttl` has
    /// passed (a pre-signed S3 URL), when the back end offers that and it is switched on; `None` (the
    /// default) when the bytes must be served by this server. The caller has decided that the actor may
    /// read the object.
    fn presigned_url(
        &self,
        _key: &str,
        _ttl: std::time::Duration,
        _file_name: Option<&str>,
    ) -> Option<String> {
        None
    }

    /// Removes files of unfinished uploads older than `older_than` from the staging area; returns how many.
    fn purge_staging<'a>(&'a self, older_than: SystemTime) -> BoxFuture<'a, io::Result<u64>>;
}

/// Whether `key` is a SHA-256 in lowercase hexadecimal.
pub fn is_key(key: &str) -> bool {
    key.len() == 64
        && key
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn bad_key() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "not an object key")
}

/// The objects as files below one directory: `<root>/<first two digits>/<key>`, uploads staged in
/// `<root>/tmp` (the same file system, so a finished upload is moved by a rename).
#[derive(Clone, Debug)]
pub struct LocalObjectStore {
    root: PathBuf,
}

impl LocalObjectStore {
    /// A store below `root` (created on first use).
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The directory of the store.
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn staging_dir(&self) -> PathBuf {
        self.root.join("tmp")
    }

    fn object_path(&self, key: &str) -> io::Result<PathBuf> {
        if !is_key(key) {
            return Err(bad_key());
        }
        Ok(self.root.join(&key[..2]).join(key))
    }
}

impl ObjectStore for LocalObjectStore {
    fn staging_path(&self) -> PathBuf {
        let mut bytes = [0_u8; 12];
        // A failing random source cannot happen on a running system; a fixed name would only make two
        // uploads collide, which `create_new` then reports.
        let _ = getrandom::fill(&mut bytes);
        let name: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        self.staging_dir().join(format!("{name}.part"))
    }

    fn put<'a>(&'a self, key: &'a str, from: &'a Path) -> BoxFuture<'a, io::Result<()>> {
        Box::pin(async move {
            let target = self.object_path(key)?;
            if tokio::fs::try_exists(&target).await? {
                let _ = tokio::fs::remove_file(from).await;
                // Refresh the time, so a cleanup that is about to look at the object leaves it alone.
                let file = tokio::fs::OpenOptions::new().append(true).open(&target).await?;
                file.set_modified(SystemTime::now()).await?;
                return Ok(());
            }
            if let Some(dir) = target.parent() {
                tokio::fs::create_dir_all(dir).await?;
            }
            tokio::fs::rename(from, &target).await
        })
    }

    fn open<'a>(&'a self, key: &'a str) -> BoxFuture<'a, io::Result<ObjectReader>> {
        Box::pin(async move {
            let path = self.object_path(key)?;
            let file = tokio::fs::File::open(path).await?;
            Ok(Box::new(file) as ObjectReader)
        })
    }

    fn delete<'a>(&'a self, key: &'a str) -> BoxFuture<'a, io::Result<bool>> {
        Box::pin(async move {
            let path = self.object_path(key)?;
            match tokio::fs::remove_file(path).await {
                Ok(()) => Ok(true),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
                Err(error) => Err(error),
            }
        })
    }

    fn list_shard<'a>(&'a self, shard: &'a str) -> BoxFuture<'a, io::Result<Vec<ObjectInfo>>> {
        Box::pin(async move {
            if shard.len() != 2 || !is_key(&format!("{shard}{}", "0".repeat(62))) {
                return Err(bad_key());
            }
            let mut found = Vec::new();
            let mut dir = match tokio::fs::read_dir(self.root.join(shard)).await {
                Ok(dir) => dir,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(found),
                Err(error) => return Err(error),
            };
            while let Some(entry) = dir.next_entry().await? {
                let Some(key) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if !is_key(&key) || !key.starts_with(shard) {
                    continue;
                }
                let meta = entry.metadata().await?;
                found.push(ObjectInfo {
                    key,
                    modified: meta.modified()?,
                    size: meta.len(),
                });
            }
            Ok(found)
        })
    }

    fn purge_staging<'a>(&'a self, older_than: SystemTime) -> BoxFuture<'a, io::Result<u64>> {
        Box::pin(async move {
            let mut removed = 0;
            let mut dir = match tokio::fs::read_dir(self.staging_dir()).await {
                Ok(dir) => dir,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
                Err(error) => return Err(error),
            };
            while let Some(entry) = dir.next_entry().await? {
                let meta = entry.metadata().await?;
                if meta.is_file() && meta.modified()? < older_than {
                    tokio::fs::remove_file(entry.path()).await?;
                    removed += 1;
                }
            }
            Ok(removed)
        })
    }
}
