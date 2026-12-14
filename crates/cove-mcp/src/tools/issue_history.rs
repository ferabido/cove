//! The history of edited issue bodies and comments (E10.20), in the `issues` toolset. The rules (who may
//! delete a version) are in `cove_core::issues`. Texts are user content: [`Untrusted`].

use cove_core::issues::{self, ContentVersion, IssueRef};
use cove_core::repos::RepoRef;
use cove_core::{Access, CommentId, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::shared::{RepositoryArg, check_confirm};

const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Issue)];
const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Issue)];

/// The most bytes of one version in a result.
const VERSION_BYTES: usize = 3_000;

/// `list_content_history`.
pub const LIST_CONTENT_HISTORY: ToolSpec = ToolSpec {
    name: "list_content_history",
    title: "List the edit history of an issue or comment",
    description: "List the earlier versions of an issue body, or of one comment when comment is given, newest first, one page at a time. Content that was never edited has none. Each version has an id for delete_content_version.",
    toolset: "issues",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `delete_content_version`.
pub const DELETE_CONTENT_VERSION: ToolSpec = ToolSpec {
    name: "delete_content_version",
    title: "Delete a version from the edit history",
    description: "Delete one version from the edit history of an issue body or comment, for example one that holds a leaked secret: the author of the content or an admin of the repository may. The newest version is the current text and cannot be deleted. Give confirm with the version's id as text. Nothing restores it.",
    toolset: "issues",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(LIST_CONTENT_HISTORY, list_content_history)
        .add(DELETE_CONTENT_VERSION, delete_content_version);
}

/// Input of `list_content_history`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListContentHistoryInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The issue's number in the repository.
    pub number: i64,
    /// A comment's id: its history instead of the issue body's.
    #[serde(default)]
    pub comment: Option<i64>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most versions on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// One version of an edited content.
#[derive(Debug, Serialize, JsonSchema)]
pub struct VersionView {
    /// The id of the version.
    pub id: i64,
    /// Who wrote this version (name); absent when the account is gone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editor: Option<String>,
    /// The text of the version.
    pub body: Untrusted,
    /// When this version was written.
    pub created_at: String,
}

impl From<ContentVersion> for VersionView {
    fn from(version: ContentVersion) -> VersionView {
        VersionView {
            id: version.id,
            editor: version.editor.map(|user| user.name),
            body: Untrusted::bounded(&version.body, VERSION_BYTES),
            created_at: version.created_at.to_string(),
        }
    }
}

/// Input of `delete_content_version`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteContentVersionInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The issue's number in the repository.
    pub number: i64,
    /// A comment's id when the version belongs to a comment; omit for the issue body.
    #[serde(default)]
    pub comment: Option<i64>,
    /// The id of the version (from list_content_history).
    pub version: i64,
    /// The version's id as text, to confirm which version goes. A wrong value changes nothing.
    pub confirm: String,
}

/// The result of `delete_content_version`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct VersionDeleted {
    /// What was deleted.
    pub message: String,
}

impl ToolOutput for VersionDeleted {}

fn issue_ref(repository: RepositoryArg, number: i64) -> IssueRef {
    IssueRef::new(RepoRef::from(repository), number)
}

async fn list_content_history(
    call: ToolCall,
    input: ListContentHistoryInput,
) -> Result<Listing<VersionView>, ToolError> {
    let issue = issue_ref(input.repository, input.number);
    let comment = input.comment.map(CommentId::new);
    call.page(
        input.cursor,
        input.limit,
        |page| issues::list_content_versions(call.ctx(), call.actor(), issue.clone(), comment, page),
        VersionView::from,
    )
    .await
}

async fn delete_content_version(
    call: ToolCall,
    input: DeleteContentVersionInput,
) -> Result<VersionDeleted, ToolError> {
    check_confirm(&input.confirm, &input.version.to_string())?;
    issues::delete_content_version(
        call.ctx(),
        call.actor(),
        issue_ref(input.repository, input.number),
        input.comment.map(CommentId::new),
        input.version,
    )
    .await?;
    Ok(VersionDeleted {
        message: format!(
            "Version {} of issue #{} is deleted from the history. Nothing restores it.",
            input.version, input.number
        ),
    })
}
