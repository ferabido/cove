//! The typed errors of the services: codes, not texts.
//!
//! An interface turns an [`Error`] into its own form (an MCP error result, an HTTP status with a JSON body,
//! a translated message on a page) by its [`code`](Error::code) and its data. The `Display` texts are for
//! logs only.

use std::borrow::Cow;
use std::time::Duration;

use cove_store::StoreError;
use serde::Serialize;

/// The error of a service call.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The thing does not exist, or the actor may not know that it exists. Private things answer this,
    /// never [`Error::Forbidden`].
    #[error("not found")]
    NotFound,
    /// The actor may see the thing but not do this.
    #[error("forbidden")]
    Forbidden,
    /// The call needs a signed-in actor (anonymous), or the credentials were not accepted.
    #[error("authentication required")]
    Unauthenticated,
    /// The call contradicts the current state, for example a name that is taken. `code` says which
    /// conflict (one of [`codes`]).
    #[error("conflict: {code}")]
    Conflict {
        /// A stable code from [`codes`].
        code: &'static str,
    },
    /// The input is invalid; every invalid field is listed.
    #[error("invalid input: {}", describe(fields))]
    Invalid {
        /// The invalid fields, in input order.
        fields: Vec<FieldError>,
    },
    /// The call ran out of time: the deadline of the request it answers
    /// ([`deadline::with_deadline`](crate::deadline::with_deadline)) or the service's own limit passed, and
    /// the library work was cancelled. Nothing was changed; the call may be repeated, perhaps narrower.
    #[error("deadline exceeded")]
    DeadlineExceeded,
    /// Too many attempts; try again after `retry_after`.
    #[error("rate limited, retry after {retry_after:?}")]
    RateLimited {
        /// How long to wait.
        retry_after: Duration,
    },
    /// Something failed inside the server. The cause was logged where it happened.
    #[error("internal error")]
    Internal,
}

fn describe(fields: &[FieldError]) -> String {
    fields
        .iter()
        .map(|f| format!("{} {}", f.field, f.code))
        .collect::<Vec<_>>()
        .join(", ")
}

impl Error {
    /// The stable code of the error's kind: `not_found`, `forbidden`, `unauthenticated`, `conflict`,
    /// `invalid`, `deadline_exceeded`, `rate_limited` or `internal`. Details are in the variant's data (the
    /// conflict's code, the field errors).
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::Forbidden => "forbidden",
            Self::Unauthenticated => "unauthenticated",
            Self::Conflict { .. } => "conflict",
            Self::Invalid { .. } => "invalid",
            Self::DeadlineExceeded => "deadline_exceeded",
            Self::RateLimited { .. } => "rate_limited",
            Self::Internal => "internal",
        }
    }

    /// [`Error::Conflict`] with `code`.
    pub fn conflict(code: &'static str) -> Self {
        Self::Conflict { code }
    }

    /// [`Error::Invalid`] with one field error.
    pub fn invalid(field: impl Into<Cow<'static, str>>, code: &'static str) -> Self {
        Self::Invalid {
            fields: vec![FieldError::new(field, code)],
        }
    }
}

/// One invalid field of an input.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FieldError {
    /// The field, as named in the input type (`name`, `email`, `page.cursor`).
    pub field: Cow<'static, str>,
    /// What is wrong with it, one of [`codes`].
    pub code: &'static str,
}

impl FieldError {
    /// A field error.
    pub fn new(field: impl Into<Cow<'static, str>>, code: &'static str) -> Self {
        Self {
            field: field.into(),
            code,
        }
    }
}

/// Collects the field errors of an input, so one call reports all of them.
#[derive(Debug, Default)]
pub(crate) struct Validation {
    fields: Vec<FieldError>,
}

impl Validation {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Records the outcome of one field's check (`Err(code)`).
    pub(crate) fn check(&mut self, field: &'static str, outcome: Result<(), &'static str>) {
        if let Err(code) = outcome {
            self.fields.push(FieldError::new(field, code));
        }
    }

    /// `Ok` when no field failed, otherwise [`Error::Invalid`] with all of them.
    pub(crate) fn finish(self) -> Result<(), Error> {
        if self.fields.is_empty() {
            Ok(())
        } else {
            Err(Error::Invalid { fields: self.fields })
        }
    }
}

impl From<StoreError> for Error {
    /// Missing rows become [`Error::NotFound`], unique violations a generic [`Error::Conflict`], references
    /// [`codes::REFERENCE_CONFLICT`]. Everything else is a fault of the server: logged here, with the
    /// store's message (which names tables and columns, never values), and answered as
    /// [`Error::Internal`]. Services check uniqueness and references themselves where they want a
    /// precise code; these mappings are the backstop.
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::NotFound => Self::NotFound,
            StoreError::Conflict { .. } => Self::conflict(codes::ALREADY_EXISTS),
            StoreError::ForeignKey { .. } => Self::conflict(codes::REFERENCE_CONFLICT),
            error => {
                tracing::error!(error = %error, "store error in a service call");
                eprintln!(
                    "TMPDEBUG store error: {error:?} LASTSQL {}",
                    cove_store::db::LAST_SQL.lock().unwrap()
                );
                Self::Internal
            }
        }
    }
}

/// The stable codes of [`Error::Conflict`] and [`FieldError`]. Interfaces translate them; a code once
/// released is never renamed.
pub mod codes {
    // Field codes.

    /// A required field is missing or empty.
    pub const REQUIRED: &str = "required";
    /// The value is longer than allowed.
    pub const TOO_LONG: &str = "too_long";
    /// The value is shorter than allowed.
    pub const TOO_SHORT: &str = "too_short";
    /// The value has a form or characters that are not allowed.
    pub const INVALID: &str = "invalid";
    /// The name is reserved.
    pub const RESERVED: &str = "reserved";
    /// The number is outside the allowed range.
    pub const OUT_OF_RANGE: &str = "out_of_range";
    /// The password is one of the most common passwords.
    pub const TOO_COMMON: &str = "too_common";
    /// The value does not match (the current password when changing it).
    pub const INCORRECT: &str = "incorrect";
    /// A time that must lie in the future does not (an expiry).
    pub const IN_THE_PAST: &str = "in_the_past";
    /// The value names something that does not exist (the owner of a new repository, a branch).
    pub const UNKNOWN: &str = "unknown";
    /// A repository does not exist or may not be seen by the one it is meant for (one code for both, so
    /// nothing is revealed).
    pub const UNKNOWN_REPOSITORY: &str = "unknown_repository";
    /// The value names a disabled user account (a new collaborator).
    pub const DISABLED: &str = "disabled";
    /// The value names the repository's owner, who cannot be its collaborator (nor the new owner of a
    /// transfer).
    pub const IS_OWNER: &str = "is_owner";
    /// The value names a user who may not take part in the issues of the repository, so they cannot be
    /// assigned (E10.6).
    pub const NOT_ASSIGNABLE: &str = "not_assignable";
    /// The value is not allowed here (an e-mail domain outside the sign-up allow-list).
    pub const NOT_ALLOWED: &str = "not_allowed";
    /// The upload is not a picture the instance can read, or too large in pixels.
    pub const INVALID_IMAGE: &str = "invalid_image";
    /// The file is larger than the limit of the instance (E15.1).
    pub const TOO_LARGE: &str = "too_large";

    // Conflict codes.

    /// Something with the same unique key exists (the generic code; services use precise ones).
    pub const ALREADY_EXISTS: &str = "already_exists";
    /// A referenced thing is missing, or the thing is still referenced.
    pub const REFERENCE_CONFLICT: &str = "reference_conflict";
    /// Something with this name exists: a user, a token of the same user, a repository of the same owner
    /// (names are compared without regard to case).
    pub const NAME_TAKEN: &str = "name_taken";
    /// A user with this e-mail address exists (compared without regard to case).
    pub const EMAIL_TAKEN: &str = "email_taken";
    /// The change would leave the instance without an active administrator.
    pub const LAST_ADMIN: &str = "last_admin";
    /// The instance has an active administrator already: the bootstrap of the first one is over.
    pub const ADMIN_EXISTS: &str = "admin_exists";
    /// The newest version of a content is its current text and cannot be deleted from the history (E10.20).
    pub const CURRENT_VERSION: &str = "current_version";
    /// A release exists for this tag already (E15.2).
    pub const RELEASE_EXISTS: &str = "release_exists";
    /// A release has a file of this name already (E15.2).
    pub const ATTACHMENT_EXISTS: &str = "attachment_exists";
    /// The release, issue or comment has as many files as it may have (E15.1).
    pub const TOO_MANY_ATTACHMENTS: &str = "too_many_attachments";
    /// The archive would be larger than the instance serves (E15.3).
    pub const ARCHIVE_TOO_LARGE: &str = "archive_too_large";
    /// The repository is archived: it is read-only until an admin unarchives it.
    pub const REPOSITORY_ARCHIVED: &str = "repository_archived";
    /// The repository is a pull mirror: its content follows a remote and cannot be changed here (E18.2).
    pub const REPOSITORY_IS_MIRROR: &str = "repository_is_mirror";
    /// The conversation is locked: only collaborators may comment or react (E10.16).
    pub const CONVERSATION_LOCKED: &str = "conversation_locked";
    /// The repository has three pinned issues already: unpin one first (E10.16).
    pub const PIN_LIMIT: &str = "pin_limit";
    /// The user is a collaborator of the repository already (change the role instead).
    pub const COLLABORATOR_EXISTS: &str = "collaborator_exists";
    /// The user is no collaborator of the repository (the owner never is).
    pub const NOT_COLLABORATOR: &str = "not_collaborator";
    /// The organization still owns repositories: transfer or delete them first.
    pub const HAS_REPOSITORIES: &str = "has_repositories";
    /// The repository has a pending transfer already: it is accepted, declined or cancelled first.
    pub const TRANSFER_PENDING: &str = "transfer_pending";
    /// The change would leave the organization without an owner (the last member of its owners team
    /// leaves or is removed).
    pub const LAST_OWNER: &str = "last_owner";
    /// The account owns repositories: transfer or delete them before deleting the account.
    pub const OWNS_REPOSITORIES: &str = "owns_repositories";
    /// The owners team keeps its name, role, units and reach and cannot be deleted; only its description
    /// and members change.
    pub const OWNERS_TEAM: &str = "owners_team";
    /// The user is in the team already.
    pub const TEAM_MEMBER_EXISTS: &str = "team_member_exists";
    /// The user is not in the team.
    pub const NOT_TEAM_MEMBER: &str = "not_team_member";
    /// The user is no member of the organization.
    pub const NOT_MEMBER: &str = "not_member";
    /// The repository is in the team's list already.
    pub const TEAM_REPOSITORY_EXISTS: &str = "team_repository_exists";
    /// The repository is not in the team's list.
    pub const NOT_TEAM_REPOSITORY: &str = "not_team_repository";
    /// The team covers every repository of its organization: it has no list to change.
    pub const INCLUDES_ALL_REPOSITORIES: &str = "includes_all_repositories";
    /// The user has a second factor: the password alone does not sign in (use the two-step sign-in).
    pub const SECOND_FACTOR_REQUIRED: &str = "second_factor_required";
    /// An authenticator app is set up already; remove it before enrolling another.
    pub const TOTP_ENABLED: &str = "totp_enabled";
    /// The issue has open blockers and the repository does not allow closing it then (E10.17).
    pub const HAS_OPEN_BLOCKERS: &str = "has_open_blockers";
    /// The dependency would make issues block each other in a circle (E10.17).
    pub const DEPENDENCY_CYCLE: &str = "dependency_cycle";
    /// An issue blocks at most this many others, and is blocked by at most this many (E10.17).
    pub const TOO_MANY_DEPENDENCIES: &str = "too_many_dependencies";
    /// A board move named a neighbour that is no longer where the client saw it, or the project changed since
    /// the version the client sent (E21.1): load the board again.
    pub const STALE_BOARD: &str = "stale_board";
    /// The default column of a project cannot be deleted (make another column the default first).
    pub const DEFAULT_COLUMN: &str = "default_column";
    /// A closed project takes no new cards.
    pub const PROJECT_CLOSED: &str = "project_closed";
    /// Time tracking is switched off for the repository (E10.18).
    pub const TIME_TRACKING_DISABLED: &str = "time_tracking_disabled";
    /// The user has a stopwatch running already, on this or another issue (E10.18).
    pub const STOPWATCH_RUNNING: &str = "stopwatch_running";
    /// The user has no stopwatch running on the issue (E10.18).
    pub const NO_STOPWATCH: &str = "no_stopwatch";
    /// The SSH key is refused as too weak (DSA, or RSA with fewer than 3072 bits).
    pub const WEAK_KEY: &str = "weak_key";
    /// The SSH key has a type the server does not accept (certificates, unknown algorithms).
    pub const UNSUPPORTED_KEY_TYPE: &str = "unsupported_key_type";
    /// The SSH key is on the instance already, as a user key or a deploy key.
    pub const KEY_TAKEN: &str = "key_taken";
    /// The limit of what one account may have is reached (SSH keys).
    pub const LIMIT_REACHED: &str = "limit_reached";
    /// What was sent is a secret key, not a public key (E20.4).
    pub const SECRET_KEY: &str = "secret_key";
    /// A push is refused because a new commit carries no verified signature (E20.7).
    pub const SIGNED_COMMITS_REQUIRED: &str = "signed_commits_required";
    /// The instance sends no e-mail (`mail.enabled` is off).
    pub const MAIL_DISABLED: &str = "mail_disabled";
    /// The primary e-mail address cannot be removed.
    pub const PRIMARY_EMAIL: &str = "primary_email";
    /// An e-mail address that was not verified cannot be made the primary one.
    pub const UNVERIFIED_EMAIL: &str = "unverified_email";
    /// The kind of authentication source is not implemented yet.
    pub const NOT_IMPLEMENTED: &str = "not_implemented";
    /// The run is not done yet, so it cannot run again (E22.3).
    pub const NOT_DONE: &str = "not_done";
    /// The run does not wait for an approval (E22.3).
    pub const NOT_WAITING: &str = "not_waiting";
    /// This would leave the user no way to sign in (the last identity of an account without a password
    /// or passkey), or the instance no enabled source while local passwords are off.
    pub const LAST_SIGN_IN_METHOD: &str = "last_sign_in_method";
    /// The source still has users who can sign in only through it.
    pub const SOURCE_IN_USE: &str = "source_in_use";
    /// The identity at the source belongs to another account.
    pub const IDENTITY_TAKEN: &str = "identity_taken";
    /// The account already has an identity at this source.
    pub const IDENTITY_EXISTS: &str = "identity_exists";
    /// Registration through the source is not allowed (policy `closed`, domain, `auto_register` off).
    pub const REGISTRATION_NOT_ALLOWED: &str = "registration_not_allowed";
    /// The provider did not give a verified e-mail address, or none.
    pub const EMAIL_NOT_VERIFIED: &str = "email_not_verified";
    /// The person is not in the group the source requires.
    pub const GROUP_REQUIRED: &str = "group_required";
    /// The account waits for an administrator's approval.
    pub const AWAITING_APPROVAL: &str = "awaiting_approval";
    /// The provider could not be reached or answered something unusable.
    pub const PROVIDER_UNAVAILABLE: &str = "provider_unavailable";
    /// The instance has no HTTP client for authentication sources.
    pub const NO_HTTP_CLIENT: &str = "no_http_client";
    /// An owner's package storage would exceed its quota (E23.1).
    pub const QUOTA_EXCEEDED: &str = "quota_exceeded";
    /// The instance has no LDAP or SMTP connector for authentication sources.
    pub const NO_DIRECTORY_CLIENT: &str = "no_directory_client";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_stable() {
        let all = [
            (Error::NotFound, "not_found"),
            (Error::Forbidden, "forbidden"),
            (Error::Unauthenticated, "unauthenticated"),
            (Error::conflict(codes::NAME_TAKEN), "conflict"),
            (Error::invalid("name", codes::REQUIRED), "invalid"),
            (Error::DeadlineExceeded, "deadline_exceeded"),
            (
                Error::RateLimited {
                    retry_after: Duration::from_secs(1),
                },
                "rate_limited",
            ),
            (Error::Internal, "internal"),
        ];
        for (error, code) in all {
            assert_eq!(error.code(), code);
        }
    }

    #[test]
    fn store_errors_map_to_codes() {
        assert_eq!(Error::from(StoreError::NotFound), Error::NotFound);
        assert_eq!(
            Error::from(StoreError::Conflict {
                message: "UNIQUE constraint failed: users.lower_name".into()
            }),
            Error::conflict(codes::ALREADY_EXISTS)
        );
        assert_eq!(
            Error::from(StoreError::ForeignKey {
                message: "FOREIGN KEY constraint failed".into()
            }),
            Error::conflict(codes::REFERENCE_CONFLICT)
        );
        assert_eq!(Error::from(StoreError::PoolTimeout), Error::Internal);
        assert_eq!(Error::from(StoreError::Closed), Error::Internal);
        assert_eq!(
            Error::from(StoreError::Constraint {
                message: "NOT NULL constraint failed: users.name".into()
            }),
            Error::Internal
        );
    }

    #[test]
    fn validation_collects_every_field() {
        let mut v = Validation::new();
        v.check("name", Err(codes::REQUIRED));
        v.check("display_name", Ok(()));
        v.check("email", Err(codes::INVALID));
        let error = v.finish().unwrap_err();
        assert_eq!(
            error,
            Error::Invalid {
                fields: vec![
                    FieldError::new("name", codes::REQUIRED),
                    FieldError::new("email", codes::INVALID)
                ]
            }
        );
        assert_eq!(error.to_string(), "invalid input: name required, email invalid");
        assert_eq!(Validation::new().finish(), Ok(()));
    }
}
