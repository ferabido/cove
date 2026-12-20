//! `ferabido-cove storage migrate`: copies every object of one object store into another (local directory to
//! S3 bucket or back), verifying each object's SHA-256 against its key on the way. Safe to repeat: objects
//! that are in the destination with the same size are skipped, so a second run after the switch picks up
//! what was written meanwhile. The database is not touched; it names objects by key only.

use std::sync::Arc;
use std::time::SystemTime;

use cove_core::attachments::{LocalObjectStore, ObjectStore};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::config::{Settings, StorageBackend};

/// What a run did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MigrateReport {
    /// Objects found in the source.
    pub seen: u64,
    /// Objects written to the destination.
    pub copied: u64,
    /// Objects already in the destination.
    pub skipped: u64,
    /// Bytes written to the destination.
    pub bytes: u64,
    /// Objects deleted from the source afterwards.
    pub deleted: u64,
    /// Keys whose content did not match their key; they were not copied.
    pub corrupt: Vec<String>,
}

/// Options of a run.
#[derive(Debug, Clone, Copy, Default)]
pub struct MigrateOptions {
    /// Count what would be copied, write nothing.
    pub dry_run: bool,
    /// Delete each object from the source after it was verified in the destination.
    pub delete_source: bool,
}

/// The store of `backend` as the settings describe it.
pub fn store_for(settings: &Settings, backend: StorageBackend) -> Result<Arc<dyn ObjectStore>, String> {
    let attachments = settings.data_dir.join("attachments");
    match backend {
        StorageBackend::Local => Ok(Arc::new(LocalObjectStore::new(attachments))),
        StorageBackend::S3 => {
            let mut storage = settings.storage.clone();
            storage.backend = StorageBackend::S3;
            storage
                .object_store(attachments.join("tmp"))?
                .ok_or_else(|| "no S3 store".to_owned())
        }
    }
}

/// Copies the objects of `from` into `to`.
pub async fn migrate(
    from: &dyn ObjectStore,
    to: &dyn ObjectStore,
    options: MigrateOptions,
    mut progress: impl FnMut(&str),
) -> Result<MigrateReport, String> {
    let mut report = MigrateReport::default();
    for shard in 0..=255_u8 {
        let shard = format!("{shard:02x}");
        let source = from
            .list_shard(&shard)
            .await
            .map_err(|e| format!("listing shard {shard}: {e}"))?;
        if source.is_empty() {
            continue;
        }
        let present: std::collections::HashMap<String, u64> = to
            .list_shard(&shard)
            .await
            .map_err(|e| format!("listing shard {shard} of the destination: {e}"))?
            .into_iter()
            .map(|o| (o.key, o.size))
            .collect();
        for object in source {
            report.seen += 1;
            if present.get(&object.key) == Some(&object.size) {
                report.skipped += 1;
            } else if options.dry_run {
                report.copied += 1;
                report.bytes += object.size;
                continue;
            } else if copy_one(from, to, &object.key).await? {
                report.copied += 1;
                report.bytes += object.size;
            } else {
                report.corrupt.push(object.key.clone());
                continue;
            }
            if options.delete_source && !options.dry_run {
                from.delete(&object.key)
                    .await
                    .map_err(|e| format!("deleting {} from the source: {e}", object.key))?;
                report.deleted += 1;
            }
        }
        progress(&format!(
            "shard {shard}: {} seen, {} copied, {} skipped",
            report.seen, report.copied, report.skipped
        ));
    }
    // Staged files of unfinished uploads older than now are of no use to anyone after a migration.
    let _ = to.purge_staging(SystemTime::now()).await;
    Ok(report)
}

/// Copies one object through a staging file; `false` when its content does not hash to its key.
async fn copy_one(from: &dyn ObjectStore, to: &dyn ObjectStore, key: &str) -> Result<bool, String> {
    let staged = to.staging_path();
    if let Some(dir) = staged.parent() {
        tokio::fs::create_dir_all(dir)
            .await
            .map_err(|e| format!("creating {}: {e}", dir.display()))?;
    }
    let result = async {
        let mut reader = from.open(key).await.map_err(|e| format!("reading {key}: {e}"))?;
        let mut file = tokio::fs::File::create(&staged)
            .await
            .map_err(|e| format!("writing {}: {e}", staged.display()))?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0_u8; 256 * 1024];
        loop {
            let n = tokio::io::AsyncReadExt::read(&mut reader, &mut buffer)
                .await
                .map_err(|e| format!("reading {key}: {e}"))?;
            if n == 0 {
                break;
            }
            hasher.update(&buffer[..n]);
            file.write_all(&buffer[..n])
                .await
                .map_err(|e| format!("staging {key}: {e}"))?;
        }
        file.flush().await.map_err(|e| format!("staging {key}: {e}"))?;
        drop(file);
        let digest: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if digest != key {
            return Ok(false);
        }
        to.put(key, &staged)
            .await
            .map_err(|e| format!("writing {key} to the destination: {e}"))?;
        Ok(true)
    }
    .await;
    let _ = tokio::fs::remove_file(&staged).await;
    result
}
