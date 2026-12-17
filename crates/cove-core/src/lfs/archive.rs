//! LFS content in archives (E19.5): with `lfs.archive_include`, a tar archive carries the content of the files
//! whose pointer names an object the repository holds, in place of the pointer. The archive is made by
//! the library first (`git archive`) and rewritten entry by entry; objects the repository does not hold stay
//! pointers. Zip archives are left alone: the server has no zip writer.

use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;

use cove_store::ids::RepoId;
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use tokio::io::AsyncReadExt;

use super::{holds, open_in_repository, parse_pointer, policy};
use crate::ctx::Ctx;
use crate::error::Error;

/// A blocking reader over an object (used on the blocking pool only).
struct Blocking {
    handle: tokio::runtime::Handle,
    reader: crate::attachments::ObjectReader,
}

impl Read for Blocking {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.handle.block_on(self.reader.read(buffer))
    }
}

/// Rewrites the tar archive `file` (gzip-compressed when `gzip`) so that pointers whose object `repo` holds
/// carry the object's content. Does nothing when the policy is off or nothing is a pointer.
pub(crate) async fn include_in_tar(
    ctx: &Ctx,
    repo: RepoId,
    file: &Path,
    gzip: bool,
    level: u32,
) -> Result<(), Error> {
    if !policy(ctx).archive_include || !policy(ctx).enabled {
        return Ok(());
    }
    let (ctx, source) = (ctx.clone(), file.to_owned());
    let target = file.with_extension("lfs");
    let handle = tokio::runtime::Handle::current();
    let target_for_task = target.clone();
    let done = tokio::task::spawn_blocking(move || {
        rewrite(&handle, &ctx, repo, &source, &target_for_task, gzip, level)
    })
    .await
    .map_err(|_| Error::Internal)?;
    match done {
        Ok(()) => tokio::fs::rename(&target, file).await.map_err(|error| {
            tracing::error!(%error, "cannot replace an archive");
            Error::Internal
        }),
        Err(error) => {
            let _ = tokio::fs::remove_file(&target).await;
            tracing::error!(%error, "cannot put LFS content into an archive");
            Err(Error::Internal)
        }
    }
}

fn rewrite(
    handle: &tokio::runtime::Handle,
    ctx: &Ctx,
    repo: RepoId,
    source: &Path,
    target: &Path,
    gzip: bool,
    level: u32,
) -> std::io::Result<()> {
    let input = BufReader::new(std::fs::File::open(source)?);
    let input: Box<dyn Read> = if gzip {
        Box::new(GzDecoder::new(input))
    } else {
        Box::new(input)
    };
    let output = BufWriter::new(std::fs::File::create(target)?);
    let output: Box<dyn Write> = if gzip {
        Box::new(GzEncoder::new(output, Compression::new(level.min(9))))
    } else {
        Box::new(output)
    };
    let mut archive = tar::Archive::new(input);
    let mut builder = tar::Builder::new(output);
    for entry in archive.entries()? {
        let mut entry = entry?;
        let mut header = entry.header().clone();
        if header.entry_type().is_file() && header.size()? < 1024 {
            let mut data = Vec::new();
            entry.read_to_end(&mut data)?;
            let pointer = parse_pointer(&data)
                .filter(|p| handle.block_on(holds(ctx, repo, &p.oid, p.size)).unwrap_or(false));
            if let Some(pointer) = pointer
                && let Ok(Some(object)) = handle.block_on(open_in_repository(ctx, repo, &pointer.oid))
            {
                let path = entry.path()?.into_owned();
                header.set_size(pointer.size);
                let reader = Blocking {
                    handle: handle.clone(),
                    reader: object.into_reader(),
                };
                builder.append_data(&mut header, path, reader)?;
                continue;
            }
            let path = entry.path()?.into_owned();
            builder.append_data(&mut header, path, &data[..])?;
            continue;
        }
        if header.entry_type().is_file() {
            let path = entry.path()?.into_owned();
            builder.append_data(&mut header, path, &mut entry)?;
        } else {
            builder.append(&header, &mut entry)?;
        }
    }
    let mut output = builder.into_inner()?;
    output.flush()
}
