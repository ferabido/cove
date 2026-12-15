//! The addresses mail goes to (E13.4; extended with verification in E13.5).

use cove_store::ids::UserId;
use cove_store::users as user_store;

use crate::ctx::Ctx;
use crate::error::Error;

/// The address notification mail to `user` goes to: the primary address of an active account. `None` when
/// the account is gone or disabled.
pub(crate) async fn deliverable_address(ctx: &Ctx, user: UserId) -> Result<Option<String>, Error> {
    let Some(row) = user_store::get(ctx.store().reader(), user).await? else {
        return Ok(None);
    };
    if row.state != "active" || row.email.is_empty() {
        return Ok(None);
    }
    Ok(Some(row.email))
}
