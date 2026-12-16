//! Commit authors as users (E07.20): which account a commit's e-mail address belongs to.
//!
//! A commit names its author by name and address only. A page that lists commits links the author to the
//! account when the address is a **verified** address of an active account (the same rule Gitea uses
//! for its commit lists); an unverified or unknown address stays a plain name. The lookup is batched: one
//! query per 200 addresses, so a page of 100 commits costs one.

use serde::Serialize;

use super::rules::lower_email;
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes};

/// The most addresses one call looks up.
pub const MAX_AUTHOR_LOOKUP: usize = 500;

/// The account an address belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct CommitAuthor {
    /// The address as asked for (the first spelling when an address was given twice in different cases).
    pub email: String,
    /// The account name.
    pub user: String,
    /// The display name; empty when the user has not given one.
    pub display_name: String,
}

/// Maps e-mail addresses to the accounts that have them verified, in one batch. Addresses compare
/// without regard to case. Addresses nobody has verified, and disabled accounts, are left out of the
/// result; the order follows the first appearance of the addresses in `emails`.
///
/// Any actor may ask (also an anonymous one): the answer only connects an address the caller can read in a
/// commit to the public account name. At most [`MAX_AUTHOR_LOOKUP`] addresses.
///
/// Errors: `Invalid emails/too_long` for more addresses than that.
pub async fn commit_authors(
    ctx: &Ctx,
    _actor: &Actor,
    emails: &[String],
) -> Result<Vec<CommitAuthor>, Error> {
    if emails.len() > MAX_AUTHOR_LOOKUP {
        return Err(Error::invalid("emails", codes::TOO_LONG));
    }
    let mut asked: Vec<(String, String)> = Vec::new();
    for email in emails {
        let lower = lower_email(email.trim());
        if lower.is_empty() || asked.iter().any(|(l, _)| *l == lower) {
            continue;
        }
        asked.push((lower, email.trim().to_owned()));
    }
    if asked.is_empty() {
        return Ok(Vec::new());
    }
    let lowers: Vec<String> = asked.iter().map(|(l, _)| l.clone()).collect();
    let rows = cove_store::mail::verified_names(ctx.store().reader(), &lowers).await?;
    let mut found = Vec::new();
    for (lower, email) in asked {
        if let Some((_, user, display_name)) = rows.iter().find(|(l, _, _)| *l == lower) {
            found.push(CommitAuthor {
                email,
                user: user.clone(),
                display_name: display_name.clone(),
            });
        }
    }
    Ok(found)
}
