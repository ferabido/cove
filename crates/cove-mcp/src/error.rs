//! Tool errors: results with `isError: true` and one JSON object as their text,
//! `{"error": {"code", "message", "fields", "conflict", "retry_after_secs"}}` (docs/mcp/design.md,
//! "Errors").
//!
//! A service error ([`cove_core::Error`]) becomes a tool error by its code, with a short English message
//! that says what to do. Protocol errors (JSON-RPC) are only for requests the server cannot route: an
//! unknown tool, a malformed request.

use std::borrow::Cow;
use std::time::Duration;

use cove_core::{Error, codes};
use serde::Serialize;
use serde_json::json;

/// An error result of a tool call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ToolError {
    code: Cow<'static, str>,
    message: Cow<'static, str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    fields: Vec<ToolFieldError>,
    #[serde(skip_serializing_if = "Option::is_none")]
    conflict: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retry_after_secs: Option<u64>,
}

/// One invalid argument.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ToolFieldError {
    /// The argument, as named in the tool's input schema (`name`, `cursor`).
    pub field: Cow<'static, str>,
    /// What is wrong with it: one of `cove_core::codes` (`required`, `too_long`, `invalid`, ...).
    pub code: &'static str,
}

/// The stable codes of tool errors. The service error codes (`not_found`, `forbidden`,
/// `unauthenticated`, `conflict`, `invalid`, `deadline_exceeded`, `rate_limited`, `internal`) keep their
/// names; these are the ones the MCP layer adds.
pub mod error_codes {
    /// The call was cancelled by the client.
    pub const CANCELLED: &str = "cancelled";
    /// The result was larger than the tool's output budget (a fault of the tool; logged).
    pub const RESULT_TOO_LARGE: &str = "result_too_large";
}

impl ToolError {
    /// An error with a code and a message. Prefer the conversions from service errors; a tool that
    /// finds a problem itself uses a code of `cove_core::codes` or [`error_codes`].
    pub fn new(code: impl Into<Cow<'static, str>>, message: impl Into<Cow<'static, str>>) -> ToolError {
        ToolError {
            code: code.into(),
            message: message.into(),
            fields: Vec::new(),
            conflict: None,
            retry_after_secs: None,
        }
    }

    /// `invalid` on one argument.
    pub fn invalid(field: impl Into<Cow<'static, str>>, code: &'static str) -> ToolError {
        ToolError::from(Error::invalid(field, code))
    }

    /// The same error with another message, for a tool that can say better what to do next. The message
    /// never contains user content or secrets.
    pub fn with_message(mut self, message: impl Into<Cow<'static, str>>) -> ToolError {
        self.message = message.into();
        self
    }

    /// The arguments do not match the input schema (a missing or unknown field, a wrong type).
    pub(crate) fn arguments(error: &serde_json::Error) -> ToolError {
        ToolError {
            fields: vec![ToolFieldError {
                field: Cow::Borrowed("arguments"),
                code: codes::INVALID,
            }],
            ..ToolError::new(
                "invalid",
                format!("The arguments do not match the input schema: {error}. Fix them and call again."),
            )
        }
    }

    /// The server failed; the cause is in its log.
    pub fn internal() -> ToolError {
        ToolError::from(Error::Internal)
    }

    /// The call ran longer than `timeout` and was stopped.
    pub(crate) fn deadline_exceeded(timeout: Duration) -> ToolError {
        ToolError::new(
            "deadline_exceeded",
            format!(
                "The call took longer than its time limit of {} s and was stopped; nothing was changed. Narrow it (a smaller limit or range) and call again.",
                timeout.as_secs().max(1)
            ),
        )
    }

    /// The client cancelled the call.
    pub(crate) fn cancelled() -> ToolError {
        ToolError::new(error_codes::CANCELLED, "The call was cancelled by the client.")
    }

    /// The result was larger than `budget` bytes.
    pub(crate) fn result_too_large(budget: usize) -> ToolError {
        ToolError::new(
            error_codes::RESULT_TOO_LARGE,
            format!(
                "The result is larger than this tool's output budget of {budget} bytes. Ask for less (a smaller limit or range)."
            ),
        )
    }

    /// Renames an argument in the field errors: for a tool whose argument has another name than the
    /// service's input field (`user` for the service's `user_ref`).
    pub fn rename_field(mut self, from: &str, to: &'static str) -> ToolError {
        for field in &mut self.fields {
            if field.field == from {
                field.field = Cow::Borrowed(to);
            }
        }
        self
    }

    /// The stable code.
    pub fn code(&self) -> &str {
        &self.code
    }

    /// The English message.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// The invalid arguments (for `invalid`).
    pub fn fields(&self) -> &[ToolFieldError] {
        &self.fields
    }

    /// The conflict's code (for `conflict`).
    pub fn conflict(&self) -> Option<&'static str> {
        self.conflict
    }

    /// The text of the error result: `{"error": {...}}`.
    pub fn to_text(&self) -> String {
        json!({ "error": self }).to_string()
    }
}

impl From<Error> for ToolError {
    fn from(error: Error) -> ToolError {
        let code = error.code();
        let mut tool_error = ToolError::new(code, "");
        tool_error.message = Cow::Borrowed(match &error {
            Error::NotFound => {
                "Not found, or not visible with this connection's access. Check the name or id; the list tools show what exists."
            }
            Error::Forbidden => {
                "Not allowed: this connection's user or token lacks the permission or scope for this action."
            }
            Error::Unauthenticated => {
                "This needs a signed-in user: connect with an access token (Authorization: Bearer <token>)."
            }
            Error::Conflict { code } => conflict_message(code),
            Error::Invalid { fields } if fields.iter().any(|f| f.field == "cursor") => {
                "The cursor does not belong to this list or is damaged. Start again without a cursor."
            }
            Error::Invalid { fields }
                if fields
                    .iter()
                    .any(|f| f.field == "new_owner" && f.code == codes::IS_OWNER) =>
            {
                "The repository belongs to this owner already. Choose another new owner."
            }
            Error::Invalid { fields } if fields.iter().any(|f| f.code == codes::IS_OWNER) => {
                "The user owns the repository and has full access already; an owner is never a collaborator."
            }
            Error::Invalid { fields }
                if fields
                    .iter()
                    .any(|f| f.field == "user" && f.code == codes::DISABLED) =>
            {
                "The user is disabled. Only active users can be collaborators; an administrator can enable the user first."
            }
            Error::Invalid { fields } if fields.iter().any(|f| f.code == codes::NOT_ASSIGNABLE) => {
                "The user cannot be assigned: only active users with write access to the repository can. list_collaborators shows who has it."
            }
            Error::Invalid { fields } if fields.iter().any(|f| f.code == codes::DEPENDENCY_CYCLE) => {
                "The link would make issues block each other in a circle. Pick another issue, or remove the link the other way round first."
            }
            Error::Invalid { fields } if fields.iter().any(|f| f.code == codes::TOO_MANY_DEPENDENCIES) => {
                "An issue has at most 100 blockers and blocks at most 100 issues. Remove links first."
            }
            Error::Invalid { fields } if fields.iter().any(|f| f.code == codes::UNKNOWN) => {
                "A label, milestone or user you named does not exist here. list_labels and list_milestones show what exists."
            }
            Error::Invalid { .. } => "Invalid arguments: fix the fields listed in `fields` and call again.",
            Error::DeadlineExceeded => {
                "The call took too long and was stopped; nothing was changed. Narrow it and call again."
            }
            Error::RateLimited { .. } => "Too many calls. Wait `retry_after_secs` seconds and call again.",
            _ => "The server failed; its log has the cause. Calling again may help.",
        });
        match error {
            Error::Conflict { code } => tool_error.conflict = Some(code),
            Error::Invalid { fields } => {
                tool_error.fields = fields
                    .into_iter()
                    .map(|f| ToolFieldError {
                        field: f.field,
                        code: f.code,
                    })
                    .collect();
            }
            Error::RateLimited { retry_after } => {
                tool_error.retry_after_secs = Some(retry_after.as_secs().max(1));
            }
            _ => {}
        }
        tool_error
    }
}

/// The message of a conflict, by its code.
fn conflict_message(code: &str) -> &'static str {
    match code {
        codes::NAME_TAKEN => "The name is taken. Choose another name.",
        codes::EMAIL_TAKEN => "The e-mail address belongs to another user. Use another address.",
        codes::LAST_ADMIN => {
            "This would leave the instance without an active administrator. Make another user an administrator first."
        }
        codes::ADMIN_EXISTS => "The instance has an administrator already.",
        codes::ALREADY_EXISTS => "Something with these unique values exists already.",
        codes::REFERENCE_CONFLICT => "Something this refers to is missing, or something still refers to it.",
        codes::REPOSITORY_ARCHIVED => {
            "The repository is archived and read-only. An administrator of the repository can take it out of the archive."
        }
        codes::CURRENT_VERSION => {
            "The newest version is the current text and stays. Edit the content first, or delete an earlier version."
        }
        codes::CONVERSATION_LOCKED => {
            "The conversation is locked: only collaborators may comment or react. A writer can unlock it with unlock_issue."
        }
        codes::PIN_LIMIT => {
            "Three issues are pinned in this repository already. Unpin one (unpin_issue) or give pin_issue a position to move a pinned one."
        }
        codes::COLLABORATOR_EXISTS => {
            "The user is a collaborator already. Use set_collaborator_role to change their role."
        }
        codes::NOT_COLLABORATOR => {
            "The user is not a collaborator of this repository. list_collaborators shows who is."
        }
        codes::LAST_OWNER => {
            "This would leave the organization without an owner. Add another owner to the owners team first."
        }
        codes::OWNERS_TEAM => {
            "The owners team keeps its name, role, units and reach and cannot be deleted; only its description and members change."
        }
        codes::TEAM_MEMBER_EXISTS => "The user is in the team already. list_team_members shows who is.",
        codes::NOT_TEAM_MEMBER => "The user is not in this team. list_team_members shows who is.",
        codes::NOT_MEMBER => {
            "The user is not a member of this organization. list_organization_members shows who is."
        }
        codes::TEAM_REPOSITORY_EXISTS => {
            "The repository is in the team's list already. list_team_repositories shows the list."
        }
        codes::NOT_TEAM_REPOSITORY => {
            "The repository is not in the team's list. list_team_repositories shows the list."
        }
        codes::INCLUDES_ALL_REPOSITORIES => {
            "The team covers every repository of the organization and has no list. Turn includes_all_repositories off with update_team to use a list."
        }
        codes::HAS_REPOSITORIES => {
            "The organization still owns repositories. Transfer them (start_transfer) or delete them first."
        }
        codes::TRANSFER_PENDING => {
            "The repository has a pending transfer. Accept, decline or cancel it first (get_transfer shows it)."
        }
        codes::HAS_OPEN_BLOCKERS => {
            "The issue has open blockers and this repository does not allow closing it then. Close the blockers (get_issue_dependencies), remove the dependency, or turn block_close_with_open_blockers off with update_issue_settings."
        }
        codes::STALE_BOARD => {
            "The board changed since you read it, or a neighbour card or column moved away. Read it again with get_project and decide the move again."
        }
        codes::DEFAULT_COLUMN => {
            "The default column cannot be deleted. Make another column the default with update_project_column (default: true) first."
        }
        codes::PROJECT_CLOSED => {
            "The project is closed and takes no new cards. Reopen it with update_project (state open)."
        }
        codes::TIME_TRACKING_DISABLED => {
            "Time tracking is switched off for this repository. An administrator turns it on with update_issue_settings."
        }
        codes::STOPWATCH_RUNNING => {
            "Your stopwatch runs on another issue. Stop or cancel it first (track_time status shows where)."
        }
        codes::NO_STOPWATCH => {
            "You have no stopwatch running on this issue. Start one with track_time start."
        }
        _ => {
            "The call contradicts the current state (see `conflict`). Read the current state and decide again."
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cove_core::FieldError;
    use serde_json::{Value, json};

    fn rendered(error: ToolError) -> Value {
        serde_json::from_str(&error.to_text()).unwrap()
    }

    #[test]
    fn service_errors_keep_their_codes_and_details() {
        let invalid = rendered(ToolError::from(Error::Invalid {
            fields: vec![
                FieldError::new("name", codes::TOO_LONG),
                FieldError::new("email", codes::REQUIRED),
            ],
        }));
        assert_eq!(invalid["error"]["code"], "invalid");
        assert_eq!(
            invalid["error"]["fields"],
            json!([{ "field": "name", "code": "too_long" }, { "field": "email", "code": "required" }])
        );

        let conflict = rendered(ToolError::from(Error::conflict(codes::NAME_TAKEN)));
        assert_eq!(conflict["error"]["code"], "conflict");
        assert_eq!(conflict["error"]["conflict"], "name_taken");
        assert!(conflict["error"].get("fields").is_none());

        let limited = rendered(ToolError::from(Error::RateLimited {
            retry_after: Duration::from_millis(1500),
        }));
        assert_eq!(limited["error"]["retry_after_secs"], 1);

        for (error, code) in [
            (Error::NotFound, "not_found"),
            (Error::Forbidden, "forbidden"),
            (Error::Unauthenticated, "unauthenticated"),
            (Error::DeadlineExceeded, "deadline_exceeded"),
            (Error::Internal, "internal"),
        ] {
            let error = ToolError::from(error);
            assert_eq!(error.code(), code);
            assert!(!error.message().is_empty());
        }
    }

    #[test]
    fn organization_conflicts_say_what_to_do() {
        for code in [
            codes::LAST_OWNER,
            codes::OWNERS_TEAM,
            codes::TEAM_MEMBER_EXISTS,
            codes::NOT_TEAM_MEMBER,
            codes::NOT_MEMBER,
            codes::TEAM_REPOSITORY_EXISTS,
            codes::NOT_TEAM_REPOSITORY,
            codes::INCLUDES_ALL_REPOSITORIES,
            codes::HAS_REPOSITORIES,
            codes::TRANSFER_PENDING,
        ] {
            let error = ToolError::from(Error::conflict(code));
            assert_eq!(error.conflict(), Some(code));
            assert!(!error.message().starts_with("The call contradicts"), "{code}");
        }
    }

    #[test]
    fn fields_can_be_renamed_to_the_tools_arguments() {
        let error = ToolError::invalid("name_prefix", codes::TOO_LONG).rename_field("name_prefix", "prefix");
        assert_eq!(error.fields()[0].field, "prefix");
        let cursor = ToolError::invalid("cursor", codes::INVALID);
        assert!(cursor.message().contains("cursor"), "{}", cursor.message());
    }
}
