//! Pieces the command tools of several toolsets share: the confirmation of destructive tools, the
//! idempotency key and the reading of a repository argument.

use cove_core::RepoId;
use cove_core::codes;
use cove_core::repos::RepoRef;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::error::ToolError;

/// The description of the `confirm` argument of a destructive tool is on the tool's own input field; this
/// compares it with the target's name (case does not matter: names are unique without regard to case).
/// A mismatch is `invalid` on `confirm` and nothing has happened yet.
pub(crate) fn check_confirm(given: &str, target: &str) -> Result<(), ToolError> {
    if given.trim().to_lowercase() == target.to_lowercase() {
        Ok(())
    } else {
        Err(ToolError::invalid("confirm", codes::INCORRECT))
    }
}

/// A repository given by id or by owner and name.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum RepositoryArg {
    /// The numeric id from an earlier result.
    Id(i64),
    /// The owner's user name and the repository's name.
    Name(RepositoryName),
}

/// The name of a repository: `owner` and `name`.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RepositoryName {
    /// The owner's user name.
    pub owner: String,
    /// The repository's name.
    pub name: String,
}

impl From<RepositoryArg> for RepoRef {
    fn from(repository: RepositoryArg) -> RepoRef {
        match repository {
            RepositoryArg::Id(id) => RepoRef::Id(RepoId::new(id)),
            RepositoryArg::Name(RepositoryName { owner, name }) => RepoRef::name(owner, name),
        }
    }
}
