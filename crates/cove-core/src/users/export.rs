//! Export of the own data as JSON (E04.11): profile, settings, metadata of tokens, grants and
//! applications (never their secrets), memberships, and the issues and comments the user wrote.
//!
//! The export is produced as a stream of chunks ([`AccountExport::next_chunk`]) that together form one
//! JSON document, so the interface can send it without holding it in memory. Everything is bounded: the
//! small lists at 1000 entries (tokens, grants and applications at 100), issues and comments at
//! [`EXPORT_ITEMS_MAX`] each (the document says in `truncated` whether a list was cut); issues and
//! comments are read in pages of 200 by keyset, never in one query.
//!
//! # What is in the document
//!
//! ```text
//! { "format": "ferabido-cove-account-export", "version": 1, "exported_at": ...,
//!   "account": { id, name, display_name, email, is_admin, created_at },
//!   "profile": { biography, website, has_avatar },
//!   "settings": { language, theme, german_address },
//!   "tokens": [ { name, prefix, scopes, read_only, expires_at, created_at, last_used_at } ],
//!   "oauth_grants": [ ... ], "oauth_applications": [ ... ],
//!   "organizations": [ { organization, team, role } ], "collaborations": [ { repository, role } ],
//!   "repositories_owned": [ ... ],
//!   "issues": [ ... ], "comments": [ ... ], "truncated": { "issues": false, "comments": false } }
//! ```
//!
//! No password hash, token value, session value, client secret or key material is ever read for it.
//! SSH keys are added with M08.

use cove_store::account as store;
use cove_store::ids::UserId;
use serde::Serialize;
use serde_json::{Value, json};

use super::{UserRef, load, policy};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::oauth::{ApplicationQuery, GrantQuery};
use crate::page::PageRequest;
use crate::tokens::TokenQuery;

/// The most issues, and the most comments, an export holds.
pub const EXPORT_ITEMS_MAX: u32 = 100_000;
/// The most entries of the small lists.
const SMALL_LIST_MAX: u32 = 1000;
/// Rows read per query for issues and comments.
const PAGE: u32 = 200;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Head,
    Issues,
    Comments,
    Done,
}

/// An export in progress; [`next_chunk`](Self::next_chunk) yields the JSON document piece by piece.
pub struct AccountExport {
    ctx: Ctx,
    user: UserId,
    phase: Phase,
    after: i64,
    emitted: u32,
    first: bool,
    truncated_issues: bool,
    truncated_comments: bool,
}

impl std::fmt::Debug for AccountExport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountExport")
            .field("user", &self.user)
            .finish_non_exhaustive()
    }
}

/// Starts the export of a user's data. The user themself (a token needs `read:user`), administrators and
/// `System` export.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn export_account(ctx: &Ctx, actor: &Actor, user: UserRef) -> Result<AccountExport, Error> {
    policy::signed_in(actor)?;
    let row = load(ctx, &user).await?;
    if !policy::sees_private(actor, row.id) {
        return Err(match actor {
            Actor::Anonymous => Error::Unauthenticated,
            _ => Error::Forbidden,
        });
    }
    Ok(AccountExport {
        ctx: ctx.clone(),
        user: row.id,
        phase: Phase::Head,
        after: 0,
        emitted: 0,
        first: true,
        truncated_issues: false,
        truncated_comments: false,
    })
}

fn text(value: &impl Serialize) -> Result<String, Error> {
    serde_json::to_string(value).map_err(|error| {
        tracing::error!(%error, "could not serialize an export item");
        Error::Internal
    })
}

impl AccountExport {
    /// The next piece of the document, or `None` when it is complete. Pieces are valid UTF-8; their
    /// concatenation is one JSON object.
    pub async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, Error> {
        match self.phase {
            Phase::Head => {
                let head = self.head().await?;
                self.phase = Phase::Issues;
                self.first = true;
                let mut out = text(&head)?;
                out.pop(); // the closing brace; the lists follow
                out.push_str(",\"issues\":[");
                Ok(Some(out.into_bytes()))
            }
            Phase::Issues => {
                let take = PAGE.min(EXPORT_ITEMS_MAX - self.emitted);
                let mut rows =
                    store::authored_issues(self.ctx.store().reader(), self.user, self.after, take + 1)
                        .await?;
                let more = rows.len() > take as usize;
                rows.truncate(take as usize);
                let mut out = String::new();
                for row in &rows {
                    if !self.first {
                        out.push(',');
                    }
                    self.first = false;
                    out.push_str(&text(&json!({
                        "repository": row.repository,
                        "number": row.number,
                        "kind": row.kind,
                        "title": row.title,
                        "body": row.body,
                        "closed": row.is_closed,
                        "created_at": row.created_at,
                        "updated_at": row.updated_at,
                    }))?);
                    self.after = row.id;
                }
                self.emitted += u32::try_from(rows.len()).unwrap_or(u32::MAX);
                if !more || self.emitted >= EXPORT_ITEMS_MAX {
                    self.truncated_issues = more;
                    self.phase = Phase::Comments;
                    self.after = 0;
                    self.emitted = 0;
                    self.first = true;
                    out.push_str("],\"comments\":[");
                }
                Ok(Some(out.into_bytes()))
            }
            Phase::Comments => {
                let take = PAGE.min(EXPORT_ITEMS_MAX - self.emitted);
                let mut rows =
                    store::authored_comments(self.ctx.store().reader(), self.user, self.after, take + 1)
                        .await?;
                let more = rows.len() > take as usize;
                rows.truncate(take as usize);
                let mut out = String::new();
                for row in &rows {
                    if !self.first {
                        out.push(',');
                    }
                    self.first = false;
                    out.push_str(&text(&json!({
                        "repository": row.repository,
                        "issue_number": row.issue_number,
                        "body": row.body,
                        "created_at": row.created_at,
                        "edited_at": row.edited_at,
                    }))?);
                    self.after = row.id;
                }
                self.emitted += u32::try_from(rows.len()).unwrap_or(u32::MAX);
                if !more || self.emitted >= EXPORT_ITEMS_MAX {
                    self.truncated_comments = more;
                    self.phase = Phase::Done;
                    out.push_str(&format!(
                        "],\"truncated\":{{\"issues\":{},\"comments\":{}}}}}",
                        self.truncated_issues, self.truncated_comments
                    ));
                }
                Ok(Some(out.into_bytes()))
            }
            Phase::Done => Ok(None),
        }
    }

    /// Reads the whole export into memory. For tests and small callers; interfaces stream with
    /// [`next_chunk`](Self::next_chunk).
    pub async fn collect(mut self) -> Result<Vec<u8>, Error> {
        let mut all = Vec::new();
        while let Some(chunk) = self.next_chunk().await? {
            all.extend_from_slice(&chunk);
        }
        Ok(all)
    }

    /// Everything but the issues and comments, as a JSON object.
    async fn head(&self) -> Result<Value, Error> {
        let ctx = &self.ctx;
        let user = self.user;
        let me = Actor::System;
        let account = super::get_user(ctx, &me, UserRef::Id(user)).await?;
        let private = account.private.as_ref().ok_or(Error::Internal)?;
        let profile = super::get_profile(ctx, &me, UserRef::Id(user)).await?;
        let preferences = super::get_preferences(ctx, &me, UserRef::Id(user)).await?;

        let small = PageRequest::first().with_limit(PageRequest::MAX_LIMIT);
        let tokens = crate::tokens::list_tokens(
            ctx,
            &me,
            TokenQuery {
                user: Some(UserRef::Id(user)),
            },
            small.clone(),
        )
        .await?;
        let grants = crate::oauth::list_grants(
            ctx,
            &me,
            GrantQuery {
                user: Some(UserRef::Id(user)),
            },
            small.clone(),
        )
        .await?;
        let applications = crate::oauth::list_applications(
            ctx,
            &me,
            ApplicationQuery {
                owner: Some(crate::oauth::ApplicationOwner::User(UserRef::Id(user))),
            },
            small,
        )
        .await?;
        let reader = ctx.store().reader();
        let teams = store::team_memberships(reader, user, SMALL_LIST_MAX).await?;
        let collaborations = store::collaborations(reader, user, SMALL_LIST_MAX).await?;
        let owned = store::owned_repositories(reader, user, SMALL_LIST_MAX).await?;

        Ok(json!({
            "format": "ferabido-cove-account-export",
            "version": 1,
            "exported_at": ctx.now(),
            "account": {
                "id": account.id,
                "name": account.name,
                "display_name": account.display_name,
                "email": private.email,
                "is_admin": private.is_admin,
                "created_at": account.created_at,
            },
            "profile": {
                "biography": profile.biography,
                "website": profile.website,
                "has_avatar": profile.avatar_version.is_some(),
            },
            "settings": {
                "language": preferences.language,
                "theme": preferences.theme.as_str(),
                "german_address": preferences.german_address,
            },
            "tokens": tokens.items,
            "oauth_grants": grants.items,
            "oauth_applications": applications.items,
            "organizations": teams.into_iter().map(|t| json!({
                "organization": t.organization, "team": t.team, "role": t.role,
            })).collect::<Vec<_>>(),
            "collaborations": collaborations.into_iter().map(|c| json!({
                "repository": c.repository, "role": c.role,
            })).collect::<Vec<_>>(),
            "repositories_owned": owned.into_iter().map(|r| json!({"id": r.id, "name": r.name})).collect::<Vec<_>>(),
        }))
    }
}
