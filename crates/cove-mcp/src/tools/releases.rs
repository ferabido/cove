//! The `releases` toolset (E15.2, E15.4): releases of a repository, their files, tags without a release
//! and generated release notes, over `cove_core::releases`. The rules (who sees drafts, tag creation,
//! events) are in the service; the tools translate. Titles, notes and file names are user content and
//! come back as delimited data.

use base64ct::{Base64, Encoding};
use cove_core::attachments::Attachment;
use cove_core::releases::{
    self, CreateRelease, DeleteRelease, Drafts, GenerateNotes, ListReleases, Release, ReleaseSelector,
    UpdateRelease,
};
use cove_core::repos::RepoRef;
use cove_core::{Access, PageRequest, Scope, ScopeCategory};
use cove_core::{AttachmentId, ReleaseId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::code::TagView;
use crate::tools::shared::{RepositoryArg, check_confirm};

const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Repository)];
const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Repository)];

/// The most bytes of release notes a tool result carries.
const BODY_BYTES: usize = 64 * 1024;

/// `list_releases`.
pub const LIST_RELEASES: ToolSpec = ToolSpec {
    name: "list_releases",
    title: "List releases",
    description: "List the releases of a repository you may read, newest first, one page at a time, with their files. Drafts are included only with include_drafts and only for people who may write releases.",
    toolset: "releases",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `get_release`.
pub const GET_RELEASE: ToolSpec = ToolSpec {
    name: "get_release",
    title: "Get a release",
    description: "Read one release by id, by tag name, or the latest one (the newest published release that is no pre-release). Includes the notes, the files with download counts and the commit of the tag.",
    toolset: "releases",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `create_release`.
pub const CREATE_RELEASE: ToolSpec = ToolSpec {
    name: "create_release",
    title: "Create a release",
    description: "Create a release for a tag. A tag that does not exist is made at target (a branch or commit; the default branch when omitted). A draft is not public and makes no tag until it is published. Needs write access to the releases of the repository. A token needs write:repository.",
    toolset: "releases",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `update_release`.
pub const UPDATE_RELEASE: ToolSpec = ToolSpec {
    name: "update_release",
    title: "Update a release",
    description: "Change a release: title, notes, pre-release flag, or publish a draft (draft false). The tag name can change only while it is a draft. Omitted fields stay as they are.",
    toolset: "releases",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `delete_release`.
pub const DELETE_RELEASE: ToolSpec = ToolSpec {
    name: "delete_release",
    title: "Delete a release",
    description: "Delete a release and its files. The tag stays unless delete_tag is true. Give confirm with the release id as text. Nothing restores it.",
    toolset: "releases",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `upload_release_asset`.
pub const UPLOAD_RELEASE_ASSET: ToolSpec = ToolSpec {
    name: "upload_release_asset",
    title: "Upload a release file",
    description: "Add a file to a release from content (text) or content_base64 (binary). The name must be unique within the release; at most 100 files per release and the instance upload limit apply.",
    toolset: "releases",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `delete_release_asset`.
pub const DELETE_RELEASE_ASSET: ToolSpec = ToolSpec {
    name: "delete_release_asset",
    title: "Delete a release file",
    description: "Remove a file from a release. Give confirm with the file id as text. Nothing restores it.",
    toolset: "releases",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `list_unreleased_tags`.
pub const LIST_UNRELEASED_TAGS: ToolSpec = ToolSpec {
    name: "list_unreleased_tags",
    title: "List tags without a release",
    description: "List the tags of a repository that have no release yet, one page at a time.",
    toolset: "releases",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `generate_release_notes`.
pub const GENERATE_RELEASE_NOTES: ToolSpec = ToolSpec {
    name: "generate_release_notes",
    title: "Generate release notes",
    description: "Draft Markdown release notes for a tag from the merged pull requests and the commits since the previous tag (or previous_tag). Returns text only; nothing is saved. Pass the notes to create_release or update_release.",
    toolset: "releases",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(LIST_RELEASES, list_releases)
        .add(GET_RELEASE, get_release)
        .add(CREATE_RELEASE, create_release)
        .add(UPDATE_RELEASE, update_release)
        .add(DELETE_RELEASE, delete_release)
        .add(UPLOAD_RELEASE_ASSET, upload_release_asset)
        .add(DELETE_RELEASE_ASSET, delete_release_asset)
        .add(LIST_UNRELEASED_TAGS, list_unreleased_tags)
        .add(GENERATE_RELEASE_NOTES, generate_release_notes);
}

/// A file of a release or of an issue.
#[derive(Debug, Serialize, JsonSchema)]
pub struct AssetView {
    /// The id.
    pub id: i64,
    /// The name in URLs: `/attachments/{uuid}`.
    pub uuid: String,
    /// The file name (user content).
    pub name: Untrusted,
    /// The media type.
    pub content_type: String,
    /// The size in bytes.
    pub size: u64,
    /// How often a release file was downloaded.
    pub download_count: u64,
    /// The path of the file on the instance.
    pub path: String,
    /// When it was uploaded (RFC 3339, UTC).
    pub created_at: String,
}

impl ToolOutput for AssetView {}

impl From<Attachment> for AssetView {
    fn from(a: Attachment) -> AssetView {
        AssetView {
            id: a.id.get(),
            path: a.path(),
            name: Untrusted::new(a.name),
            uuid: a.uuid,
            content_type: a.content_type,
            size: a.size,
            download_count: a.download_count,
            created_at: a.created_at.to_string(),
        }
    }
}

/// A release.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ReleaseView {
    /// The id.
    pub id: i64,
    /// The tag.
    pub tag_name: String,
    /// The branch or commit a new tag is made at.
    pub target: String,
    /// The title (user content).
    pub title: Untrusted,
    /// The notes in Markdown (user content).
    pub body: Untrusted,
    /// A draft: not public.
    pub draft: bool,
    /// Marked as a pre-release.
    pub prerelease: bool,
    /// The newest published release that is no pre-release.
    pub latest: bool,
    /// The author's user name, when the account exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// When it was made (RFC 3339, UTC).
    pub created_at: String,
    /// When it was published; absent for a draft.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    /// The commit the tag leads to; absent when the tag does not exist yet and in lists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// The path of the zip archive of the tag.
    pub zipball: String,
    /// The path of the `.tar.gz` archive of the tag.
    pub tarball: String,
    /// The files.
    pub assets: Vec<AssetView>,
}

impl ToolOutput for ReleaseView {}

fn view(release: Release, full_name: &str) -> ReleaseView {
    ReleaseView {
        id: release.id.get(),
        zipball: release.zipball_path(full_name),
        tarball: release.tarball_path(full_name),
        tag_name: release.tag_name,
        target: release.target,
        title: Untrusted::new(release.title),
        body: Untrusted::bounded(&release.body, BODY_BYTES),
        draft: release.draft,
        prerelease: release.prerelease,
        latest: release.latest,
        author: release.author.map(|a| a.name),
        created_at: release.created_at.to_string(),
        published_at: release.published_at.map(|t| t.to_string()),
        commit: release.commit,
        assets: release.assets.into_iter().map(AssetView::from).collect(),
    }
}

async fn full_name(call: &ToolCall, repo: &RepoRef) -> Result<String, ToolError> {
    Ok(
        cove_core::repos::get_repository(call.ctx(), call.actor(), repo.clone())
            .await?
            .full_name,
    )
}

/// Input of `list_releases`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListReleasesInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// Include drafts (only people who may write releases see any).
    #[serde(default)]
    pub include_drafts: bool,
    /// Only pre-releases (true) or none (false); both when omitted.
    #[serde(default)]
    pub prerelease: Option<bool>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most releases on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

async fn list_releases(call: ToolCall, input: ListReleasesInput) -> Result<Listing<ReleaseView>, ToolError> {
    let repo = RepoRef::from(input.repository);
    let name = full_name(&call, &repo).await?;
    let drafts = if input.include_drafts {
        Drafts::Include
    } else {
        Drafts::Hide
    };
    let prerelease = input.prerelease;
    call.page(
        input.cursor,
        input.limit,
        |page: PageRequest| {
            releases::list_releases(
                call.ctx(),
                call.actor(),
                ListReleases {
                    repo: repo.clone(),
                    drafts,
                    prerelease,
                    page,
                },
            )
        },
        |release| view(release, &name),
    )
    .await
}

/// Input of `get_release`: exactly one of `id`, `tag` or `latest`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetReleaseInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The release id.
    #[serde(default)]
    pub id: Option<i64>,
    /// The tag name.
    #[serde(default)]
    pub tag: Option<String>,
    /// The latest release.
    #[serde(default)]
    pub latest: bool,
}

async fn get_release(call: ToolCall, input: GetReleaseInput) -> Result<ReleaseView, ToolError> {
    let which = match (input.id, input.tag, input.latest) {
        (Some(id), None, false) => ReleaseSelector::Id(ReleaseId::new(id)),
        (None, Some(tag), false) => ReleaseSelector::Tag(tag),
        (None, None, true) => ReleaseSelector::Latest,
        _ => {
            return Err(
                ToolError::invalid("id", "invalid").with_message("Give exactly one of id, tag or latest.")
            );
        }
    };
    let repo = RepoRef::from(input.repository);
    let name = full_name(&call, &repo).await?;
    let release = releases::get_release(call.ctx(), call.actor(), repo, which).await?;
    Ok(view(release, &name))
}

/// Input of `create_release`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateReleaseInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The tag name.
    pub tag_name: String,
    /// The branch or commit a new tag is made at; the default branch when omitted.
    #[serde(default)]
    pub target: Option<String>,
    /// The title; the tag name when omitted.
    #[serde(default)]
    pub title: Option<String>,
    /// The notes in Markdown.
    #[serde(default)]
    pub body: Option<String>,
    /// Save as a draft.
    #[serde(default)]
    pub draft: bool,
    /// Mark as a pre-release.
    #[serde(default)]
    pub prerelease: bool,
}

async fn create_release(call: ToolCall, input: CreateReleaseInput) -> Result<ReleaseView, ToolError> {
    let repo = RepoRef::from(input.repository);
    let release = releases::create_release(
        call.ctx(),
        call.actor(),
        CreateRelease {
            repo: repo.clone(),
            tag_name: input.tag_name,
            target: input.target,
            title: input.title,
            body: input.body,
            draft: input.draft,
            prerelease: input.prerelease,
        },
    )
    .await?;
    Ok(view(release, &full_name(&call, &repo).await?))
}

/// Input of `update_release`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateReleaseInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The release id.
    pub id: i64,
    /// A new tag name (drafts only).
    #[serde(default)]
    pub tag_name: Option<String>,
    /// A new target for the tag a draft will make.
    #[serde(default)]
    pub target: Option<String>,
    /// A new title.
    #[serde(default)]
    pub title: Option<String>,
    /// New notes.
    #[serde(default)]
    pub body: Option<String>,
    /// false publishes a draft; true makes a published release a draft again.
    #[serde(default)]
    pub draft: Option<bool>,
    /// Pre-release or not.
    #[serde(default)]
    pub prerelease: Option<bool>,
}

async fn update_release(call: ToolCall, input: UpdateReleaseInput) -> Result<ReleaseView, ToolError> {
    let repo = RepoRef::from(input.repository);
    let release = releases::update_release(
        call.ctx(),
        call.actor(),
        UpdateRelease {
            repo: repo.clone(),
            release: ReleaseId::new(input.id),
            tag_name: input.tag_name,
            target: input.target,
            title: input.title,
            body: input.body,
            draft: input.draft,
            prerelease: input.prerelease,
        },
    )
    .await?;
    Ok(view(release, &full_name(&call, &repo).await?))
}

/// What a delete tool did.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ReleaseDeleted {
    /// The id of what was deleted.
    pub id: i64,
    /// What happened.
    pub message: String,
}

impl ToolOutput for ReleaseDeleted {}

/// Input of `delete_release`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteReleaseInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The release id.
    pub id: i64,
    /// Delete the tag as well.
    #[serde(default)]
    pub delete_tag: bool,
    /// The release id as text, to confirm which release goes. A wrong value changes nothing.
    pub confirm: String,
}

async fn delete_release(call: ToolCall, input: DeleteReleaseInput) -> Result<ReleaseDeleted, ToolError> {
    check_confirm(&input.confirm, &input.id.to_string())?;
    releases::delete_release(
        call.ctx(),
        call.actor(),
        DeleteRelease {
            repo: input.repository.into(),
            release: ReleaseId::new(input.id),
            delete_tag: input.delete_tag,
        },
    )
    .await?;
    Ok(ReleaseDeleted {
        id: input.id,
        message: if input.delete_tag {
            "The release and its tag were deleted.".into()
        } else {
            "The release was deleted; the tag stays.".into()
        },
    })
}

/// Input of `upload_release_asset`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UploadReleaseAssetInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The release id.
    pub release: i64,
    /// The file name.
    pub name: String,
    /// The content as text (UTF-8). Give this or content_base64.
    #[serde(default)]
    pub content: Option<String>,
    /// The content as base64 (standard alphabet), for binary files.
    #[serde(default)]
    pub content_base64: Option<String>,
    /// The media type; guessed from the name when omitted.
    #[serde(default)]
    pub content_type: Option<String>,
}

async fn upload_release_asset(
    call: ToolCall,
    input: UploadReleaseAssetInput,
) -> Result<AssetView, ToolError> {
    let bytes = match (input.content, input.content_base64) {
        (Some(_), Some(_)) | (None, None) => {
            return Err(ToolError::invalid("content", "invalid")
                .with_message("Give either content or content_base64."));
        }
        (Some(text), None) => text.into_bytes(),
        (None, Some(b64)) => {
            Base64::decode_vec(b64.trim()).map_err(|_| ToolError::invalid("content_base64", "invalid"))?
        }
    };
    let asset = releases::upload_release_asset(
        call.ctx(),
        call.actor(),
        input.repository.into(),
        ReleaseId::new(input.release),
        &input.name,
        input.content_type,
        &bytes,
    )
    .await?;
    Ok(asset.into())
}

/// Input of `delete_release_asset`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteReleaseAssetInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The release id.
    pub release: i64,
    /// The file id.
    pub asset: i64,
    /// The file id as text, to confirm which file goes. A wrong value changes nothing.
    pub confirm: String,
}

async fn delete_release_asset(
    call: ToolCall,
    input: DeleteReleaseAssetInput,
) -> Result<ReleaseDeleted, ToolError> {
    check_confirm(&input.confirm, &input.asset.to_string())?;
    releases::delete_release_asset(
        call.ctx(),
        call.actor(),
        input.repository.into(),
        ReleaseId::new(input.release),
        AttachmentId::new(input.asset),
    )
    .await?;
    Ok(ReleaseDeleted {
        id: input.asset,
        message: "The file was removed from the release.".into(),
    })
}

/// Input of `list_unreleased_tags`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListUnreleasedTagsInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most tags on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

async fn list_unreleased_tags(
    call: ToolCall,
    input: ListUnreleasedTagsInput,
) -> Result<Listing<TagView>, ToolError> {
    let repo = RepoRef::from(input.repository);
    call.page(
        input.cursor,
        input.limit,
        |page| releases::list_unreleased_tags(call.ctx(), call.actor(), repo.clone(), page),
        TagView::from,
    )
    .await
}

/// Input of `generate_release_notes`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GenerateReleaseNotesInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The tag of the release to come; it need not exist yet.
    pub tag_name: String,
    /// Where the tag is or will be made; the default branch when omitted.
    #[serde(default)]
    pub target: Option<String>,
    /// The tag to start after; the newest earlier tag when omitted.
    #[serde(default)]
    pub previous_tag: Option<String>,
}

/// Generated release notes.
#[derive(Debug, Serialize, JsonSchema)]
pub struct NotesView {
    /// A title.
    pub title: String,
    /// The notes in Markdown (built from titles and messages written by users).
    pub body: Untrusted,
    /// The tag the range starts after.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_tag: Option<String>,
    /// How many entries the notes list.
    pub entries: usize,
    /// The list was cut.
    pub truncated: bool,
}

impl ToolOutput for NotesView {}

async fn generate_release_notes(
    call: ToolCall,
    input: GenerateReleaseNotesInput,
) -> Result<NotesView, ToolError> {
    let notes = releases::generate_release_notes(
        call.ctx(),
        call.actor(),
        GenerateNotes {
            repo: input.repository.into(),
            tag_name: input.tag_name,
            target: input.target,
            previous_tag: input.previous_tag,
        },
    )
    .await?;
    Ok(NotesView {
        title: notes.title,
        body: Untrusted::bounded(&notes.body, BODY_BYTES),
        previous_tag: notes.previous_tag,
        entries: notes.entries,
        truncated: notes.truncated,
    })
}
