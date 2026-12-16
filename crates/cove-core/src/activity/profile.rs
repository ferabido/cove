//! The profile README (E17.6): the README of a user's `.profile` repository, shown on their profile.

use serde::Serialize;

use crate::actor::Actor;
use crate::code::{self, ReadFile};
use crate::ctx::Ctx;
use crate::error::Error;
use crate::repos::RepoRef;
use crate::users::UserRef;

/// The name of the repository whose README is the profile README.
pub const PROFILE_REPOSITORY: &str = ".profile";
/// The files tried, in this order.
const FILES: [&str; 3] = ["README.md", "readme.md", "README"];
/// The most bytes of the README that are read.
pub const MAX_BYTES: u64 = 64 * 1024;

/// The README of a profile.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ProfileReadme {
    /// The repository it comes from, as `owner/name`.
    pub repository: String,
    /// The file.
    pub path: String,
    /// The Markdown source (user content).
    pub text: String,
    /// The file is longer than what was read.
    pub truncated: bool,
}

/// The README of the user's `.profile` repository, when the actor may read that repository and it has one.
/// `None` otherwise (a private `.profile` of someone else looks like none).
///
/// Errors: `Unauthenticated`, `Forbidden` (a token without `read:repository`), `NotFound` (no such user).
pub async fn get_profile_readme(
    ctx: &Ctx,
    actor: &Actor,
    user: UserRef,
) -> Result<Option<ProfileReadme>, Error> {
    let target = crate::users::visible_user_id(ctx, actor, &user).await?;
    let owner = crate::users::get_user(ctx, actor, UserRef::Id(target))
        .await?
        .name;
    for file in FILES {
        let read = code::read_file(
            ctx,
            actor,
            ReadFile {
                repo: RepoRef::name(owner.clone(), PROFILE_REPOSITORY),
                rev: None,
                path: file.to_owned(),
                lines: None,
                max_bytes: Some(MAX_BYTES),
            },
        )
        .await;
        match read {
            Ok(content) => {
                let Some(text) = content.text else { continue };
                return Ok(Some(ProfileReadme {
                    repository: format!("{owner}/{PROFILE_REPOSITORY}"),
                    path: content.path,
                    text,
                    truncated: content.truncated,
                }));
            }
            // No such repository, file or branch, or a repository the actor may not read: no README.
            Err(Error::NotFound) => continue,
            Err(Error::Invalid { .. }) => continue,
            Err(other) => return Err(other),
        }
    }
    Ok(None)
}
