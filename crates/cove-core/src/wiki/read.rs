//! Reading a wiki: the list of pages, one page, the sidebar and footer, and assets.

use std::collections::VecDeque;

use cove_git::GitError;
use cove_git::code::{EntryKind, EntryPosition, ListDirectory, LogQuery, ReadFile};
use cove_store::ids::RepoId;

use super::names::{self, FOOTER, SIDEBAR};
use super::{
    MAX_ASSET_BYTES, MAX_PAGE_BYTES, MAX_WALK_ENTRIES, PageList, WikiPage, WikiPageSummary, WikiRevision,
    authorize_read, git_error, key, may_write, revision_arg,
};
use crate::actor::Actor;
use crate::code::page_of;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, codes};
use crate::page::PageRequest;
use crate::repos::RepoRef;

const LIST: &str = "wiki_pages";
/// Entries asked of the library per directory call.
const DIR_PAGE: usize = 1000;

/// Input of [`list_pages`].
#[derive(Clone, Debug)]
pub struct ListPages {
    /// The repository.
    pub repo: RepoRef,
    /// The page of pages.
    pub page: PageRequest,
}

/// Input of [`get_page`].
#[derive(Clone, Debug)]
pub struct GetPage {
    /// The repository.
    pub repo: RepoRef,
    /// The page name as typed (see [`names::canonical_name`]).
    pub name: String,
    /// `HEAD` (or none) for the current page, or a commit id of the wiki for an older one.
    pub revision: Option<String>,
}

/// The pages shown beside every page, and what the viewer may do.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct WikiLayout {
    /// `_Sidebar`, when the wiki has one.
    pub sidebar: Option<WikiPage>,
    /// `_Footer`, when the wiki has one.
    pub footer: Option<WikiPage>,
    /// The viewer may write the wiki (edit and create pages).
    pub can_write: bool,
}

/// A file of the wiki that is no page (an image).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct WikiAsset {
    /// The path in the wiki repository.
    pub path: String,
    /// The media type, from the file ending.
    pub content_type: &'static str,
    /// The blob (hexadecimal).
    pub sha: String,
    /// The bytes.
    pub data: Vec<u8>,
}

/// The media type of an asset path, `None` for a file ending the wiki does not serve.
pub(crate) fn asset_type(path: &str) -> Option<&'static str> {
    let ending = path.rsplit_once('.')?.1.to_ascii_lowercase();
    match ending.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "pdf" => Some("application/pdf"),
        "txt" => Some("text/plain; charset=utf-8"),
        _ => None,
    }
}

/// Lists the pages of a wiki, by name (without regard to case), one page at a time. The special pages
/// are not listed. A wiki without a repository has no pages.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` as for reading the wiki unit; `Invalid` on `cursor`.
pub async fn list_pages(ctx: &Ctx, actor: &Actor, input: ListPages) -> Result<PageList, Error> {
    let granted = authorize_read(ctx, actor, &input.repo).await?;
    let repo = granted.row().id;
    let after: Option<(String, String)> = input.page.cursor.as_ref().map(|c| c.decode(LIST)).transpose()?;
    let (mut pages, truncated) = walk(ctx, repo).await?;
    pages.retain(|p| !names::is_special(&p.name));
    pages.sort_by_cached_key(|p| (p.name.to_lowercase(), p.name.clone()));
    if let Some(after) = &after {
        let start = pages.partition_point(|p| (p.name.to_lowercase(), p.name.clone()) <= *after);
        pages.drain(..start);
    }
    let limit = input.page.limit() as usize;
    let has_more = pages.len() > limit;
    pages.truncate(limit);
    Ok(PageList {
        pages: page_of(LIST, pages, has_more, |p| (p.name.to_lowercase(), p.name.clone())),
        truncated,
    })
}

/// Every page file of the wiki at `HEAD` (the special pages included), unsorted, and whether the walk was
/// cut. An absent or unborn wiki has none.
pub(crate) async fn walk(ctx: &Ctx, repo: RepoId) -> Result<(Vec<WikiPageSummary>, bool), Error> {
    let mut pages = Vec::new();
    let mut queue: VecDeque<(String, usize)> = VecDeque::from([(String::new(), 0)]);
    let mut seen = 0usize;
    let mut truncated = false;
    'dirs: while let Some((dir, depth)) = queue.pop_front() {
        let mut after: Option<EntryPosition> = None;
        loop {
            let listing = match ctx
                .repos()
                .list_directory(
                    key(repo),
                    ListDirectory {
                        rev: "HEAD".to_owned(),
                        path: dir.clone(),
                        after: after.clone(),
                        limit: DIR_PAGE,
                    },
                    library_deadline(super::GIT_TIMEOUT),
                )
                .await
            {
                Ok(listing) => listing,
                Err(
                    GitError::NotFound
                    | GitError::RevisionNotFound
                    | GitError::PathNotFound
                    | GitError::NotADirectory,
                ) => break,
                Err(e) => return Err(git_error(repo, "list the wiki", e)),
            };
            for entry in &listing.entries {
                seen += 1;
                if seen > MAX_WALK_ENTRIES {
                    truncated = true;
                    break 'dirs;
                }
                match entry.kind {
                    EntryKind::Directory => {
                        if !entry.name.starts_with('.') && depth < names::MAX_DEPTH {
                            queue.push_back((entry.path.clone(), depth + 1));
                        }
                    }
                    EntryKind::File | EntryKind::Executable => {
                        if let Some(name) = names::name_of_path(&entry.path) {
                            pages.push(WikiPageSummary {
                                title: names::title_of(&name),
                                path: entry.path.clone(),
                                sha: entry.id.to_hex(),
                                size: entry.size.unwrap_or(0),
                                name,
                            });
                        }
                    }
                    EntryKind::Symlink | EntryKind::Submodule => {}
                }
            }
            match (listing.has_more, listing.entries.last()) {
                (true, Some(last)) => {
                    after = Some(EntryPosition {
                        directory: last.kind == EntryKind::Directory,
                        name: last.name.clone(),
                    });
                }
                _ => break,
            }
        }
    }
    Ok((pages, truncated))
}

/// One page, at `HEAD` or at an older commit of the wiki.
///
/// Errors: `NotFound` (no such page or wiki, also at that revision), `Unauthenticated`, `Forbidden`;
/// `Invalid` on `name` (a name a page cannot have) and `revision` (not `HEAD` or a commit id).
pub async fn get_page(ctx: &Ctx, actor: &Actor, input: GetPage) -> Result<WikiPage, Error> {
    get_page_if_exists(ctx, actor, input)
        .await?
        .ok_or(Error::NotFound)
}

/// [`get_page`], but a page that does not exist is `Ok(None)` (the access and name checks still fail).
pub async fn get_page_if_exists(ctx: &Ctx, actor: &Actor, input: GetPage) -> Result<Option<WikiPage>, Error> {
    let granted = authorize_read(ctx, actor, &input.repo).await?;
    let name = names::canonical_name(&input.name).map_err(|code| Error::invalid("name", code))?;
    let revision = revision_arg(input.revision.as_deref())?;
    read_page(ctx, granted.row().id, &name, &revision).await
}

/// Reads a page of an authorized repository.
pub(crate) async fn read_page(
    ctx: &Ctx,
    repo: RepoId,
    name: &str,
    revision: &str,
) -> Result<Option<WikiPage>, Error> {
    let path = names::file_path(name);
    let file = match ctx
        .repos()
        .read_file(
            key(repo),
            ReadFile {
                rev: revision.to_owned(),
                path: path.clone(),
                offset: 0,
                max_bytes: MAX_PAGE_BYTES as u64 + 1,
            },
            library_deadline(super::GIT_TIMEOUT),
        )
        .await
    {
        Ok(file) => file,
        Err(
            GitError::NotFound
            | GitError::RevisionNotFound
            | GitError::PathNotFound
            | GitError::NotAFile
            | GitError::InvalidPath,
        ) => return Ok(None),
        Err(GitError::AmbiguousRevision) => return Err(Error::invalid("revision", codes::INVALID)),
        Err(e) => return Err(git_error(repo, "read a wiki page", e)),
    };
    let truncated = file.data.len() > MAX_PAGE_BYTES;
    let data = if truncated {
        &file.data[..MAX_PAGE_BYTES]
    } else {
        &file.data[..]
    };
    let at = file.info.revision.commit.to_hex();
    let last_revision = last_revision(ctx, repo, &at, &path).await?;
    Ok(Some(WikiPage {
        title: names::title_of(name),
        name: name.to_owned(),
        path,
        sha: file.info.id.to_hex(),
        size: file.info.size,
        content: String::from_utf8_lossy(data).into_owned(),
        truncated,
        revision: at,
        last_revision,
    }))
}

/// The newest commit at or before `rev` that changed `path`.
async fn last_revision(
    ctx: &Ctx,
    repo: RepoId,
    rev: &str,
    path: &str,
) -> Result<Option<WikiRevision>, Error> {
    let log = ctx
        .repos()
        .log(
            key(repo),
            LogQuery {
                rev: rev.to_owned(),
                path: Some(path.to_owned()),
                follow: true,
                limit: 1,
                ..LogQuery::default()
            },
            library_deadline(super::GIT_TIMEOUT),
        )
        .await
        .map_err(|e| git_error(repo, "read the history of a wiki page", e))?;
    Ok(log.items.first().map(WikiRevision::of))
}

/// The sidebar and the footer of a wiki, and whether the actor may edit it. A wiki that does not exist
/// has neither.
///
/// Errors: as [`list_pages`].
pub async fn get_layout(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<WikiLayout, Error> {
    let granted = authorize_read(ctx, actor, &repo).await?;
    let id = granted.row().id;
    let can_write = may_write(&granted) && !granted.row().archived;
    let sidebar = read_page(ctx, id, SIDEBAR, "HEAD").await?;
    let footer = read_page(ctx, id, FOOTER, "HEAD").await?;
    Ok(WikiLayout {
        sidebar,
        footer,
        can_write,
    })
}

/// A file of the wiki that is no page: an image, a PDF or a text file, at `HEAD`.
///
/// Errors: `NotFound` (no such file, a file ending the wiki does not serve, a page), `Unauthenticated`,
/// `Forbidden`; `Invalid` on `path`; `Invalid` `too_large` over [`MAX_ASSET_BYTES`].
pub async fn read_asset(ctx: &Ctx, actor: &Actor, repo: RepoRef, path: &str) -> Result<WikiAsset, Error> {
    let granted = authorize_read(ctx, actor, &repo).await?;
    let id = granted.row().id;
    let path = names::check_asset_path(path).map_err(|code| Error::invalid("path", code))?;
    let content_type = asset_type(&path).ok_or(Error::NotFound)?;
    let file = match ctx
        .repos()
        .read_file(
            key(id),
            ReadFile {
                rev: "HEAD".to_owned(),
                path: path.clone(),
                offset: 0,
                max_bytes: MAX_ASSET_BYTES as u64 + 1,
            },
            library_deadline(super::GIT_TIMEOUT),
        )
        .await
    {
        Ok(file) => file,
        Err(
            GitError::NotFound
            | GitError::RevisionNotFound
            | GitError::PathNotFound
            | GitError::NotAFile
            | GitError::InvalidPath,
        ) => return Err(Error::NotFound),
        Err(e) => return Err(git_error(id, "read a wiki file", e)),
    };
    if file.data.len() > MAX_ASSET_BYTES {
        return Err(Error::invalid("path", codes::TOO_LARGE));
    }
    Ok(WikiAsset {
        path,
        content_type,
        sha: file.info.id.to_hex(),
        data: file.data,
    })
}
