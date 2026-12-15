//! Sign-in by login and password checked by a source (LDAP, SMTP): the extension point of E04.13 and E04.16.
//!
//! `sessions::begin_sign_in` asks the local accounts first. When the local check fails with
//! `Unauthenticated`, [`password_sign_in`] tries the enabled password sources in their order; the first that
//! accepts the credentials yields an [`ExternalProfile`], which the shared pipeline turns into an account.
//! A kind implements [`verify_password_source`] (one `match` arm).

use cove_store::auth_sources::{self as store, SourceRow};

use super::config::SourceConfig;
use super::identity::{self, ExternalProfile};
use super::{kind_of, ldap, load_config, smtp};
use crate::ctx::Ctx;
use crate::error::Error;
use crate::users::{self, Authenticated, Password};

/// Tries the enabled password sources with `login` and `password`. `Ok(None)`: no source knows the person
/// (or none is enabled); the caller then answers `Unauthenticated` like for a wrong local password.
///
/// Errors: `Forbidden` (the account is disabled), `Conflict` with the codes of
/// `identity::finish_sign_in` (registration not allowed, group required, ...).
pub async fn password_sign_in(
    ctx: &Ctx,
    login: &str,
    password: &Password,
) -> Result<Option<Authenticated>, Error> {
    let rows = store::list_enabled(ctx.store().reader(), None).await?;
    for row in rows {
        if !kind_of(&row)?.is_password_based() {
            continue;
        }
        let Some(profile) = verify_password_source(ctx, &row, login, password).await? else {
            continue;
        };
        let policy = identity::policy_of(ctx, &row).await?;
        let resolved = identity::finish_sign_in(ctx, &row, &policy, profile).await?;
        return users::authenticated_for(ctx, resolved.user).await.map(Some);
    }
    Ok(None)
}

/// Checks the credentials at one source. `Ok(None)`: the source does not accept them (wrong password,
/// unknown person, the source is unreachable: log the cause, never the password).
///
/// LDAP (E04.13) and SMTP (E04.16) have their arms here; `ExternalProfile::subject` is stable (LDAP: the
/// entry's unique id attribute, SMTP: the lowercase address).
async fn verify_password_source(
    ctx: &Ctx,
    row: &SourceRow,
    login: &str,
    password: &Password,
) -> Result<Option<ExternalProfile>, Error> {
    let found = match load_config(ctx, row).await? {
        SourceConfig::Ldap(config) => ldap::authenticate(ctx, row, &config, login, password.expose()).await,
        SourceConfig::Smtp(config) => smtp::authenticate(ctx, row, &config, login, password.expose()).await,
        SourceConfig::Oidc(_) => None,
    };
    Ok(found)
}
