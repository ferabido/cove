//! The `access` toolset, collaborators (E05.9): `list_collaborators`, `add_collaborator`,
//! `set_collaborator_role`, `remove_collaborator` and `leave_repository`. The rules (who may, which users
//! qualify) are in `cove_core::collaborators`; the tools translate.

use cove_core::collaborators::{
    self, AddCollaborator, Collaborator, RemoveCollaborator, Role, SetCollaboratorRole,
};
use cove_core::repos::{self, RepoRef};
use cove_core::{Access, Scope, ScopeCategory};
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

/// `list_collaborators`.
pub const LIST_COLLABORATORS: ToolSpec = ToolSpec {
    name: "list_collaborators",
    title: "List collaborators",
    description: "List the collaborators of a repository with their roles (read, write or admin), ordered by name, one page at a time. Needs admin access to the repository. The owner is not a collaborator.",
    toolset: "access",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `add_collaborator`.
pub const ADD_COLLABORATOR: ToolSpec = ToolSpec {
    name: "add_collaborator",
    title: "Add a collaborator",
    description: "Give an active user a role on a repository: read, write or admin. Needs admin access to the repository. Fails when the user owns it or is a collaborator already (use set_collaborator_role). Returns the collaborator.",
    toolset: "access",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `set_collaborator_role`.
pub const SET_COLLABORATOR_ROLE: ToolSpec = ToolSpec {
    name: "set_collaborator_role",
    title: "Set a collaborator's role",
    description: "Change the role of an existing collaborator to read, write or admin. Needs admin access to the repository. Returns the collaborator.",
    toolset: "access",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `remove_collaborator`.
pub const REMOVE_COLLABORATOR: ToolSpec = ToolSpec {
    name: "remove_collaborator",
    title: "Remove a collaborator",
    description: "Take a user's access away from a repository: they lose their role at once and, on a private repository, can no longer see it. Give confirm with the user's name. Needs admin access to the repository; add_collaborator undoes it.",
    toolset: "access",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `leave_repository`.
pub const LEAVE_REPOSITORY: ToolSpec = ToolSpec {
    name: "leave_repository",
    title: "Leave a repository",
    description: "Stop being a collaborator of a repository you may see. You lose your role and, on a private repository, access; only an administrator of the repository can add you again. Give confirm as owner/name.",
    toolset: "access",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(LIST_COLLABORATORS, list_collaborators)
        .add(ADD_COLLABORATOR, add_collaborator)
        .add(SET_COLLABORATOR_ROLE, set_collaborator_role)
        .add(REMOVE_COLLABORATOR, remove_collaborator)
        .add(LEAVE_REPOSITORY, leave_repository);
}

/// What a collaborator may do with the repository.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RoleArg {
    Read,
    Write,
    Admin,
}

impl From<RoleArg> for Role {
    fn from(role: RoleArg) -> Role {
        match role {
            RoleArg::Read => Role::Read,
            RoleArg::Write => Role::Write,
            RoleArg::Admin => Role::Admin,
        }
    }
}

impl From<Role> for RoleArg {
    fn from(role: Role) -> RoleArg {
        match role {
            Role::Read => RoleArg::Read,
            Role::Write => RoleArg::Write,
            Role::Admin => RoleArg::Admin,
        }
    }
}

/// Input of `list_collaborators`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListCollaboratorsInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most collaborators on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// Input of `add_collaborator` and `set_collaborator_role`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CollaboratorRoleInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The user: the name (case does not matter) or the numeric id.
    pub user: UserArg,
    /// `read` (read everything but the settings), `write` (also change content) or `admin` (everything,
    /// settings and collaborators included).
    pub role: RoleArg,
}

/// Input of `remove_collaborator`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoveCollaboratorInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The user: the name (case does not matter) or the numeric id.
    pub user: UserArg,
    /// The user's name (or the id you gave), to confirm whose access is removed. A wrong name changes nothing.
    pub confirm: String,
}

/// Input of `leave_repository`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LeaveRepositoryInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The repository as `owner/name`, to confirm which one you leave. A wrong name changes nothing.
    pub confirm: String,
}

/// A collaborator.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CollaboratorView {
    /// The repository's id.
    pub repository_id: i64,
    /// The user's id.
    pub user_id: i64,
    /// The user's name.
    pub user: String,
    /// The user's display name (user content); absent when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<Untrusted>,
    /// `read`, `write` or `admin`.
    pub role: RoleArg,
    /// When they were added (RFC 3339, UTC).
    pub created_at: String,
    /// When their role last changed (RFC 3339, UTC).
    pub updated_at: String,
}

impl ToolOutput for CollaboratorView {}

impl From<Collaborator> for CollaboratorView {
    fn from(item: Collaborator) -> CollaboratorView {
        CollaboratorView {
            repository_id: item.repository.get(),
            user_id: item.user.id.get(),
            display_name: Untrusted::non_empty(&item.user.display_name),
            user: item.user.name,
            role: item.role.into(),
            created_at: item.created_at.to_string(),
            updated_at: item.updated_at.to_string(),
        }
    }
}

/// The result of `remove_collaborator` and `leave_repository`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct AccessRemoved {
    /// The repository's id.
    pub repository_id: i64,
    /// `owner/name` of the repository.
    pub full_name: String,
    /// The user who lost the role; absent for `leave_repository` (yourself).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// What happened and how to undo it.
    pub message: String,
}

impl ToolOutput for AccessRemoved {}

async fn list_collaborators(
    call: ToolCall,
    input: ListCollaboratorsInput,
) -> Result<Listing<CollaboratorView>, ToolError> {
    let repo = RepoRef::from(input.repository);
    call.page(
        input.cursor,
        input.limit,
        |page| collaborators::list_collaborators(call.ctx(), call.actor(), repo.clone(), page),
        CollaboratorView::from,
    )
    .await
}

async fn add_collaborator(
    call: ToolCall,
    input: CollaboratorRoleInput,
) -> Result<CollaboratorView, ToolError> {
    let added = collaborators::add_collaborator(
        call.ctx(),
        call.actor(),
        AddCollaborator {
            repo: input.repository.into(),
            user: input.user.into(),
            role: input.role.into(),
        },
    )
    .await?;
    Ok(added.into())
}

async fn set_collaborator_role(
    call: ToolCall,
    input: CollaboratorRoleInput,
) -> Result<CollaboratorView, ToolError> {
    let changed = collaborators::set_collaborator_role(
        call.ctx(),
        call.actor(),
        SetCollaboratorRole {
            repo: input.repository.into(),
            user: input.user.into(),
            role: input.role.into(),
        },
    )
    .await?;
    Ok(changed.into())
}

async fn remove_collaborator(
    call: ToolCall,
    input: RemoveCollaboratorInput,
) -> Result<AccessRemoved, ToolError> {
    let repo = repos::get_repository(call.ctx(), call.actor(), input.repository.into()).await?;
    let label = match &input.user {
        UserArg::Name(name) => name.clone(),
        UserArg::Id(id) => id.to_string(),
    };
    check_confirm(&input.confirm, &label)?;
    collaborators::remove_collaborator(
        call.ctx(),
        call.actor(),
        RemoveCollaborator {
            repo: RepoRef::Id(repo.id),
            user: input.user.into(),
        },
    )
    .await?;
    Ok(AccessRemoved {
        repository_id: repo.id.get(),
        message: format!(
            "{} no longer has a role on {}. add_collaborator gives it back.",
            label, repo.full_name
        ),
        full_name: repo.full_name,
        user: Some(label),
    })
}

async fn leave_repository(call: ToolCall, input: LeaveRepositoryInput) -> Result<AccessRemoved, ToolError> {
    let repo = repos::get_repository(call.ctx(), call.actor(), input.repository.into()).await?;
    check_confirm(&input.confirm, &repo.full_name)?;
    collaborators::leave_repository(call.ctx(), call.actor(), RepoRef::Id(repo.id)).await?;
    Ok(AccessRemoved {
        repository_id: repo.id.get(),
        message: format!(
            "You left {}. Only an administrator of the repository can add you again.",
            repo.full_name
        ),
        full_name: repo.full_name,
        user: None,
    })
}
