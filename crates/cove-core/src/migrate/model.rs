//! What a source hands to the runner: the same shapes whatever the forge (docs/dev/migrate.md).

use cove_store::Timestamp;

/// A person at the source. `key` is the stable identity inside the source (the login), `email` is known
/// only when the source shows it.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SrcUser {
    /// The login.
    pub login: String,
    /// The display name, empty when unknown.
    pub name: String,
    /// The e-mail address, empty when unknown.
    pub email: String,
}

/// The project itself.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SrcRepo {
    /// The description.
    pub description: String,
    /// The default branch.
    pub default_branch: String,
    /// The address to clone from, as the source reports it (may be empty).
    pub clone_url: String,
    /// The source says it is private.
    pub private: bool,
}

/// A label.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SrcLabel {
    /// The name.
    pub name: String,
    /// `rrggbb` or `#rrggbb`.
    pub color: String,
    /// The description.
    pub description: String,
    /// Exclusive within its scope.
    pub exclusive: bool,
}

/// A milestone.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SrcMilestone {
    /// The title (unique at the source).
    pub title: String,
    /// The description.
    pub description: String,
    /// Closed.
    pub closed: bool,
    /// The due date.
    pub due: Option<Timestamp>,
    /// Creation time.
    pub created_at: Option<Timestamp>,
    /// When it was closed.
    pub closed_at: Option<Timestamp>,
}

/// What an issue and a pull request share.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SrcItem {
    /// The number at the source (GitLab: the `iid`).
    pub number: i64,
    /// The title.
    pub title: String,
    /// The body.
    pub body: String,
    /// The author, `None` when the account is gone.
    pub author: Option<SrcUser>,
    /// Closed (a merged pull request is closed).
    pub closed: bool,
    /// Creation time.
    pub created_at: Option<Timestamp>,
    /// Last change.
    pub updated_at: Option<Timestamp>,
    /// When it was closed.
    pub closed_at: Option<Timestamp>,
    /// The names of its labels.
    pub labels: Vec<String>,
    /// The title of its milestone.
    pub milestone: Option<String>,
    /// The assignees.
    pub assignees: Vec<SrcUser>,
}

/// A pull request (merge request).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SrcPull {
    /// The shared part.
    pub item: SrcItem,
    /// Merged.
    pub merged: bool,
    /// When it was merged.
    pub merged_at: Option<Timestamp>,
    /// Who merged it.
    pub merged_by: Option<SrcUser>,
    /// The commit on the base branch.
    pub merge_commit: Option<String>,
    /// The head branch.
    pub head_branch: String,
    /// The head tip.
    pub head_sha: String,
    /// The base branch.
    pub base_branch: String,
    /// The base tip.
    pub base_sha: String,
    /// A draft.
    pub draft: bool,
}

/// A comment (a note of a merge request, a review's text).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SrcComment {
    /// The id at the source.
    pub id: String,
    /// The author.
    pub author: Option<SrcUser>,
    /// The text.
    pub body: String,
    /// Creation time.
    pub created_at: Option<Timestamp>,
    /// Last change.
    pub updated_at: Option<Timestamp>,
}

/// A file of a release.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SrcAsset {
    /// The id at the source.
    pub id: String,
    /// The file name.
    pub name: String,
    /// The media type, empty when unknown.
    pub content_type: String,
    /// The size the source states.
    pub size: u64,
    /// Where to fetch it.
    pub url: String,
    /// The URL needs the API's media type header (GitHub's asset API) rather than the plain download.
    pub api_download: bool,
}

/// A release.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SrcRelease {
    /// The id at the source.
    pub id: String,
    /// The tag.
    pub tag: String,
    /// Where the tag points.
    pub target: String,
    /// The title.
    pub title: String,
    /// The notes.
    pub body: String,
    /// A draft.
    pub draft: bool,
    /// A pre-release.
    pub prerelease: bool,
    /// The author.
    pub author: Option<SrcUser>,
    /// Creation time.
    pub created_at: Option<Timestamp>,
    /// Publication time.
    pub published_at: Option<Timestamp>,
    /// The files.
    pub assets: Vec<SrcAsset>,
}
