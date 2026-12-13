//! The typed ids of the entities, in one place.
//!
//! The markers live here rather than next to each table so that `cove-core` can name the id of an entity
//! before its table exists (an access token's repository restriction names repositories before M03). Add
//! the marker and the alias of a new entity here when its table arrives.

use crate::Id;

/// Marker of the `users` table.
pub enum UserMarker {}
/// The id of a user.
pub type UserId = Id<UserMarker>;

/// Marker of the access tokens (E04.2).
pub enum TokenMarker {}
/// The id of an access token.
pub type TokenId = Id<TokenMarker>;

/// Marker of the repositories (table `repositories`, migration 0004).
pub enum RepoMarker {}
/// The id of a repository.
pub type RepoId = Id<RepoMarker>;

/// Marker of the teams of organizations (table `teams`, migration 0012).
pub enum TeamMarker {}
/// The id of a team.
pub type TeamId = Id<TeamMarker>;
