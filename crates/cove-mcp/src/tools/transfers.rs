//! The `organizations` toolset, transfers of repositories (E05.13, E05.14): `start_transfer`,
//! `accept_transfer`, `decline_transfer`, `cancel_transfer`, `get_transfer` and `list_incoming_transfers`.
//! The rules (who may move a repository where, when the new owner has to accept) are in
//! `cove_core::repos`; the tools translate.

use cove_core::repos::{
    self, OwnerKind, RepoRef, RepositoryTransfer, StartTransfer, TransferParty, TransferStarted,
};
use cove_core::{Access, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::repositories::RepositoryView;
use crate::tools::shared::{RepositoryArg, check_confirm};
use crate::tools::users::UserArg;

const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Repository)];
const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Repository)];

/// `start_transfer`.
pub const START_TRANSFER: ToolSpec = ToolSpec {
    name: "start_transfer",
    title: "Transfer a repository",
    description: "Move a repository you own to another user or an organization. When you may create repositories for the new owner it moves at once (status completed); otherwise the new owner has to accept (status pending). Collaborators the new owner's access replaces are removed. Give confirm as owner/name. Owner only.",
    toolset: "organizations",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `accept_transfer`.
pub const ACCEPT_TRANSFER: ToolSpec = ToolSpec {
    name: "accept_transfer",
    title: "Accept a repository transfer",
    description: "Accept a pending transfer offered to you or to an organization you own: the repository belongs to the new owner from now on. list_incoming_transfers shows what waits. Returns the repository.",
    toolset: "organizations",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `decline_transfer`.
pub const DECLINE_TRANSFER: ToolSpec = ToolSpec {
    name: "decline_transfer",
    title: "Decline a repository transfer",
    description: "Decline a pending transfer offered to you or to an organization you own; the repository stays with its owner.",
    toolset: "organizations",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `cancel_transfer`.
pub const CANCEL_TRANSFER: ToolSpec = ToolSpec {
    name: "cancel_transfer",
    title: "Cancel a repository transfer",
    description: "Withdraw a pending transfer from the repository's side: whoever started it, or the owner. The repository stays where it is.",
    toolset: "organizations",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `get_transfer`.
pub const GET_TRANSFER: ToolSpec = ToolSpec {
    name: "get_transfer",
    title: "Get a repository's pending transfer",
    description: "Say whether a repository has a pending transfer and to whom (pending false when none).",
    toolset: "organizations",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `list_incoming_transfers`.
pub const LIST_INCOMING_TRANSFERS: ToolSpec = ToolSpec {
    name: "list_incoming_transfers",
    title: "List incoming transfers",
    description: "List the pending transfers you may accept: to you or to an organization you own, oldest first, one page at a time. Accept with accept_transfer.",
    toolset: "organizations",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(START_TRANSFER, start_transfer)
        .add(ACCEPT_TRANSFER, accept_transfer)
        .add(DECLINE_TRANSFER, decline_transfer)
        .add(CANCEL_TRANSFER, cancel_transfer)
        .add(GET_TRANSFER, get_transfer)
        .add(LIST_INCOMING_TRANSFERS, list_incoming_transfers);
}

/// A user or an organization in a transfer.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PartyView {
    /// The id.
    pub id: i64,
    /// The name.
    pub name: String,
}

impl From<TransferParty> for PartyView {
    fn from(party: TransferParty) -> PartyView {
        PartyView {
            id: party.id.get(),
            name: party.name,
        }
    }
}

/// A pending transfer.
#[derive(Debug, Serialize, JsonSchema)]
pub struct TransferView {
    /// The repository's id.
    pub repository_id: i64,
    /// The repository's name.
    pub name: String,
    /// The repository's description (user content); absent when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<Untrusted>,
    /// The owner now.
    pub owner: PartyView,
    /// The new owner it is offered to.
    pub recipient: PartyView,
    /// `user` or `organization`.
    pub recipient_kind: String,
    /// Who started the transfer.
    pub started_by: PartyView,
    /// When it was started (RFC 3339, UTC).
    pub created_at: String,
}

impl From<RepositoryTransfer> for TransferView {
    fn from(transfer: RepositoryTransfer) -> TransferView {
        TransferView {
            repository_id: transfer.repository.get(),
            description: Untrusted::non_empty(&transfer.description),
            name: transfer.name,
            owner: transfer.owner.into(),
            recipient: transfer.recipient.into(),
            recipient_kind: match transfer.recipient_kind {
                OwnerKind::User => "user",
                OwnerKind::Organization => "organization",
            }
            .to_owned(),
            started_by: transfer.doer.into(),
            created_at: transfer.created_at.to_string(),
        }
    }
}

/// The result of `start_transfer`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct TransferStartedView {
    /// `completed` (the repository moved) or `pending` (the new owner has to accept).
    pub status: String,
    /// The repository after a completed transfer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<RepositoryView>,
    /// The pending transfer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transfer: Option<TransferView>,
    /// What happened and what comes next.
    pub message: String,
}

impl ToolOutput for TransferStartedView {}

/// The result of `get_transfer`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct TransferState {
    /// Whether a transfer is pending.
    pub pending: bool,
    /// The pending transfer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transfer: Option<TransferView>,
}

impl ToolOutput for TransferState {}

/// The result of `decline_transfer` and `cancel_transfer`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct TransferEnded {
    /// The repository's id.
    pub repository_id: i64,
    /// `owner/name` of the repository.
    pub full_name: String,
    /// What happened.
    pub message: String,
}

impl ToolOutput for TransferEnded {}

/// Input of `start_transfer`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StartTransferInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The new owner: a user or organization, by name or id.
    pub new_owner: UserArg,
    /// The repository as `owner/name`, to confirm which one moves. A wrong name changes nothing.
    pub confirm: String,
}

/// Input of the tools that act on a repository's pending transfer.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TransferRepositoryInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
}

/// Input of `list_incoming_transfers`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListIncomingTransfersInput {
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most transfers on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

async fn start_transfer(call: ToolCall, input: StartTransferInput) -> Result<TransferStartedView, ToolError> {
    let repo = repos::get_repository(call.ctx(), call.actor(), input.repository.into()).await?;
    check_confirm(&input.confirm, &repo.full_name)?;
    call.set_target(format!("repository:{}", repo.id.get()));
    let started = repos::start_transfer(
        call.ctx(),
        call.actor(),
        StartTransfer {
            repo: RepoRef::Id(repo.id),
            new_owner: input.new_owner.into(),
        },
    )
    .await?;
    Ok(match started {
        TransferStarted::Completed { repository } => TransferStartedView {
            status: "completed".to_owned(),
            message: format!(
                "{} moved to {}; its old name redirects.",
                repo.full_name, repository.full_name
            ),
            repository: Some((*repository).into()),
            transfer: None,
        },
        TransferStarted::Pending { transfer } => TransferStartedView {
            status: "pending".to_owned(),
            message: format!(
                "{} waits for {} to accept (accept_transfer); cancel_transfer withdraws it.",
                repo.full_name, transfer.recipient.name
            ),
            repository: None,
            transfer: Some(transfer.into()),
        },
    })
}

async fn accept_transfer(
    call: ToolCall,
    input: TransferRepositoryInput,
) -> Result<RepositoryView, ToolError> {
    let repo = repos::accept_transfer(call.ctx(), call.actor(), input.repository.into()).await?;
    call.set_target(format!("repository:{}", repo.id.get()));
    Ok(repo.into())
}

async fn decline_transfer(
    call: ToolCall,
    input: TransferRepositoryInput,
) -> Result<TransferEnded, ToolError> {
    end(call, input, false).await
}

async fn cancel_transfer(call: ToolCall, input: TransferRepositoryInput) -> Result<TransferEnded, ToolError> {
    end(call, input, true).await
}

/// Declines or cancels; the repository is read first for the answer, which is allowed to fail for a
/// recipient who may not read it, so the name falls back to the id.
async fn end(
    call: ToolCall,
    input: TransferRepositoryInput,
    cancel: bool,
) -> Result<TransferEnded, ToolError> {
    let repo_ref = RepoRef::from(input.repository);
    let pending = repos::get_transfer(call.ctx(), call.actor(), repo_ref.clone()).await?;
    if cancel {
        repos::cancel_transfer(call.ctx(), call.actor(), repo_ref).await?;
    } else {
        repos::decline_transfer(call.ctx(), call.actor(), repo_ref).await?;
    }
    let pending = pending.ok_or(ToolError::from(cove_core::Error::NotFound))?;
    call.set_target(format!("repository:{}", pending.repository.get()));
    let full_name = format!("{}/{}", pending.owner.name, pending.name);
    Ok(TransferEnded {
        repository_id: pending.repository.get(),
        message: if cancel {
            format!(
                "The transfer of {full_name} to {} is withdrawn.",
                pending.recipient.name
            )
        } else {
            format!(
                "The transfer of {full_name} is declined; it stays with {}.",
                pending.owner.name
            )
        },
        full_name,
    })
}

async fn get_transfer(call: ToolCall, input: TransferRepositoryInput) -> Result<TransferState, ToolError> {
    let pending = repos::get_transfer(call.ctx(), call.actor(), input.repository.into()).await?;
    Ok(TransferState {
        pending: pending.is_some(),
        transfer: pending.map(Into::into),
    })
}

async fn list_incoming_transfers(
    call: ToolCall,
    input: ListIncomingTransfersInput,
) -> Result<Listing<TransferView>, ToolError> {
    call.page(
        input.cursor,
        input.limit,
        |page| repos::list_incoming_transfers(call.ctx(), call.actor(), page),
        TransferView::from,
    )
    .await
}
