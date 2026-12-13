//! Idempotency keys for create commands (E03.7, `docs/mcp/design.md`): a client may pass a key of its
//! choosing; a repeat of the same create by the same actor within [`RETENTION`] finds what the first call
//! created instead of creating again.
//!
//! Only a reference (the created thing's id) is kept, never a result: the caller reads the thing again.
//! An interface does `find`, creates when nothing is found, and `remember`s the new id. Two calls with the
//! same key at the same moment can both pass `find`; the unique names of users, tokens and repositories make
//! the second create fail with a conflict, so nothing is created twice.

use std::time::Duration;

use cove_store::idempotency::{self as store, NewKey};

use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes};

/// The longest key, in characters.
pub const KEY_MAX_LEN: usize = 64;
/// How long a key counts.
pub const RETENTION: Duration = Duration::from_secs(24 * 60 * 60);

/// The name the key is filed under: all tokens of one user share it.
fn actor_name(actor: &Actor) -> Result<String, Error> {
    match actor.user_id() {
        Some(user) => Ok(format!("user:{}", user.get())),
        None if matches!(actor, Actor::System) => Ok("system".to_owned()),
        None => Err(Error::Unauthenticated),
    }
}

fn check(key: &str, field: &'static str) -> Result<(), Error> {
    if key.is_empty() {
        return Err(Error::invalid(field, codes::REQUIRED));
    }
    if key.chars().count() > KEY_MAX_LEN {
        return Err(Error::invalid(field, codes::TOO_LONG));
    }
    if key.chars().any(char::is_control) {
        return Err(Error::invalid(field, codes::INVALID));
    }
    Ok(())
}

/// The id remembered for `key` of `tool` by this actor, if the key is still valid.
///
/// Errors: `Unauthenticated`; `Invalid` on `idempotency_key` (`required`, `too_long`, `invalid`).
pub async fn find(ctx: &Ctx, actor: &Actor, tool: &str, key: &str) -> Result<Option<i64>, Error> {
    check(key, "idempotency_key")?;
    let actor = actor_name(actor)?;
    Ok(store::find(ctx.store().reader(), &actor, tool, key, ctx.now()).await?)
}

/// Remembers that `key` of `tool` by this actor created the thing with `result_id`. An existing valid key
/// stays as it is.
///
/// Errors: `Unauthenticated`; `Invalid` on `idempotency_key`.
pub async fn remember(ctx: &Ctx, actor: &Actor, tool: &str, key: &str, result_id: i64) -> Result<(), Error> {
    check(key, "idempotency_key")?;
    let actor_text = actor_name(actor)?;
    let now = ctx.now();
    let expires_at = now.checked_add(RETENTION).ok_or(Error::Internal)?;
    let mut uow = ctx.write(actor).await?;
    store::remember(
        uow.tx(),
        &NewKey {
            actor: &actor_text,
            tool,
            key,
            result_id,
            now,
            expires_at,
        },
    )
    .await?;
    uow.commit().await?;
    Ok(())
}
