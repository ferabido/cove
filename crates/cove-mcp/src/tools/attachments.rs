//! The `attachments` toolset (E15.5): files of issues, pull requests and comments, over
//! `cove_core::issues`. A file is uploaded to the issue or comment it belongs to; the access follows the
//! issue (a private repository's files are not found for anyone else). File names are user content.

use base64ct::{Base64, Encoding};
use cove_core::issues::{self, AttachmentTarget, IssueRef};
use cove_core::repos::RepoRef;
use cove_core::{Access, CommentId, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::Listing;
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::releases::AssetView;
use crate::tools::shared::RepositoryArg;

const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Issue)];
const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Issue)];

/// `upload_issue_attachment`.
pub const UPLOAD_ISSUE_ATTACHMENT: ToolSpec = ToolSpec {
    name: "upload_issue_attachment",
    title: "Attach a file to an issue or comment",
    description: "Attach a file to an issue or pull request (or to one of its comments when comment is given) from content (text) or content_base64 (binary). Only the author and people who may write the unit can attach. At most 20 files per issue or comment, 50 MiB each, allowed types only. The result's path can be linked in Markdown.",
    toolset: "attachments",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `list_issue_attachments`.
pub const LIST_ISSUE_ATTACHMENTS: ToolSpec = ToolSpec {
    name: "list_issue_attachments",
    title: "List the files of an issue",
    description: "List the files attached to an issue or pull request and all its comments, oldest first.",
    toolset: "attachments",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(UPLOAD_ISSUE_ATTACHMENT, upload_issue_attachment)
        .add(LIST_ISSUE_ATTACHMENTS, list_issue_attachments);
}

/// Input of `upload_issue_attachment`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UploadIssueAttachmentInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The issue's or pull request's number in the repository.
    pub number: i64,
    /// A comment of it (its id); omit to attach to the issue itself.
    #[serde(default)]
    pub comment: Option<i64>,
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

async fn upload_issue_attachment(
    call: ToolCall,
    input: UploadIssueAttachmentInput,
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
    let attachment = issues::add_issue_attachment(
        call.ctx(),
        call.actor(),
        AttachmentTarget {
            issue: IssueRef::new(RepoRef::from(input.repository), input.number),
            comment: input.comment.map(CommentId::new),
        },
        &input.name,
        input.content_type,
        &bytes,
    )
    .await?;
    Ok(attachment.into())
}

/// Input of `list_issue_attachments`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListIssueAttachmentsInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The issue's or pull request's number in the repository.
    pub number: i64,
}

async fn list_issue_attachments(
    call: ToolCall,
    input: ListIssueAttachmentsInput,
) -> Result<Listing<AssetView>, ToolError> {
    let items = issues::list_thread_attachments(
        call.ctx(),
        call.actor(),
        IssueRef::new(RepoRef::from(input.repository), input.number),
    )
    .await?;
    Ok(Listing {
        items: items.into_iter().map(AssetView::from).collect(),
        next_cursor: None,
        truncated: None,
    })
}
