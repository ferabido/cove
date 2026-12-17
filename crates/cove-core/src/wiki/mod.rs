//! The wiki of a repository (E17.1). Developer documentation: `docs/dev/wiki.md`.
//!
//! A wiki is a second git repository next to the code: `<repos>/<shard>/<id>.wiki.git`, created on the
//! first page or the first push, deleted with the repository. It is Gitea's layout, so a wiki can be
//! cloned (`https://host/owner/repo.wiki.git`, the same over SSH), edited with git and pushed back with
//! the permissions of the **wiki unit**; the tools and pages below read and write the same repository
//! through the library, in process.
//!
//! | Function | Who may |
//! |---|---|
//! | [`list_pages`], [`get_page`], [`get_layout`], [`read_asset`] | whoever may read the wiki unit (anonymous actors on public repositories); nothing when the unit is off |
//! | [`write_page`], [`rename_page`], [`delete_page`], [`upload_asset`] | whoever may write the wiki unit (writers and above; a token needs `write:repository`); refused on archived repositories; the commit has the actor as author |
//! | [`history`], [`compare_revisions`] | whoever may read the wiki unit |
//! | [`revert_page`] | whoever may write the wiki unit |
//! | [`search_pages`] | whoever may read the wiki unit |
//!
//! # Pages
//!
//! A page is a Markdown file `<name>.md`; folders are real folders; `Home` is the front page,
//! `_Sidebar` and `_Footer` are shown beside every page ([`names`]). Other files (images) are assets.
//! Pages link with `[[Page]]` and `[[Text|Page]]` ([`links`]).
//!
//! # Concurrency
//!
//! Every page read has a `sha` (the blob). A write that names it as `expected_sha` is refused with
//! `Conflict` [`codes::PAGE_CHANGED`] when the page changed since; a create is refused with
//! [`codes::PAGE_EXISTS`] when the page exists. Without `expected_sha` the last writer wins (as with git).
//!
//! # Not found
//!
//! A wiki that was never written has no repository: listing it gives no pages, reading a page is
//! `NotFound`, and only the first write (or push) creates it.

mod git;
mod history;
pub mod links;
pub mod names;
mod read;
mod search;
mod write;

use cove_git::GitError;
use cove_store::Timestamp;
use cove_store::ids::RepoId;
use serde::Serialize;

pub(crate) use git::WikiReceiveHooks;
pub use git::{access as git_access, wiki_repo_name};
pub use history::{
    CompareRevisions, ListRevisions, RevertPage, WikiComparison, compare_revisions, history, revert_page,
};
pub use links::{LinkTarget, WikiLink, expand_links, page_links, parse_link};
pub use names::{FOOTER, HOME, SIDEBAR, canonical_name, display_name, title_of};
pub use read::{
    GetPage, ListPages, WikiAsset, WikiLayout, get_layout, get_page, get_page_if_exists, list_pages,
    read_asset,
};
pub use search::{MAX_QUERY_BYTES, SearchPages, WikiHit, WikiMatch, search_pages};
pub use write::{
    DeletePage, RenamePage, UploadAsset, WriteMode, WritePage, WriteResult, delete_page, rename_page,
    upload_asset, write_page,
};

use crate::actor::{Access, Actor, Scope};
use crate::ctx::Ctx;
use crate::error::{Error, codes as base_codes};
use crate::repos::access::{Authorized, Db, Resolver, Wanted};
use crate::repos::{RepoRef, Unit};

/// Codes of the `Conflict` errors of this module, besides the general ones of [`crate::codes`].
pub mod codes {
    /// The page was changed since the caller read it (`expected_sha`), or the wiki moved while the
    /// change was made. Read it again and decide again.
    pub const PAGE_CHANGED: &str = "page_changed";
    /// A page of that name exists.
    pub const PAGE_EXISTS: &str = "page_exists";
    /// The change would leave the wiki as it is.
    pub const NOTHING_TO_COMMIT: &str = "nothing_to_commit";
}

/// The largest page, in bytes (what the renderer shows as a page too).
pub const MAX_PAGE_BYTES: usize = 1024 * 1024;
/// The largest asset (image) of a wiki, in bytes.
pub const MAX_ASSET_BYTES: usize = 8 * 1024 * 1024;
/// The most bytes of a commit message.
pub const MAX_MESSAGE_BYTES: usize = 16 * 1024;
/// The most entries one walk over the pages looks at (a wiki with more is shown cut, see
/// [`PageList::truncated`]).
pub const MAX_WALK_ENTRIES: usize = 20_000;

/// The branch of a wiki that is created by the service (a pushed wiki keeps its own).
pub(crate) const DEFAULT_BRANCH: &str = "main";

pub(crate) const GIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// A page in a list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct WikiPageSummary {
    /// The name: the path without `.md`, dashes for spaces (`guide/Install-notes`).
    pub name: String,
    /// The title shown: the last segment with spaces (`Install notes`).
    pub title: String,
    /// The path of the file in the wiki repository.
    pub path: String,
    /// The blob of the page (hexadecimal).
    pub sha: String,
    /// Bytes.
    pub size: u64,
}

/// A page and the pages around it: what a list holds besides the page items.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct PageList {
    /// The page of pages.
    pub pages: crate::Page<WikiPageSummary>,
    /// The walk over the wiki stopped at [`MAX_WALK_ENTRIES`] before it saw everything.
    pub truncated: bool,
}

/// A commit of the wiki, as the history of a page shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct WikiRevision {
    /// The commit (hexadecimal).
    pub commit: String,
    /// The first line of the message (user content).
    pub summary: String,
    /// The whole message (user content).
    pub message: String,
    /// The author's name (user content).
    pub author_name: String,
    /// The author's e-mail address.
    pub author_email: String,
    /// When it was made; `None` when the commit carries no usable date.
    pub time: Option<Timestamp>,
}

impl WikiRevision {
    pub(crate) fn of(info: &cove_git::code::CommitInfo) -> WikiRevision {
        let seconds = info.committer.time.or(info.author.time);
        WikiRevision {
            commit: info.id.to_hex(),
            summary: info.summary().to_owned(),
            message: info.message.clone(),
            author_name: info.author.name.clone(),
            author_email: info.author.email.clone(),
            time: seconds.map(|s| Timestamp::from_unix_millis(s.saturating_mul(1000))),
        }
    }
}

/// A page with its text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct WikiPage {
    /// The name.
    pub name: String,
    /// The title.
    pub title: String,
    /// The path of the file in the wiki repository.
    pub path: String,
    /// The blob of the page: hand it back as `expected_sha` to change the page safely.
    pub sha: String,
    /// The size in bytes.
    pub size: u64,
    /// The Markdown text (user content; invalid UTF-8 is replaced).
    pub content: String,
    /// The text was cut at [`MAX_PAGE_BYTES`].
    pub truncated: bool,
    /// The commit of the wiki the page was read at (hexadecimal).
    pub revision: String,
    /// The last commit that changed the page (at `revision`).
    pub last_revision: Option<WikiRevision>,
}

/// The repository of an actor's request, checked for reading the wiki: the unit must be on.
pub(crate) async fn authorize_read(ctx: &Ctx, actor: &Actor, repo: &RepoRef) -> Result<Authorized, Error> {
    let mut resolver = Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), repo).await?;
    resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::read(Unit::Wiki))
        .await
}

/// The repository checked for writing the wiki: the unit, the token's scope, not archived, a user (the
/// commit needs an author).
pub(crate) async fn authorize_write(ctx: &Ctx, actor: &Actor, repo: &RepoRef) -> Result<Authorized, Error> {
    let mut resolver = Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::write(Unit::Wiki))
        .await?;
    if actor.user_id().is_none() && !matches!(actor, Actor::System) {
        return Err(Error::Forbidden);
    }
    actor.require_scope(Scope::Category(Access::Write, Unit::Wiki.scope_category()))?;
    Ok(granted)
}

/// The key of the wiki repository of `repo` for the git layer.
pub(crate) fn key(repo: RepoId) -> i64 {
    cove_git::wiki_key(repo.get())
}

/// Whether the actor may write the wiki of an already authorized repository (for pages that show an edit
/// button).
pub(crate) fn may_write(granted: &Authorized) -> bool {
    granted.level().allows(Unit::Wiki) == Some(Access::Write)
}

/// Maps a failure of the git layer.
pub(crate) fn git_error(repo: RepoId, what: &'static str, error: GitError) -> Error {
    crate::code::git_error(repo, what, error)
}

/// Checks a commit message and gives the default when none was given.
pub(crate) fn message_or(message: Option<&str>, default: String) -> Result<String, Error> {
    match message.map(str::trim).filter(|m| !m.is_empty()) {
        None => Ok(default),
        Some(m) if m.len() > MAX_MESSAGE_BYTES => Err(Error::invalid("message", base_codes::TOO_LONG)),
        Some(m) => Ok(m.to_owned()),
    }
}

/// Whether `text` can be an object id or an abbreviation of one (4 to 64 hexadecimal digits).
pub(crate) fn is_commit_id(text: &str) -> bool {
    (4..=64).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The revision a read asks for: `HEAD` or a commit id.
pub(crate) fn revision_arg(revision: Option<&str>) -> Result<String, Error> {
    match revision.map(str::trim).filter(|r| !r.is_empty()) {
        None => Ok("HEAD".to_owned()),
        Some("HEAD") => Ok("HEAD".to_owned()),
        Some(r) if is_commit_id(r) => Ok(r.to_ascii_lowercase()),
        Some(_) => Err(Error::invalid("revision", base_codes::INVALID)),
    }
}
