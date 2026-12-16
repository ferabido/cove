//! The `access` toolset, repository settings (E05.9): `preview_visibility_change`,
//! `change_repository_visibility`, `archive_repository` and `unarchive_repository`. Renaming and the
//! default branch are `update_repository` (in `repositories`). The consequences of a visibility change are
//! computed by `cove_core::repos::settings`; the tools only pass them on.

use cove_core::pulls::{self, MergeStyle};
use cove_core::repos::{
    self as settings, Audience, ChangeVisibility, RepoRef, UpdateRepositoryFeatures, Visibility,
    VisibilityChange,
};
use cove_core::{Access, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::ToolOutput;
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::repositories::{RepositoryView, VisibilityArg};
use crate::tools::shared::RepositoryArg;

const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Repository)];
const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Repository)];

/// `preview_visibility_change`.
pub const PREVIEW_VISIBILITY_CHANGE: ToolSpec = ToolSpec {
    name: "preview_visibility_change",
    title: "Preview a visibility change",
    description: "Say what changing a repository's visibility to public, internal or private would do: who gains or loses read access and how many restricted tokens would stop working. Changes nothing. Returns the confirm value for change_repository_visibility. Needs admin access to the repository.",
    toolset: "access",
    // Changes nothing, but needs what the change needs (write access), so a read-only token does not see it.
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `change_repository_visibility`.
pub const CHANGE_REPOSITORY_VISIBILITY: ToolSpec = ToolSpec {
    name: "change_repository_visibility",
    title: "Change a repository's visibility",
    description: "Make a repository public, internal or private. Call preview_visibility_change first and show the person what it says; pass its confirm value here. A stale or wrong confirm changes nothing. Needs admin access to the repository. Returns the repository.",
    toolset: "access",
    effect: Effect::Destructive { idempotent: true },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `archive_repository`.
pub const ARCHIVE_REPOSITORY: ToolSpec = ToolSpec {
    name: "archive_repository",
    title: "Archive a repository",
    description: "Make a repository read-only on every path (push, issues, pull requests); unarchive_repository undoes it. Needs admin access to the repository. Archiving an archived repository changes nothing. Returns the repository.",
    toolset: "access",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `unarchive_repository`.
pub const UNARCHIVE_REPOSITORY: ToolSpec = ToolSpec {
    name: "unarchive_repository",
    title: "Unarchive a repository",
    description: "Take a repository out of the archive so it can be written to again. Needs admin access to the repository. Returns the repository.",
    toolset: "access",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `get_repository_features`.
pub const GET_REPOSITORY_FEATURES: ToolSpec = ToolSpec {
    name: "get_repository_features",
    title: "Get a repository's features",
    description: "Show which units of a repository are switched on (issues, pull requests, releases, wiki), whether it is a template, its size limit in megabytes (0: none) and the merge styles its pull requests allow. A unit that is switched off does not exist on any interface.",
    toolset: "access",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `update_repository_features`.
pub const UPDATE_REPOSITORY_FEATURES: ToolSpec = ToolSpec {
    name: "update_repository_features",
    title: "Change a repository's features",
    description: "Switch the units of a repository on or off (issues, pull requests, releases, wiki; what a switched-off unit stored stays and comes back), make it a template or not, and set the merge styles of its pull requests (merge_styles: a list of merge, squash, rebase, fast_forward_only; default_merge_style: one of them). size_limit_mb (0: none) needs an administrator of the instance. Arguments left out stay as they are. Needs admin access to the repository. Returns the features now in force.",
    toolset: "access",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(GET_REPOSITORY_FEATURES, get_repository_features)
        .add(UPDATE_REPOSITORY_FEATURES, update_repository_features)
        .add(PREVIEW_VISIBILITY_CHANGE, preview_visibility_change)
        .add(CHANGE_REPOSITORY_VISIBILITY, change_repository_visibility)
        .add(ARCHIVE_REPOSITORY, archive_repository)
        .add(UNARCHIVE_REPOSITORY, unarchive_repository);
}

/// Input of `preview_visibility_change`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PreviewVisibilityInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The visibility to change to: `public`, `internal` or `private`.
    pub visibility: VisibilityArg,
}

/// Input of `change_repository_visibility`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChangeVisibilityInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The visibility to change to: `public`, `internal` or `private`.
    pub visibility: VisibilityArg,
    /// The `confirm` value of preview_visibility_change for this change. A wrong or outdated value changes
    /// nothing; preview again.
    pub confirm: String,
}

/// Input of `archive_repository` and `unarchive_repository`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArchiveInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
}

/// Who gains or loses read access.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AudienceView {
    Anonymous,
    SignedInUsers,
}

impl From<Audience> for AudienceView {
    fn from(audience: Audience) -> AudienceView {
        match audience {
            Audience::SignedInUsers => AudienceView::SignedInUsers,
            _ => AudienceView::Anonymous,
        }
    }
}

/// What a visibility change would do.
#[derive(Debug, Serialize, JsonSchema)]
pub struct VisibilityPreview {
    /// The repository's id.
    pub repository_id: i64,
    /// `owner/name`.
    pub full_name: String,
    /// The visibility now.
    pub from: VisibilityArg,
    /// The visibility asked for.
    pub to: VisibilityArg,
    /// Whether anything would change (false when `from` equals `to`).
    pub changes: bool,
    /// Who could read the repository afterwards and cannot now. Collaborators and the owner keep their
    /// access either way.
    pub gains_read: Vec<AudienceView>,
    /// Who can read the repository now and could not afterwards.
    pub loses_read: Vec<AudienceView>,
    /// Access tokens restricted to this repository that would stop working for it.
    pub tokens_losing_access: u64,
    /// Pass this as `confirm` to change_repository_visibility; absent when nothing would change.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirm: Option<String>,
}

impl ToolOutput for VisibilityPreview {}

impl From<VisibilityChange> for VisibilityPreview {
    fn from(change: VisibilityChange) -> VisibilityPreview {
        VisibilityPreview {
            repository_id: change.repository.get(),
            full_name: change.full_name,
            changes: change.from != change.to,
            from: change.from.into(),
            to: change.to.into(),
            gains_read: change.gains_read.into_iter().map(Into::into).collect(),
            loses_read: change.loses_read.into_iter().map(Into::into).collect(),
            tokens_losing_access: change.tokens_losing_access,
            confirm: (!change.confirm.is_empty()).then_some(change.confirm),
        }
    }
}

async fn preview_visibility_change(
    call: ToolCall,
    input: PreviewVisibilityInput,
) -> Result<VisibilityPreview, ToolError> {
    let change = settings::preview_visibility_change(
        call.ctx(),
        call.actor(),
        input.repository.into(),
        Visibility::from(input.visibility),
    )
    .await?;
    Ok(change.into())
}

async fn change_repository_visibility(
    call: ToolCall,
    input: ChangeVisibilityInput,
) -> Result<RepositoryView, ToolError> {
    let repo = settings::change_visibility(
        call.ctx(),
        call.actor(),
        ChangeVisibility {
            repo: input.repository.into(),
            visibility: input.visibility.into(),
            confirm: input.confirm,
        },
    )
    .await?;
    Ok(repo.into())
}

async fn archive_repository(call: ToolCall, input: ArchiveInput) -> Result<RepositoryView, ToolError> {
    let repo =
        settings::archive_repository(call.ctx(), call.actor(), RepoRef::from(input.repository)).await?;
    Ok(repo.into())
}

async fn unarchive_repository(call: ToolCall, input: ArchiveInput) -> Result<RepositoryView, ToolError> {
    let repo =
        settings::unarchive_repository(call.ctx(), call.actor(), RepoRef::from(input.repository)).await?;
    Ok(repo.into())
}

/// Input of `get_repository_features`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetFeaturesInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
}

/// Input of `update_repository_features`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateFeaturesInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// Switch the issues unit.
    #[serde(default)]
    pub issues_enabled: Option<bool>,
    /// Switch the pull requests unit.
    #[serde(default)]
    pub pull_requests_enabled: Option<bool>,
    /// Switch the releases unit.
    #[serde(default)]
    pub releases_enabled: Option<bool>,
    /// Switch the wiki unit.
    #[serde(default)]
    pub wiki_enabled: Option<bool>,
    /// Make the repository a template, or not.
    #[serde(default)]
    pub is_template: Option<bool>,
    /// Megabytes the repository may grow to; 0 for no limit of its own. Administrators of the instance only.
    #[serde(default)]
    pub size_limit_mb: Option<u64>,
    /// The merge styles pull requests may use: `merge`, `squash`, `rebase`, `fast_forward_only`.
    #[serde(default)]
    pub merge_styles: Option<Vec<String>>,
    /// The merge style used when none is named; one of `merge_styles`.
    #[serde(default)]
    pub default_merge_style: Option<String>,
}

/// The features of a repository.
#[derive(Debug, Serialize, JsonSchema)]
pub struct FeaturesView {
    /// The repository's id.
    pub repository_id: i64,
    /// The issues unit is on.
    pub issues_enabled: bool,
    /// The pull requests unit is on.
    pub pull_requests_enabled: bool,
    /// The releases unit is on.
    pub releases_enabled: bool,
    /// The wiki unit is on.
    pub wiki_enabled: bool,
    /// The repository is a template.
    pub is_template: bool,
    /// Megabytes the repository may grow to; 0: no limit of its own.
    pub size_limit_mb: u64,
    /// The merge styles pull requests may use; absent while the pull requests unit is off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_styles: Option<Vec<&'static str>>,
    /// The merge style used when none is named; absent while the pull requests unit is off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_merge_style: Option<&'static str>,
}

impl ToolOutput for FeaturesView {}

async fn features_view(call: &ToolCall, repo: RepoRef) -> Result<FeaturesView, ToolError> {
    let features = settings::get_repository_features(call.ctx(), call.actor(), repo.clone()).await?;
    let merge = pulls::get_merge_settings(call.ctx(), call.actor(), repo.clone())
        .await
        .ok();
    let id = settings::get_repository(call.ctx(), call.actor(), repo).await?.id;
    Ok(FeaturesView {
        repository_id: id.get(),
        issues_enabled: features.issues_enabled,
        pull_requests_enabled: features.pull_requests_enabled,
        releases_enabled: features.releases_enabled,
        wiki_enabled: features.wiki_enabled,
        is_template: features.is_template,
        size_limit_mb: features.size_limit_mb,
        default_merge_style: merge.as_ref().map(|m| m.default_style.as_str()),
        merge_styles: merge.map(|m| m.allowed.into_iter().map(MergeStyle::as_str).collect()),
    })
}

async fn get_repository_features(call: ToolCall, input: GetFeaturesInput) -> Result<FeaturesView, ToolError> {
    features_view(&call, input.repository.into()).await
}

async fn update_repository_features(
    call: ToolCall,
    input: UpdateFeaturesInput,
) -> Result<FeaturesView, ToolError> {
    let repo: RepoRef = input.repository.into();
    let invalid =
        |field: &'static str| ToolError::from(cove_core::Error::invalid(field, cove_core::codes::INVALID));
    // Parse the merge styles first: nothing changes when they are wrong.
    let merge = if input.merge_styles.is_some() || input.default_merge_style.is_some() {
        let current = pulls::get_merge_settings(call.ctx(), call.actor(), repo.clone()).await?;
        let allowed = match &input.merge_styles {
            Some(names) => names
                .iter()
                .map(|name| MergeStyle::parse(name).ok_or_else(|| invalid("merge_styles")))
                .collect::<Result<Vec<_>, _>>()?,
            None => current.allowed,
        };
        let default_style = match &input.default_merge_style {
            Some(name) => MergeStyle::parse(name).ok_or_else(|| invalid("default_merge_style"))?,
            None => current.default_style,
        };
        Some(pulls::MergeSettings {
            allowed,
            default_style,
        })
    } else {
        None
    };
    settings::update_repository_features(
        call.ctx(),
        call.actor(),
        repo.clone(),
        UpdateRepositoryFeatures {
            issues_enabled: input.issues_enabled,
            pull_requests_enabled: input.pull_requests_enabled,
            releases_enabled: input.releases_enabled,
            wiki_enabled: input.wiki_enabled,
            is_template: input.is_template,
            size_limit_mb: input.size_limit_mb,
        },
    )
    .await?;
    if let Some(merge) = merge {
        pulls::set_merge_settings(call.ctx(), call.actor(), repo.clone(), merge).await?;
    }
    features_view(&call, repo).await
}
