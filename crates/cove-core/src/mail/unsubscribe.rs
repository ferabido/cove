//! One-click unsubscribe from a thread (E13.4, RFC 8058).
//!
//! Every notification mail carries `List-Unsubscribe: <{base_url}/unsubscribe?token=...>` and
//! `List-Unsubscribe-Post: List-Unsubscribe=One-Click`. The **token** is signed, not stored: it names a user
//! and a thread, and carries an HMAC-SHA-256 under a key generated on first use and kept in the `meta`
//! table (`mail.signing_key`). Anyone who holds the mail can unsubscribe that user from that thread, which
//! is what one-click means and all it can do (it mutes one thread; a later mention still notifies, as with
//! a mute in the web UI). A forged token fails the signature. Tokens do not expire: old mail keeps working.
//!
//! The web page shows what the token would do on `GET` ([`describe`]) and acts on `POST` ([`unsubscribe`]),
//! so a mail scanner that fetches links does not unsubscribe anybody.

use base64ct::{Base64UrlUnpadded, Encoding};
use cove_store::ids::{IssueId, UserId};
use cove_store::meta;
use cove_store::notifications as thread_store;
use cove_store::repos as repo_store;
use cove_store::watching as watch_store;
use ring::hmac;

use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;

const KEY: &str = "mail.signing_key";
/// What a token is for; part of what is signed, so other signed values never verify as this.
const PURPOSE: &str = "unsubscribe-thread";

/// The signing key of the instance; made on first use.
pub(crate) async fn signing_key(ctx: &Ctx) -> Result<hmac::Key, Error> {
    let stored = meta::get(ctx.store().reader(), KEY).await?;
    let bytes = match stored.and_then(|text| Base64UrlUnpadded::decode_vec(&text).ok()) {
        Some(bytes) if bytes.len() == 32 => bytes,
        _ => {
            let mut fresh = [0u8; 32];
            getrandom::fill(&mut fresh).map_err(|error| {
                tracing::error!(%error, "no randomness for the mail signing key");
                Error::Internal
            })?;
            let mut uow = ctx.write(&Actor::System).await?;
            let now = uow.now();
            // Two requests may race to make it: the first stored key wins.
            let current = meta::get(uow.tx(), KEY).await?;
            let bytes = match current.and_then(|text| Base64UrlUnpadded::decode_vec(&text).ok()) {
                Some(bytes) if bytes.len() == 32 => bytes,
                _ => {
                    meta::set(uow.tx(), KEY, &Base64UrlUnpadded::encode_string(&fresh), now).await?;
                    fresh.to_vec()
                }
            };
            uow.commit().await?;
            bytes
        }
    };
    Ok(hmac::Key::new(hmac::HMAC_SHA256, &bytes))
}

fn signed_part(purpose: &str, user: UserId, issue: IssueId) -> String {
    format!("{purpose}.{}.{}", user.get(), issue.get())
}

/// The token that unsubscribes `user` from `issue`.
pub(crate) fn make_token(key: &hmac::Key, user: UserId, issue: IssueId) -> String {
    make_token_for(key, PURPOSE, user, issue)
}

/// A token for `purpose` (what is signed with it; tokens of one purpose never verify as another).
pub(crate) fn make_token_for(key: &hmac::Key, purpose: &str, user: UserId, issue: IssueId) -> String {
    let part = signed_part(purpose, user, issue);
    let tag = hmac::sign(key, part.as_bytes());
    format!(
        "{}.{}.{}",
        user.get(),
        issue.get(),
        Base64UrlUnpadded::encode_string(tag.as_ref())
    )
}

/// The user and thread of a token whose signature holds.
fn open_token(key: &hmac::Key, token: &str) -> Option<(UserId, IssueId)> {
    open_token_for(key, PURPOSE, token)
}

/// The user and thread of a token of `purpose` whose signature holds.
pub(crate) fn open_token_for(key: &hmac::Key, purpose: &str, token: &str) -> Option<(UserId, IssueId)> {
    let mut parts = token.trim().split('.');
    let user = UserId::new(parts.next()?.parse().ok()?);
    let issue = IssueId::new(parts.next()?.parse().ok()?);
    let tag = Base64UrlUnpadded::decode_vec(parts.next()?).ok()?;
    if parts.next().is_some() {
        return None;
    }
    hmac::verify(key, signed_part(purpose, user, issue).as_bytes(), &tag)
        .ok()
        .map(|()| (user, issue))
}

/// What a token would unsubscribe from.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct UnsubscribeTarget {
    /// The repository as `owner/name`.
    pub repository: String,
    /// The thread's number.
    pub number: i64,
    /// The thread's title.
    pub title: String,
    /// Whether the user already muted it.
    pub muted: bool,
}

async fn resolve(ctx: &Ctx, token: &str) -> Result<(UserId, IssueId, UnsubscribeTarget), Error> {
    let key = signing_key(ctx).await?;
    let (user, issue) = open_token(&key, token).ok_or(Error::NotFound)?;
    let reader = ctx.store().reader();
    let thread = thread_store::thread(reader, issue)
        .await?
        .ok_or(Error::NotFound)?;
    let repo = repo_store::get(ctx.store().reader(), thread.repository_id)
        .await?
        .ok_or(Error::NotFound)?;
    let title = cove_store::issues::get_by_number(ctx.store().reader(), thread.repository_id, thread.number)
        .await?
        .map(|row| row.title)
        .unwrap_or_default();
    let muted = watch_store::subscription(ctx.store().reader(), issue, user)
        .await?
        .is_some_and(|row| !row.subscribed);
    Ok((
        user,
        issue,
        UnsubscribeTarget {
            repository: format!("{}/{}", repo.owner_name, repo.name),
            number: thread.number,
            title,
            muted,
        },
    ))
}

/// What the token of an unsubscribe link is about, for the confirmation page. Needs no sign-in: the signed
/// token is the authority.
///
/// Errors: `NotFound` for a token that is forged, malformed, or names a thread that is gone.
pub async fn describe(ctx: &Ctx, token: &str) -> Result<UnsubscribeTarget, Error> {
    resolve(ctx, token).await.map(|(_, _, target)| target)
}

/// Mutes the thread of the token for its user: no more notifications about it (an explicit choice that
/// automatic subscription does not undo; a direct mention still notifies). Doing it twice changes nothing.
///
/// Errors: `NotFound` for a token that is forged, malformed, or names a thread that is gone.
pub async fn unsubscribe(ctx: &Ctx, token: &str) -> Result<UnsubscribeTarget, Error> {
    let (user, issue, mut target) = resolve(ctx, token).await?;
    let mut uow = ctx.write(&Actor::System).await?;
    let now = uow.now();
    watch_store::set_subscription(uow.tx(), issue, user, false, "manual", now).await?;
    uow.commit().await?;
    target.muted = true;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(byte: u8) -> hmac::Key {
        hmac::Key::new(hmac::HMAC_SHA256, &[byte; 32])
    }

    #[test]
    fn a_token_opens_only_with_its_own_key_and_unchanged() {
        let token = make_token(&key(1), UserId::new(7), IssueId::new(42));
        assert_eq!(
            open_token(&key(1), &token),
            Some((UserId::new(7), IssueId::new(42)))
        );
        assert_eq!(open_token(&key(2), &token), None, "another key");
        let forged = token.replacen("42", "43", 1);
        assert_eq!(open_token(&key(1), &forged), None, "another thread");
        let other_user = token.replacen("7.", "8.", 1);
        assert_eq!(open_token(&key(1), &other_user), None, "another user");
        for bad in [
            "",
            "1.2",
            "1.2.",
            "a.b.c",
            "1.2.AAAA.extra",
            &format!("{token}.x"),
        ] {
            assert_eq!(open_token(&key(1), bad), None, "{bad}");
        }
    }
}
