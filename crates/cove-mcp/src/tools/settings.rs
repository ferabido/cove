//! The `access` toolset, repository settings (E05.9): `preview_visibility_change`,
//! `change_repository_visibility`, `archive_repository` and `unarchive_repository`. Renaming and the
//! default branch are `update_repository` (in `repositories`). The consequences of a visibility change are
//! computed by `cove_core::repos::settings`; the tools only pass them on.

use cove_core::repos::{self as settings, Audience, ChangeVisibility, RepoRef, Visibility, VisibilityChange};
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

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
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
