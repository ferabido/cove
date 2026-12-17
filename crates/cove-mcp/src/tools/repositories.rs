//! The `repositories` toolset (E03.7): `create_repository`, `list_repositories`, `get_repository`,
//! `update_repository`, `delete_repository`. Files, branches and commits come with later toolsets.

use cove_core::repos::{
    self, CreateRepository, ObjectFormat, RepoAccess, RepoRef, Repository, RepositoryQuery, UpdateRepository,
    Visibility,
};
use cove_core::users::UserRef;
use cove_core::{Access, RepoId, Scope, ScopeCategory, idempotency};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::shared::{RepositoryArg, check_confirm};
use crate::tools::users::UserArg;

const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Repository)];
const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Repository)];

/// `create_repository`.
pub const CREATE_REPOSITORY: ToolSpec = ToolSpec {
    name: "create_repository",
    title: "Create a repository",
    description: "Create an empty repository for yourself, or for another user as an administrator. Private unless visibility is internal (every signed-in user) or public. Returns its id and clone URL. Pass idempotency_key to make a retry safe.",
    toolset: "repositories",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `generate_repository_from_template`.
pub const GENERATE_FROM_TEMPLATE: ToolSpec = ToolSpec {
    name: "generate_repository_from_template",
    title: "Generate a repository from a template",
    description: "Create a repository from one marked as a template. Files listed in the template's .gitea/template have $REPO_NAME, $REPO_OWNER, $REPO_DESCRIPTION, $TEMPLATE_NAME (and _CAMEL, _KEBAB, _LOWER, _PASCAL, _SNAKE, _TITLE, _UPPER forms) replaced in content and path. Private unless visibility says otherwise.",
    toolset: "repositories",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `list_repositories`.
pub const LIST_REPOSITORIES: ToolSpec = ToolSpec {
    name: "list_repositories",
    title: "List repositories",
    description: "List the repositories you may see, ordered by name, one page at a time. Filter by owner, visibility or the start of the name (name_prefix). Use get_repository for one repository.",
    toolset: "repositories",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `get_repository`.
pub const GET_REPOSITORY: ToolSpec = ToolSpec {
    name: "get_repository",
    title: "Get a repository",
    description: "Get one repository by id or by owner and name: visibility, default branch, whether it is empty, size, clone URL and what you may do with it.",
    toolset: "repositories",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `update_repository`.
pub const UPDATE_REPOSITORY: ToolSpec = ToolSpec {
    name: "update_repository",
    title: "Update a repository",
    description: "Change a repository's name, description, website or default branch; fields you omit stay as they are. Renaming changes the clone URL; the old name keeps leading to the repository until another repository takes it. Visibility and archiving are not changed here. Needs admin access to the repository. Returns the repository.",
    toolset: "repositories",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `delete_repository`.
pub const DELETE_REPOSITORY: ToolSpec = ToolSpec {
    name: "delete_repository",
    title: "Delete a repository",
    description: "Delete a repository. It moves to the trash and is removed for good after the instance's grace period; its name is free again at once. Give confirm as owner/name. Needs admin access to the repository.",
    toolset: "repositories",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(CREATE_REPOSITORY, create_repository)
        .add(GENERATE_FROM_TEMPLATE, generate_from_template)
        .add(LIST_REPOSITORIES, list_repositories)
        .add(GET_REPOSITORY, get_repository)
        .add(UPDATE_REPOSITORY, update_repository)
        .add(DELETE_REPOSITORY, delete_repository);
}

/// Who can see a repository.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VisibilityArg {
    Public,
    Internal,
    Private,
}

impl From<VisibilityArg> for Visibility {
    fn from(value: VisibilityArg) -> Visibility {
        match value {
            VisibilityArg::Public => Visibility::Public,
            VisibilityArg::Internal => Visibility::Internal,
            VisibilityArg::Private => Visibility::Private,
        }
    }
}

impl From<Visibility> for VisibilityArg {
    fn from(value: Visibility) -> VisibilityArg {
        match value {
            Visibility::Public => VisibilityArg::Public,
            Visibility::Internal => VisibilityArg::Internal,
            Visibility::Private => VisibilityArg::Private,
        }
    }
}

/// The hash algorithm of a repository's object names.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ObjectFormatArg {
    Sha1,
    Sha256,
}

impl From<ObjectFormatArg> for ObjectFormat {
    fn from(value: ObjectFormatArg) -> ObjectFormat {
        match value {
            ObjectFormatArg::Sha1 => ObjectFormat::Sha1,
            ObjectFormatArg::Sha256 => ObjectFormat::Sha256,
        }
    }
}

impl From<ObjectFormat> for ObjectFormatArg {
    fn from(value: ObjectFormat) -> ObjectFormatArg {
        match value {
            ObjectFormat::Sha1 => ObjectFormatArg::Sha1,
            ObjectFormat::Sha256 => ObjectFormatArg::Sha256,
        }
    }
}

/// What you may do with a repository.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    Read,
    Write,
    Admin,
}

impl From<RepoAccess> for Permission {
    fn from(value: RepoAccess) -> Permission {
        match value {
            RepoAccess::Read => Permission::Read,
            RepoAccess::Write => Permission::Write,
            RepoAccess::Admin => Permission::Admin,
        }
    }
}

/// Input of `create_repository`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateRepositoryInput {
    /// The repository's name: ASCII letters, digits, `-`, `_` and `.`, at most 100 characters, not ending
    /// in `.git`. Unique per owner without regard to case.
    pub name: String,
    /// The owner: a user or organization, by name or id. Another user only for administrators; an
    /// organization for its owners and members of a team that may create repositories; default yourself.
    #[serde(default)]
    pub owner: Option<UserArg>,
    /// The description, at most 2048 characters.
    #[serde(default)]
    pub description: Option<String>,
    /// `private` (default: the owner, collaborators and administrators), `internal` (every signed-in
    /// user) or `public` (everyone).
    #[serde(default)]
    pub visibility: Option<VisibilityArg>,
    /// `sha1` (default, what every git client reads) or `sha256`; fixed at creation.
    #[serde(default)]
    pub object_format: Option<ObjectFormatArg>,
    /// The default branch; `main` when omitted.
    #[serde(default)]
    pub default_branch: Option<String>,
    /// A string you choose (at most 64 characters). A repeat of this call with the same key within 24
    /// hours returns the first repository instead of creating another.
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

/// Input of `generate_repository_from_template`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GenerateFromTemplateInput {
    /// The template: its numeric id, or `{"owner": ..., "name": ...}`.
    pub template: RepositoryArg,
    /// The new repository's name (as for create_repository).
    pub name: String,
    /// The owner of the new repository; default yourself.
    #[serde(default)]
    pub owner: Option<UserArg>,
    /// The description; the template's when omitted.
    #[serde(default)]
    pub description: Option<String>,
    /// `private` (default), `internal` or `public`.
    #[serde(default)]
    pub visibility: Option<VisibilityArg>,
    /// Copy the files of the default branch; default true.
    #[serde(default)]
    pub git_content: Option<bool>,
    /// Copy the topics; default false.
    #[serde(default)]
    pub topics: Option<bool>,
}

/// Input of `list_repositories`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListRepositoriesInput {
    /// Only repositories of this user (name).
    #[serde(default)]
    pub owner: Option<String>,
    /// Only repositories of this visibility: `public`, `internal` or `private`.
    #[serde(default)]
    pub visibility: Option<VisibilityArg>,
    /// Only repositories whose name starts with this text (case does not matter).
    #[serde(default)]
    pub name_prefix: Option<String>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most repositories on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// Input of `get_repository`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetRepositoryInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
}

/// Input of `update_repository`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateRepositoryInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// A new name (the clone URL changes with it).
    #[serde(default)]
    pub name: Option<String>,
    /// A new description; an empty string removes it.
    #[serde(default)]
    pub description: Option<String>,
    /// A new website: an http or https URL, at most 1024 characters; an empty string removes it.
    #[serde(default)]
    pub website: Option<String>,
    /// A new default branch; it must exist unless the repository is empty.
    #[serde(default)]
    pub default_branch: Option<String>,
}

/// Input of `delete_repository`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteRepositoryInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The repository as `owner/name`, to confirm what is deleted. A wrong name changes nothing.
    pub confirm: String,
}

/// A repository.
#[derive(Debug, Serialize, JsonSchema)]
pub struct RepositoryView {
    /// The stable id.
    pub id: i64,
    /// The owner's name.
    pub owner: String,
    /// The owner's user id.
    pub owner_id: i64,
    /// The repository's name.
    pub name: String,
    /// `owner/name`.
    pub full_name: String,
    /// The description (user content); absent when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<Untrusted>,
    /// The website (user content); absent when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub website: Option<Untrusted>,
    /// `public`, `internal` or `private`.
    pub visibility: VisibilityArg,
    /// Archived: read-only until it is taken out of the archive.
    pub archived: bool,
    /// When it was archived (RFC 3339, UTC); absent when it is not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<String>,
    /// The branch HEAD points at.
    pub default_branch: String,
    /// `sha1` or `sha256`.
    pub object_format: ObjectFormatArg,
    /// Nothing was pushed yet.
    pub empty: bool,
    /// Bytes of the object storage, as last measured.
    pub size_bytes: u64,
    /// How many users starred it.
    pub stars: u64,
    /// It is a fork (`list_forks` of its parent lists it; the parent may be deleted since).
    pub fork: bool,
    /// It is a pull mirror: its content follows a remote and cannot be changed here (`get_pull_mirror`).
    pub mirror: bool,
    /// The URL to clone from over HTTP.
    pub clone_url_http: String,
    /// The URL to clone from over SSH (`git@host:owner/name.git`, or `ssh://git@host:port/owner/name.git`
    /// when the port is not 22); empty when SSH is switched off.
    pub clone_url_ssh: String,
    /// What you may do with it.
    pub permission: Permission,
    /// The languages of the default branch, largest first (at most 8); absent until they are computed
    /// (after the first push, within seconds).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<LanguageView>,
    /// When it was created (RFC 3339, UTC).
    pub created_at: String,
    /// When its settings last changed (RFC 3339, UTC).
    pub updated_at: String,
}

/// A language of a repository.
#[derive(Debug, Serialize, JsonSchema)]
pub struct LanguageView {
    /// The language's name.
    pub name: String,
    /// Its share of the counted code, in percent.
    pub percent: f64,
    /// The size of its files in bytes.
    pub bytes: u64,
}

/// The most languages a repository result lists.
const LANGUAGES_SHOWN: usize = 8;

impl ToolOutput for RepositoryView {
    /// The root of the repository's files at its default branch.
    fn links(&self) -> Vec<crate::ResourceLink> {
        if self.empty {
            return Vec::new();
        }
        vec![crate::ResourceLink {
            uri: cove_core::code::resource_uri(&self.owner, &self.name, Some(&self.default_branch), ""),
            name: self.full_name.clone(),
            description: Some("The files of the repository at its default branch.".to_owned()),
            mime_type: Some("inode/directory".to_owned()),
        }]
    }
}

impl From<Repository> for RepositoryView {
    fn from(repo: Repository) -> RepositoryView {
        RepositoryView {
            id: repo.id.get(),
            owner: repo.owner.name,
            owner_id: repo.owner.id.get(),
            name: repo.name,
            full_name: repo.full_name,
            description: Untrusted::non_empty(&repo.description),
            website: Untrusted::non_empty(&repo.website),
            visibility: repo.visibility.into(),
            archived: repo.archived,
            archived_at: repo.archived_at.map(|at| at.to_string()),
            default_branch: repo.default_branch,
            object_format: repo.object_format.into(),
            empty: repo.empty,
            size_bytes: repo.git_size,
            stars: repo.star_count,
            fork: repo.is_fork,
            mirror: repo.is_mirror,
            clone_url_http: repo.clone_urls.http,
            clone_url_ssh: repo.clone_urls.ssh,
            permission: repo.permission.into(),
            languages: repo
                .languages
                .iter()
                .flat_map(|stats| {
                    stats
                        .languages
                        .iter()
                        .take(LANGUAGES_SHOWN)
                        .map(|l| LanguageView {
                            name: l.name.clone(),
                            percent: stats.percent(l.bytes),
                            bytes: l.bytes,
                        })
                })
                .collect(),
            created_at: repo.created_at.to_string(),
            updated_at: repo.updated_at.to_string(),
        }
    }
}

async fn create_repository(
    call: ToolCall,
    input: CreateRepositoryInput,
) -> Result<RepositoryView, ToolError> {
    const TOOL: &str = "create_repository";
    if let Some(key) = &input.idempotency_key
        && let Some(id) = idempotency::find(call.ctx(), call.actor(), TOOL, key).await?
    {
        match repos::get_repository(call.ctx(), call.actor(), RepoRef::Id(RepoId::new(id))).await {
            Ok(repo) => return Ok(repo.into()),
            // Deleted since: the key no longer stands for a repository; create it again.
            Err(cove_core::Error::NotFound) => {}
            Err(error) => return Err(error.into()),
        }
    }
    let repo = repos::create_repository(
        call.ctx(),
        call.actor(),
        CreateRepository {
            owner: input.owner.map(UserRef::from),
            name: input.name,
            description: input.description,
            visibility: input.visibility.map(Visibility::from).unwrap_or_default(),
            object_format: input.object_format.map(ObjectFormat::from).unwrap_or_default(),
            default_branch: input.default_branch,
        },
    )
    .await?;
    if let Some(key) = &input.idempotency_key {
        idempotency::remember(call.ctx(), call.actor(), TOOL, key, repo.id.get()).await?;
    }
    Ok(repo.into())
}

async fn generate_from_template(
    call: ToolCall,
    input: GenerateFromTemplateInput,
) -> Result<RepositoryView, ToolError> {
    let repo = cove_core::templates::generate_from_template(
        call.ctx(),
        call.actor(),
        cove_core::templates::GenerateFromTemplate {
            template: input.template.into(),
            owner: input.owner.map(UserRef::from),
            name: input.name,
            description: input.description,
            visibility: input.visibility.map(Visibility::from),
            git_content: input.git_content.unwrap_or(true),
            topics: input.topics.unwrap_or(false),
        },
    )
    .await?;
    Ok(repo.into())
}

async fn list_repositories(
    call: ToolCall,
    input: ListRepositoriesInput,
) -> Result<Listing<RepositoryView>, ToolError> {
    let query = RepositoryQuery {
        owner: input.owner,
        visibility: input.visibility.map(Visibility::from),
        name_prefix: input.name_prefix,
    };
    call.page(
        input.cursor,
        input.limit,
        |page| repos::list_repositories(call.ctx(), call.actor(), query.clone(), page),
        RepositoryView::from,
    )
    .await
}

async fn get_repository(call: ToolCall, input: GetRepositoryInput) -> Result<RepositoryView, ToolError> {
    let repo = repos::get_repository(call.ctx(), call.actor(), input.repository.into()).await?;
    Ok(repo.into())
}

async fn update_repository(
    call: ToolCall,
    input: UpdateRepositoryInput,
) -> Result<RepositoryView, ToolError> {
    let mut change = UpdateRepository::of(RepoRef::from(input.repository));
    change.name = input.name;
    change.description = input.description;
    change.website = input.website;
    change.default_branch = input.default_branch;
    let repo = repos::update_repository(call.ctx(), call.actor(), change).await?;
    Ok(repo.into())
}

/// The result of `delete_repository`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct Deleted {
    /// The id of the deleted repository.
    pub id: i64,
    /// `owner/name` of the deleted repository.
    pub full_name: String,
    /// What happened and how to undo it.
    pub message: String,
}

impl ToolOutput for Deleted {}

async fn delete_repository(call: ToolCall, input: DeleteRepositoryInput) -> Result<Deleted, ToolError> {
    let repo = repos::get_repository(call.ctx(), call.actor(), input.repository.into()).await?;
    check_confirm(&input.confirm, &repo.full_name)?;
    repos::delete_repository(call.ctx(), call.actor(), RepoRef::Id(repo.id)).await?;
    Ok(Deleted {
        id: repo.id.get(),
        message: format!(
            "{} is in the trash and its name is free again. It is removed for good after the instance's grace period. No tool restores it: an administrator with access to the server can recover it from the trash until then.",
            repo.full_name
        ),
        full_name: repo.full_name,
    })
}
