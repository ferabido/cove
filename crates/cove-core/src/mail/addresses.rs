//! The addresses mail goes to (E13.4; extended with verification in E13.5).

use cove_store::ids::UserId;
use cove_store::users as user_store;

use crate::ctx::Ctx;
use crate::error::Error;

/// The address notification mail to `user` goes to: the primary address of an active account, if it is
/// verified. `None` when the account is gone or disabled or the address is not verified.
pub(crate) async fn deliverable_address(ctx: &Ctx, user: UserId) -> Result<Option<String>, Error> {
    let Some(row) = user_store::get(ctx.store().reader(), user).await? else {
        return Ok(None);
    };
    if row.state != "active" || row.email.is_empty() {
        return Ok(None);
    }
    let verified = cove_store::mail::emails(ctx.store().reader(), user)
        .await?
        .into_iter()
        .any(|a| a.is_primary && a.verified_at.is_some());
    Ok(verified.then_some(row.email))
}
