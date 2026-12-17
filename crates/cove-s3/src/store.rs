//! The [`ObjectStore`] of the attachments, packages, LFS objects and Actions artifacts on an S3 bucket.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use cove_core::attachments::{BoxFuture, ObjectInfo, ObjectReader, ObjectStore, is_key};
use futures_util::TryStreamExt;

use crate::client::{S3Client, S3Config};

/// Objects `<prefix><first two digits>/<key>` in a bucket; uploads are staged in a local directory first
/// (the services write and hash them there, then hand the finished file over).
#[derive(Clone, Debug)]
pub struct S3ObjectStore {
    client: S3Client,
    staging: PathBuf,
    presign: bool,
}

impl S3ObjectStore {
    /// A store on `config`, staging uploads in `staging` (created on first use).
    pub fn new(config: S3Config, staging: impl Into<PathBuf>) -> Result<Self, crate::S3Error> {
        Ok(Self {
            client: S3Client::new(config)?,
            staging: staging.into(),
            presign: false,
        })
    }

    /// Let the services redirect downloads to pre-signed bucket URLs ([`ObjectStore::presigned_url`]).
    #[must_use]
    pub fn with_presigned_downloads(mut self, on: bool) -> Self {
        self.presign = on;
        self
    }

    /// The client, for the checks of the start and for tests.
    pub fn client(&self) -> &S3Client {
        &self.client
    }

    fn object_key(key: &str) -> io::Result<String> {
        if !is_key(key) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not an object key"));
        }
        Ok(format!("{}/{key}", &key[..2]))
    }

    /// A pre-signed download URL of an object (valid for `ttl`), for redirecting a client to the bucket.
    pub fn presign_download(&self, key: &str, ttl: Duration, file_name: Option<&str>) -> io::Result<String> {
        let object = Self::object_key(key)?;
        let disposition = file_name.map(|name| {
            let safe: String = name
                .chars()
                .map(|c| {
                    if c.is_ascii_graphic() && c != '"' && c != '\\' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            format!("attachment; filename=\"{safe}\"")
        });
        Ok(self.client.presign_get(&object, ttl, disposition.as_deref()))
    }
}

impl ObjectStore for S3ObjectStore {
    fn staging_path(&self) -> PathBuf {
        let mut bytes = [0_u8; 12];
        let _ = getrandom::fill(&mut bytes);
        let name: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        self.staging.join(format!("{name}.part"))
    }

    fn presigned_url(&self, key: &str, ttl: Duration, file_name: Option<&str>) -> Option<String> {
        if self.presign {
            self.presign_download(key, ttl, file_name).ok()
        } else {
            None
        }
    }

    fn put<'a>(&'a self, key: &'a str, from: &'a Path) -> BoxFuture<'a, io::Result<()>> {
        Box::pin(async move {
            let object = Self::object_key(key)?;
            if self.client.head(&object).await?.is_some() {
                // The same content is there: only renew its time, so a cleanup about to look at it
                // leaves it alone.
                self.client.touch(&object).await?;
            } else {
                self.client.put_file(&object, from).await?;
            }
            tokio::fs::remove_file(from).await.or_else(|e| {
                if e.kind() == io::ErrorKind::NotFound {
                    Ok(())
                } else {
                    Err(e)
                }
            })
        })
    }

    fn open<'a>(&'a self, key: &'a str) -> BoxFuture<'a, io::Result<ObjectReader>> {
        Box::pin(async move {
            let object = Self::object_key(key)?;
            let response = self.client.get(&object).await?;
            let stream = response.bytes_stream().map_err(io::Error::other);
            Ok(Box::new(tokio_util::io::StreamReader::new(Box::pin(stream))) as ObjectReader)
        })
    }

    fn delete<'a>(&'a self, key: &'a str) -> BoxFuture<'a, io::Result<bool>> {
        Box::pin(async move {
            let object = Self::object_key(key)?;
            let existed = self.client.head(&object).await?.is_some();
            if existed {
                self.client.delete(&object).await?;
            }
            Ok(existed)
        })
    }

    fn list_shard<'a>(&'a self, shard: &'a str) -> BoxFuture<'a, io::Result<Vec<ObjectInfo>>> {
        Box::pin(async move {
            if shard.len() != 2 || !is_key(&format!("{shard}{}", "0".repeat(62))) {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a shard"));
            }
            let prefix = self.client.config().prefix.clone();
            let listed = self.client.list(&format!("{shard}/")).await?;
            Ok(listed
                .into_iter()
                .filter_map(|entry| {
                    let key = entry
                        .key
                        .strip_prefix(&prefix)?
                        .strip_prefix(shard)?
                        .strip_prefix('/')?;
                    (is_key(key) && key.starts_with(shard)).then(|| ObjectInfo {
                        key: key.to_owned(),
                        modified: entry.modified,
                        size: entry.size,
                    })
                })
                .collect())
        })
    }

    fn purge_staging<'a>(&'a self, older_than: SystemTime) -> BoxFuture<'a, io::Result<u64>> {
        Box::pin(async move {
            let mut removed = 0;
            let mut dir = match tokio::fs::read_dir(&self.staging).await {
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
