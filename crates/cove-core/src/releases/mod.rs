//! Releases (E15.2): a title, Markdown notes and files for a tag. Developer documentation:
//! `docs/dev/releases.md`.
//!
//! | Function | Who may |
//! |---|---|
//! | [`list_releases`], [`get_release`], [`list_unreleased_tags`] | whoever may read the releases unit; **drafts** only whoever may write it (to everyone else a draft does not exist) |
//! | [`create_release`], [`update_release`], [`delete_release`] | whoever may write the releases unit (writers and above; a token needs `write:repository`); refused on archived repositories |
//! | [`upload_release_asset`], [`begin_release_asset`], [`rename_release_asset`], [`delete_release_asset`] | the same |
//!
//! - **A release names a tag.** Creating a published release for a tag that does not exist makes the tag
//!   (lightweight, at `target`: a branch name or a commit id, the default branch when empty) through
//!   [`code_write::create_tag`](crate::code_write::create_tag), so branch protection and the push event
//!   apply. A **draft** may name a tag that is not there yet; it is made when the draft is published. A
//!   tag has at most one release.
//! - **Flags.** `draft` (not public, no events), `prerelease`, and **latest**: the newest published
//!   release that is no pre-release, computed on every read (so deleting or editing releases never leaves
//!   a stale mark).
//! - **Files** are attachments ([`crate::attachments`]) with the release as parent: unique names, at most
//!   [`MAX_FILES_PER_RELEASE`](crate::attachments::MAX_FILES_PER_RELEASE), download counters. Downloads are
//!   as readable as the release.
//! - **Events** (E12.7): [`Event::ReleasePublished`], [`Event::ReleaseUpdated`] (also for changes of the
//!   files of a published release), [`Event::ReleaseDeleted`]. Drafts publish nothing; a published release
//!   that becomes a draft counts as deleted.
//! - **Tags without a release** are listed by [`list_unreleased_tags`], so a releases page can show them.
//! - **Notes.** [`generate_release_notes`] drafts the notes from the merged pull requests and commits since
//!   the previous tag ([`notes`]).
//! - **Archive links**: [`Release::zipball_path`] and [`Release::tarball_path`] use the archive route
//!   ([`crate::archives`]) of the release's tag.

mod notes;

use cove_store::Timestamp;
use cove_store::attachments::{self as attachment_store, AttachmentRow};
use cove_store::ids::{AttachmentId, ReleaseId, RepoId, UserId};
use cove_store::releases::{self as store, ListFilter, NewRelease, ReleaseRow, Update};
use serde::Serialize;

pub use notes::{GenerateNotes, GeneratedNotes, NOTES_MAX_ITEMS, generate_release_notes};

use crate::actor::{Access, Actor, Scope};
use crate::archives::{ArchiveFormat, archive_path};
use crate::attachments::{Attachment, BeginUpload, Upload, UploadFor, begin_upload};
use crate::code::{GIT_TIMEOUT, ListTags, Tag};
use crate::code_write::CreateTag;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, Validation, codes};
use crate::events::{Event, ReleaseChange};
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::access::{Authorized, Db, Resolver, Wanted};
use crate::repos::{RepoRef, Unit};

/// The longest title, in characters.
pub const TITLE_MAX_LEN: usize = 255;

const LIST: &str = "releases";

/// The author of a release.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ReleaseAuthor {
    /// The id.
    pub id: UserId,
    /// The user name.
    pub name: String,
}

/// A release as an actor sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Release {
    /// The id.
    pub id: ReleaseId,
    /// The repository.
    pub repository: RepoId,
    /// The tag.
    pub tag_name: String,
    /// The branch or commit a new tag is (was) made at; the default branch when none was given.
    pub target: String,
    /// The title (user content).
    pub title: String,
    /// The notes in Markdown (user content).
    pub body: String,
    /// A draft: not public.
    pub draft: bool,
    /// Marked as a pre-release.
    pub prerelease: bool,
    /// The newest published release that is no pre-release.
    pub latest: bool,
    /// Who made it; `None` when the account is gone.
    pub author: Option<ReleaseAuthor>,
    /// When it was made.
    pub created_at: Timestamp,
    /// When it was published; `None` for a draft.
    pub published_at: Option<Timestamp>,
    /// The last change.
    pub updated_at: Timestamp,
    /// The commit the tag leads to (hexadecimal); `None` when the tag does not exist yet (a draft) and in
    /// lists.
    pub commit: Option<String>,
    /// The files, oldest first.
    pub assets: Vec<Attachment>,
}

impl Release {
    /// The path of the zip archive of the tag, for the repository `full_name` (`owner/repo`).
    pub fn zipball_path(&self, full_name: &str) -> String {
        archive_path(full_name, &self.tag_name, ArchiveFormat::Zip)
    }

    /// The path of the `.tar.gz` archive of the tag.
    pub fn tarball_path(&self, full_name: &str) -> String {
        archive_path(full_name, &self.tag_name, ArchiveFormat::TarGz)
    }

    /// The path of the download of a file of the release: `/{owner}/{repo}/releases/download/{tag}/{file}`.
    pub fn asset_path(&self, full_name: &str, asset: &Attachment) -> String {
        format!("/{full_name}/releases/download/{}/{}", self.tag_name, asset.name)
    }

    /// The path of the page of the release.
    pub fn page_path(&self, full_name: &str) -> String {
        format!("/{full_name}/releases/tag/{}", self.tag_name)
    }
}

/// Which release a call names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReleaseSelector {
    /// By id.
    Id(ReleaseId),
    /// By tag.
    Tag(String),
    /// The latest release.
    Latest,
}

/// Which drafts a list shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Drafts {
    /// No drafts.
    #[default]
    Hide,
    /// Published releases and drafts (drafts only for writers).
    Include,
    /// Only drafts (writers only; nothing for everyone else).
    Only,
}

/// Input of [`list_releases`].
#[derive(Clone, Debug)]
pub struct ListReleases {
    /// The repository.
    pub repo: RepoRef,
    /// Which drafts.
    pub drafts: Drafts,
    /// `Some(true)`: only pre-releases; `Some(false)`: no pre-releases; `None`: both.
    pub prerelease: Option<bool>,
    /// The page.
    pub page: PageRequest,
}

/// Input of [`create_release`].
#[derive(Clone, Debug)]
pub struct CreateRelease {
    /// The repository.
    pub repo: RepoRef,
    /// The tag; created at `target` when it does not exist.
    pub tag_name: String,
    /// The branch or commit a new tag is made at; the default branch when absent.
    pub target: Option<String>,
    /// The title; the tag name when absent or blank.
    pub title: Option<String>,
    /// The notes in Markdown.
    pub body: Option<String>,
    /// Save as a draft: not public, no tag made yet.
    pub draft: bool,
    /// Mark as a pre-release.
    pub prerelease: bool,
}

/// Input of [`update_release`]: the fields to change.
#[derive(Clone, Debug)]
pub struct UpdateRelease {
    /// The repository.
    pub repo: RepoRef,
    /// The release.
    pub release: ReleaseId,
    /// A new tag; only a draft may change it.
    pub tag_name: Option<String>,
    /// A new target for the tag a draft will make.
    pub target: Option<String>,
    /// A new title.
    pub title: Option<String>,
    /// New notes.
    pub body: Option<String>,
    /// `Some(false)` publishes a draft; `Some(true)` makes a published release a draft again.
    pub draft: Option<bool>,
    /// Pre-release or not.
    pub prerelease: Option<bool>,
}

/// Input of [`delete_release`].
#[derive(Clone, Debug)]
pub struct DeleteRelease {
    /// The repository.
    pub repo: RepoRef,
    /// The release.
    pub release: ReleaseId,
    /// Delete the tag as well.
    pub delete_tag: bool,
}

fn writes(granted: &Authorized) -> bool {
    granted.level().allows(Unit::Releases) == Some(Access::Write)
}

/// The repository checked for reading releases.
async fn authorize_read(ctx: &Ctx, actor: &Actor, repo: &RepoRef) -> Result<Authorized, Error> {
    let mut resolver = Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), repo).await?;
    resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::read(Unit::Releases))
        .await
}

/// The repository checked for writing releases: the unit, the token's scope, not archived.
async fn authorize_write(ctx: &Ctx, actor: &Actor, repo: &RepoRef) -> Result<Authorized, Error> {
    let mut resolver = Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::write(Unit::Releases))
        .await?;
    if actor.user_id().is_none() && !matches!(actor, Actor::System) {
        return Err(Error::Forbidden);
    }
    actor.require_scope(Scope::Category(Access::Write, Unit::Releases.scope_category()))?;
    Ok(granted)
}

fn check_tag(v: &mut Validation, tag: &str) {
    v.check("tag_name", crate::repos::rules::check_branch(tag));
}

fn check_revision(v: &mut Validation, field: &'static str, rev: &str) {
    if rev.trim().is_empty() || rev.len() > 1024 || rev.contains('\0') {
        v.check(field, Err(codes::INVALID));
    }
}

fn check_title(v: &mut Validation, title: &str) {
    if title.chars().count() > TITLE_MAX_LEN {
        v.check("title", Err(codes::TOO_LONG));
    } else if title.chars().any(char::is_control) {
        v.check("title", Err(codes::INVALID));
    }
}

fn assemble(
    row: ReleaseRow,
    default_branch: &str,
    latest: Option<ReleaseId>,
    assets: Vec<AttachmentRow>,
    commit: Option<String>,
) -> Release {
    Release {
        id: row.id,
        repository: row.repository_id,
        tag_name: row.tag_name,
        target: if row.target.is_empty() {
            default_branch.to_owned()
        } else {
            row.target
        },
        title: row.title,
        body: row.body,
        draft: row.is_draft,
        prerelease: row.is_prerelease,
        latest: latest == Some(row.id),
        author: row.author_id.map(|id| ReleaseAuthor {
            id,
            name: row.author_name.unwrap_or_default(),
        }),
        created_at: row.created_at,
        published_at: row.published_at,
        updated_at: row.updated_at,
        commit,
        assets: assets.into_iter().map(Attachment::from).collect(),
    }
}

/// The commit a tag leads to, `None` when there is no such tag.
async fn tag_commit(ctx: &Ctx, repo: RepoId, tag: &str) -> Result<Option<String>, Error> {
    match ctx
        .repos()
        .resolve_revision(
            repo.get(),
            &format!("refs/tags/{tag}"),
            library_deadline(GIT_TIMEOUT),
        )
        .await
    {
        Ok(found) => Ok(Some(found.commit.to_hex())),
        Err(cove_git::GitError::RevisionNotFound) => Ok(None),
        Err(error) => Err(crate::code::git_error(repo, "resolve a release tag", error)),
    }
}

/// Makes the tag of a release that is published now, unless it exists.
async fn ensure_tag(
    ctx: &Ctx,
    actor: &Actor,
    granted: &Authorized,
    tag: &str,
    target: &str,
) -> Result<(), Error> {
    let repo = granted.row().id;
    if tag_commit(ctx, repo, tag).await?.is_some() {
        return Ok(());
    }
    let target = if target.is_empty() {
        granted.row().default_branch.clone()
    } else {
        target.to_owned()
    };
    crate::code_write::create_tag(
        ctx,
        actor,
        CreateTag {
            repo: RepoRef::Id(repo),
            name: tag.to_owned(),
            target: Some(target),
            message: None,
        },
    )
    .await
    .map(|_| ())
}

fn release_conflict(error: cove_store::StoreError) -> Error {
    if error.is_conflict() {
        Error::conflict(codes::RELEASE_EXISTS)
    } else {
        error.into()
    }
}

/// Lists the releases of a repository, newest first, with their files.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` as for reading the releases; `Invalid` on `cursor`.
pub async fn list_releases(ctx: &Ctx, actor: &Actor, input: ListReleases) -> Result<Page<Release>, Error> {
    let granted = authorize_read(ctx, actor, &input.repo).await?;
    let repo = granted.row().id;
    let may_see_drafts = writes(&granted);
    let (drafts, only_drafts) = match (input.drafts, may_see_drafts) {
        (Drafts::Include, true) => (true, false),
        (Drafts::Only, true) => (true, true),
        (Drafts::Only, false) => {
            return Ok(Page {
                items: Vec::new(),
                next_cursor: None,
            });
        }
        (Drafts::Hide | Drafts::Include, _) => (false, false),
    };
    let key: Option<(i64, i64)> = input.page.cursor.as_ref().map(|c| c.decode(LIST)).transpose()?;
    let after = key.map(|(millis, id)| (Timestamp::from_unix_millis(millis), id));
    let limit = input.page.limit();
    let rows = store::list(
        ctx.store().reader(),
        repo,
        ListFilter {
            drafts,
            prerelease: input.prerelease,
            only_drafts,
        },
        after,
        limit + 1,
    )
    .await?;
    let latest = store::latest_id(ctx.store().reader(), repo).await?;
    let shown: Vec<_> = rows.iter().take(limit as usize).map(|r| r.id).collect();
    let mut assets = attachment_store::list_for_releases(
        ctx.store().reader(),
        &shown,
        limit * crate::attachments::MAX_FILES_PER_RELEASE,
    )
    .await?;
    let default_branch = granted.row().default_branch.clone();
    Ok(Page::from_probe(
        rows,
        limit,
        |row| Cursor::encode(LIST, &(row.created_at.as_unix_millis(), row.id.get())),
        |row| {
            let (mine, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut assets)
                .into_iter()
                .partition(|a| a.release_id == Some(row.id));
            assets = rest;
            assemble(row, &default_branch, latest, mine, None)
        },
    ))
}

/// One release, with its files and the commit of its tag.
///
/// Errors: `NotFound` (also a draft the actor may not see, an unknown tag), `Unauthenticated`,
/// `Forbidden`.
pub async fn get_release(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    which: ReleaseSelector,
) -> Result<Release, Error> {
    let granted = authorize_read(ctx, actor, &repo).await?;
    let repo_id = granted.row().id;
    let reader = ctx.store().reader();
    let row = match &which {
        ReleaseSelector::Id(id) => store::get(reader, repo_id, *id).await?,
        ReleaseSelector::Tag(tag) => store::get_by_tag(reader, repo_id, tag).await?,
        ReleaseSelector::Latest => store::latest(reader, repo_id).await?,
    }
    .ok_or(Error::NotFound)?;
    if row.is_draft && !writes(&granted) {
        return Err(Error::NotFound);
    }
    let latest = store::latest_id(reader, repo_id).await?;
    let assets =
        attachment_store::list_for_release(reader, row.id, crate::attachments::MAX_FILES_PER_RELEASE).await?;
    let commit = tag_commit(ctx, repo_id, &row.tag_name).await?;
    Ok(assemble(
        row,
        &granted.row().default_branch,
        latest,
        assets,
        commit,
    ))
}

/// The tags of a repository that have no release (drafts do not count as releases here for readers),
/// in byte order of their names. At most `limit` per page; a page may need several rounds of the tag
/// list, each bounded.
///
/// Errors: as [`list_releases`].
pub async fn list_unreleased_tags(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    page: PageRequest,
) -> Result<Page<Tag>, Error> {
    let granted = authorize_read(ctx, actor, &repo).await?;
    let repo_id = granted.row().id;
    let drafts = writes(&granted);
    let limit = page.limit() as usize;
    let mut cursor = page.cursor.clone();
    let mut found: Vec<Tag> = Vec::new();
    let mut next = None;
    for _round in 0..5 {
        let tags = crate::code::list_tags(
            ctx,
            actor,
            ListTags {
                repo: RepoRef::Id(repo_id),
                query: None,
                divergence: false,
                page: PageRequest {
                    cursor: cursor.take(),
                    limit: Some(page.limit()),
                },
            },
        )
        .await?;
        let names: Vec<String> = tags.items.iter().map(|t| t.name.clone()).collect();
        let taken = store::tags_with_release(ctx.store().reader(), repo_id, &names, drafts).await?;
        found.extend(tags.items.into_iter().filter(|tag| !taken.contains(&tag.name)));
        next = tags.next_cursor.clone();
        cursor = tags.next_cursor;
        if found.len() >= limit || cursor.is_none() {
            break;
        }
    }
    if found.len() > limit {
        found.truncate(limit);
        next = found.last().map(|t| Cursor::encode("tags", &t.name));
    }
    Ok(Page {
        items: found,
        next_cursor: next,
    })
}

fn change_of(row: &ReleaseRow) -> ReleaseChange {
    ReleaseChange::new(
        row.repository_id,
        row.id,
        &row.tag_name,
        row.is_draft,
        row.is_prerelease,
    )
}

/// Creates a release.
///
/// Errors: the access check of [`authorize_write`] (`NotFound`, `Unauthenticated`, `Forbidden`, `Conflict`
/// [`codes::REPOSITORY_ARCHIVED`]); `Invalid` on `tag_name`, `target` (`unknown`), `title`, `body`;
/// `Conflict` [`codes::RELEASE_EXISTS`]. Publishes [`Event::ReleasePublished`] unless it is a draft.
pub async fn create_release(ctx: &Ctx, actor: &Actor, input: CreateRelease) -> Result<Release, Error> {
    let granted = authorize_write(ctx, actor, &input.repo).await?;
    let repo = granted.row().id;
    let title = input
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or(&input.tag_name)
        .to_owned();
    let body = input.body.clone().unwrap_or_default();
    let target = input.target.clone().unwrap_or_default();
    let mut v = Validation::new();
    check_tag(&mut v, &input.tag_name);
    check_title(&mut v, &title);
    v.check("body", crate::issues::check_body(&body));
    if input.target.is_some() {
        check_revision(&mut v, "target", &target);
    }
    v.finish()?;
    if store::get_by_tag(ctx.store().reader(), repo, &input.tag_name)
        .await?
        .is_some()
    {
        return Err(Error::conflict(codes::RELEASE_EXISTS));
    }
    if !input.draft {
        ensure_tag(ctx, actor, &granted, &input.tag_name, &target).await?;
    }
    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    let id = store::insert(
        uow.tx(),
        &NewRelease {
            repository_id: repo,
            tag_name: &input.tag_name,
            target: &target,
            title: &title,
            body: &body,
            is_draft: input.draft,
            is_prerelease: input.prerelease,
            author_id: actor.user_id(),
            now,
        },
    )
    .await
    .map_err(release_conflict)?;
    let row = store::get(uow.tx(), repo, id).await?.ok_or(Error::Internal)?;
    if !row.is_draft {
        uow.publish(Event::ReleasePublished(change_of(&row)));
    }
    uow.commit().await?;
    get_release(ctx, actor, RepoRef::Id(repo), ReleaseSelector::Id(id)).await
}

/// Changes a release. A draft that is published gets its tag then; a published release keeps its tag.
///
/// Errors: as [`create_release`]; `Invalid` on `tag_name` (`invalid` for a published release),
/// `NotFound` for an unknown release. Publishes [`Event::ReleasePublished`] when a draft is published,
/// [`Event::ReleaseUpdated`] when a published release changed, [`Event::ReleaseDeleted`] when a published
/// release becomes a draft.
pub async fn update_release(ctx: &Ctx, actor: &Actor, input: UpdateRelease) -> Result<Release, Error> {
    let granted = authorize_write(ctx, actor, &input.repo).await?;
    let repo = granted.row().id;
    let current = store::get(ctx.store().reader(), repo, input.release)
        .await?
        .ok_or(Error::NotFound)?;
    let tag_name = input.tag_name.clone().unwrap_or_else(|| current.tag_name.clone());
    let target = input.target.clone().unwrap_or_else(|| current.target.clone());
    let title = match input.title.as_deref().map(str::trim) {
        Some("") => tag_name.clone(),
        Some(title) => title.to_owned(),
        None => current.title.clone(),
    };
    let body = input.body.clone().unwrap_or_else(|| current.body.clone());
    let draft = input.draft.unwrap_or(current.is_draft);
    let prerelease = input.prerelease.unwrap_or(current.is_prerelease);
    let mut v = Validation::new();
    check_tag(&mut v, &tag_name);
    check_title(&mut v, &title);
    v.check("body", crate::issues::check_body(&body));
    if input.target.is_some() {
        check_revision(&mut v, "target", &target);
    }
    if tag_name != current.tag_name && !current.is_draft {
        v.check("tag_name", Err(codes::INVALID));
    }
    v.finish()?;
    if tag_name != current.tag_name
        && store::get_by_tag(ctx.store().reader(), repo, &tag_name)
            .await?
            .is_some()
    {
        return Err(Error::conflict(codes::RELEASE_EXISTS));
    }
    if !draft {
        ensure_tag(ctx, actor, &granted, &tag_name, &target).await?;
    }
    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    store::update(
        uow.tx(),
        current.id,
        &Update {
            tag_name: &tag_name,
            target: &target,
            title: &title,
            body: &body,
            is_draft: draft,
            is_prerelease: prerelease,
            now,
        },
    )
    .await
    .map_err(release_conflict)?;
    let row = store::get(uow.tx(), repo, current.id)
        .await?
        .ok_or(Error::Internal)?;
    match (current.is_draft, row.is_draft) {
        (true, false) => uow.publish(Event::ReleasePublished(change_of(&row))),
        (false, false) => uow.publish(Event::ReleaseUpdated(change_of(&row))),
        (false, true) => uow.publish(Event::ReleaseDeleted(change_of(&current))),
        (true, true) => {}
    }
    uow.commit().await?;
    get_release(ctx, actor, RepoRef::Id(repo), ReleaseSelector::Id(current.id)).await
}

/// Deletes a release with its files; the tag stays unless `delete_tag` asks for it.
///
/// Errors: as [`update_release`]. Publishes [`Event::ReleaseDeleted`] for a published release.
pub async fn delete_release(ctx: &Ctx, actor: &Actor, input: DeleteRelease) -> Result<(), Error> {
    let granted = authorize_write(ctx, actor, &input.repo).await?;
    let repo = granted.row().id;
    let mut uow = ctx.write(actor).await?;
    let row = store::get(uow.tx(), repo, input.release)
        .await?
        .ok_or(Error::NotFound)?;
    store::delete(uow.tx(), row.id).await?;
    if !row.is_draft {
        uow.publish(Event::ReleaseDeleted(change_of(&row)));
    }
    uow.commit().await?;
    if input.delete_tag {
        match crate::code_write::delete_tag(
            ctx,
            actor,
            crate::code_write::DeleteTag {
                repo: RepoRef::Id(repo),
                name: row.tag_name.clone(),
                expected: None,
            },
        )
        .await
        {
            Ok(_) | Err(Error::Invalid { .. } | Error::NotFound) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// The release a call works on, checked: it exists in the repository.
async fn release_row(ctx: &Ctx, repo: RepoId, release: ReleaseId) -> Result<ReleaseRow, Error> {
    store::get(ctx.store().reader(), repo, release)
        .await?
        .ok_or(Error::NotFound)
}

/// Counts a change of the files of a published release as an update of the release.
async fn files_changed(ctx: &Ctx, actor: &Actor, row: &ReleaseRow) -> Result<(), Error> {
    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    touch_release(&mut uow, row, now).await?;
    if !row.is_draft {
        uow.publish(Event::ReleaseUpdated(change_of(row)));
    }
    uow.commit().await?;
    Ok(())
}

async fn touch_release(
    uow: &mut crate::uow::UnitOfWork,
    row: &ReleaseRow,
    now: Timestamp,
) -> Result<(), Error> {
    store::update(
        uow.tx(),
        row.id,
        &Update {
            tag_name: &row.tag_name,
            target: &row.target,
            title: &row.title,
            body: &row.body,
            is_draft: row.is_draft,
            is_prerelease: row.is_prerelease,
            now,
        },
    )
    .await?;
    Ok(())
}

/// An upload of a file of a release in progress ([`begin_release_asset`]).
pub struct ReleaseAssetUpload {
    inner: Upload,
    ctx: Ctx,
    actor: Actor,
    release: ReleaseRow,
}

impl std::fmt::Debug for ReleaseAssetUpload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReleaseAssetUpload").finish_non_exhaustive()
    }
}

impl ReleaseAssetUpload {
    /// Adds a chunk (see [`Upload::write`]).
    pub async fn write(&mut self, chunk: &[u8]) -> Result<(), Error> {
        self.inner.write(chunk).await
    }

    /// Stops and removes what was staged.
    pub async fn abort(self) {
        self.inner.abort().await;
    }

    /// Completes the upload: the file belongs to the release.
    ///
    /// Errors: as [`Upload::finish`].
    pub async fn finish(self) -> Result<Attachment, Error> {
        let attachment = self.inner.finish().await?;
        files_changed(&self.ctx, &self.actor, &self.release).await?;
        Ok(attachment)
    }
}

/// Starts the upload of a file of a release. Whoever may write the releases.
///
/// Errors: as [`create_release`]; `NotFound` for an unknown release; `Invalid` on `name`.
pub async fn begin_release_asset(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    release: ReleaseId,
    name: &str,
    content_type: Option<String>,
) -> Result<ReleaseAssetUpload, Error> {
    let granted = authorize_write(ctx, actor, &repo).await?;
    let row = release_row(ctx, granted.row().id, release).await?;
    let inner = begin_upload(
        ctx,
        actor,
        BeginUpload {
            repo: RepoRef::Id(granted.row().id),
            purpose: UploadFor::Release(release),
            name: name.to_owned(),
            content_type,
        },
    )
    .await?;
    Ok(ReleaseAssetUpload {
        inner,
        ctx: ctx.clone(),
        actor: actor.clone(),
        release: row,
    })
}

/// Uploads a file of a release from memory.
///
/// Errors: as [`begin_release_asset`] and [`Upload::finish`].
pub async fn upload_release_asset(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    release: ReleaseId,
    name: &str,
    content_type: Option<String>,
    content: &[u8],
) -> Result<Attachment, Error> {
    let mut upload = begin_release_asset(ctx, actor, repo, release, name, content_type).await?;
    upload.write(content).await?;
    upload.finish().await
}

/// One file of a release.
///
/// Errors: as [`get_release`]; `NotFound` when the release has no such file.
pub async fn get_release_asset(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    release: ReleaseId,
    asset: AttachmentId,
) -> Result<Attachment, Error> {
    let granted = authorize_read(ctx, actor, &repo).await?;
    let row = release_row(ctx, granted.row().id, release).await?;
    if row.is_draft && !writes(&granted) {
        return Err(Error::NotFound);
    }
    let found = attachment_store::get(ctx.store().reader(), asset)
        .await?
        .filter(|a| a.release_id == Some(release))
        .ok_or(Error::NotFound)?;
    Ok(found.into())
}

/// Renames a file of a release.
///
/// Errors: as [`begin_release_asset`]; `Invalid` on `name`; `Conflict` [`codes::ATTACHMENT_EXISTS`].
pub async fn rename_release_asset(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    release: ReleaseId,
    asset: AttachmentId,
    name: &str,
) -> Result<Attachment, Error> {
    let granted = authorize_write(ctx, actor, &repo).await?;
    let row = release_row(ctx, granted.row().id, release).await?;
    let name =
        crate::attachments::clean_file_name(name).ok_or_else(|| Error::invalid("name", codes::INVALID))?;
    let files = attachment_store::list_for_release(
        ctx.store().reader(),
        release,
        crate::attachments::MAX_FILES_PER_RELEASE,
    )
    .await?;
    let found = files.iter().find(|a| a.id == asset).ok_or(Error::NotFound)?;
    if files.iter().any(|a| a.name == name && a.id != asset) {
        return Err(Error::conflict(codes::ATTACHMENT_EXISTS));
    }
    if found.name != name {
        let mut uow = ctx.write(actor).await?;
        attachment_store::rename(uow.tx(), asset, &name).await?;
        uow.commit().await?;
        files_changed(ctx, actor, &row).await?;
    }
    get_release_asset(ctx, actor, RepoRef::Id(granted.row().id), release, asset).await
}

/// Deletes a file of a release.
///
/// Errors: as [`begin_release_asset`]; `NotFound` when the release has no such file.
pub async fn delete_release_asset(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    release: ReleaseId,
    asset: AttachmentId,
) -> Result<(), Error> {
    let granted = authorize_write(ctx, actor, &repo).await?;
    let row = release_row(ctx, granted.row().id, release).await?;
    attachment_store::get(ctx.store().reader(), asset)
        .await?
        .filter(|a| a.release_id == Some(release))
        .ok_or(Error::NotFound)?;
    let mut uow = ctx.write(actor).await?;
    attachment_store::delete(uow.tx(), asset).await?;
    uow.commit().await?;
    files_changed(ctx, actor, &row).await
}

/// Whether `actor` may write the releases of `repo` (create, edit, delete, see drafts). `false` when the
/// repository cannot be seen. Pages use it to show their buttons; the services check again.
pub async fn can_write_releases(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> bool {
    authorize_read(ctx, actor, &repo)
        .await
        .map(|granted| writes(&granted))
        .unwrap_or(false)
}

/// The number of releases of a repository, counted up to 1000, for pages that show a counter.
pub async fn count_releases(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<u32, Error> {
    let granted = authorize_read(ctx, actor, &repo).await?;
    let n = store::count_capped(ctx.store().reader(), granted.row().id, 1000).await?;
    Ok(u32::try_from(n).unwrap_or(1000))
}
