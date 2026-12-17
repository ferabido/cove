//! First-run setup (E04.5): the one-time token and the setup service behind the web UI's setup page.
//!
//! A fresh instance has no administrator. At start the wiring makes a [`SetupToken`], prints it for the
//! person who installs the instance and keeps it in memory only (nothing is written to disk or to the
//! database). The setup page asks for the token; [`complete_setup`] checks it, creates the administrator
//! through [`users::bootstrap_admin`] and stores the instance name and
//! the base URL in the `meta` table. Once an administrator exists the token is useless: the setup is
//! refused with [`codes::ADMIN_EXISTS`].
//!
//! The base URL the setup stores applies to the running instance (clone URLs) at once; the cookie mode of
//! the web sessions is chosen at start, so a changed scheme or host is complete after the next restart. A
//! base URL fixed in the configuration always wins over the stored one.

use crate::security_log::{NewEntry, kinds};
use std::fmt;

use cove_store::meta;
use subtle::ConstantTimeEq;

use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::users::{self, CreateUser, CreatedAdmin};

/// The `meta` key of the instance name.
pub(crate) const NAME_KEY: &str = "instance.name";
/// The `meta` key of the base URL the setup stored.
pub(crate) const BASE_URL_KEY: &str = "instance.base_url";

/// The longest instance name, in characters.
pub const INSTANCE_NAME_MAX_LEN: usize = 60;
/// The longest base URL, in bytes.
pub const BASE_URL_MAX_LEN: usize = 200;

/// The one-time secret that opens the setup. Held in memory by the wiring, never stored; its `Debug`
/// output hides the value.
#[derive(Clone)]
pub struct SetupToken(String);

impl fmt::Debug for SetupToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SetupToken(..)")
    }
}

impl SetupToken {
    /// A new random token: 160 bits, base32 in groups of five (`ABCDE-FGHIJ-...`).
    ///
    /// Errors: `Internal` (no randomness).
    pub fn generate() -> Result<Self, Error> {
        const ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|error| {
            tracing::error!(%error, "no randomness for the setup token");
            Error::Internal
        })?;
        let mut text = String::with_capacity(38);
        for (i, byte) in bytes.iter().take(32).enumerate() {
            if i > 0 && i % 5 == 0 {
                text.push('-');
            }
            text.push(char::from(ALPHABET[usize::from(byte & 31)]));
        }
        Ok(Self(text))
    }

    /// The value, to print once at start.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Whether `presented` is this token, compared in constant time. Case, spaces and dashes are not
    /// significant, so a token typed from the banner is accepted.
    pub fn matches(&self, presented: &str) -> bool {
        fn normal(text: &str) -> Vec<u8> {
            text.bytes()
                .filter(|b| b.is_ascii_alphanumeric())
                .map(|b| b.to_ascii_uppercase())
                .collect()
        }
        let (a, b) = (normal(&self.0), normal(presented));
        a.len() == b.len() && bool::from(a.as_slice().ct_eq(b.as_slice()))
    }
}

/// Input of [`complete_setup`].
#[derive(Clone, Debug, Default)]
pub struct SetupInput {
    /// The token as the person typed it.
    pub token: String,
    /// The administrator (`is_admin` is ignored).
    pub admin: CreateUser,
    /// The instance name; empty or `None` keeps the default.
    pub instance_name: Option<String>,
    /// The public base URL (`http://` or `https://`, no query or fragment); empty or `None` keeps the one
    /// the instance runs with.
    pub base_url: Option<String>,
}

/// Whether the instance needs its setup: it has no active administrator.
///
/// Errors: `Internal`.
pub async fn setup_needed(ctx: &Ctx) -> Result<bool, Error> {
    Ok(!users::admin_exists(ctx, &Actor::System).await?)
}

/// Completes the first-run setup: creates the administrator and stores the instance name and the base URL.
/// Anyone with the right token may call it; the token is the credential.
///
/// The administrator gets the bootstrap access token too, which the web setup does not show.
///
/// Errors: `Invalid` on `token` (`incorrect`), `instance_name` (`too_long`, `invalid`), `base_url`
/// (`too_long`, `invalid`) and the fields of the administrator as [`users::create_user`]; `Conflict` with
/// [`codes::ADMIN_EXISTS`] (checked before the token, so the setup page can say it is over),
/// [`codes::NAME_TAKEN`] or [`codes::EMAIL_TAKEN`].
pub async fn complete_setup(
    ctx: &Ctx,
    expected: &SetupToken,
    input: SetupInput,
) -> Result<CreatedAdmin, Error> {
    if !setup_needed(ctx).await? {
        return Err(Error::conflict(codes::ADMIN_EXISTS));
    }
    let name = input
        .instance_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let base_url = input
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(|url| url.trim_end_matches('/'));
    let mut v = Validation::new();
    v.check(
        "token",
        if expected.matches(&input.token) {
            Ok(())
        } else {
            tracing::warn!("setup refused: wrong token");
            Err(codes::INCORRECT)
        },
    );
    v.check("instance_name", name.map_or(Ok(()), check_name));
    v.check("base_url", base_url.map_or(Ok(()), check_base_url));
    v.finish()?;

    let created = users::bootstrap_admin(ctx, &Actor::System, input.admin).await?;
    if name.is_some() || base_url.is_some() {
        let mut uow = ctx.write(&Actor::System).await?;
        let now = uow.now();
        if let Some(name) = name {
            meta::set(uow.tx(), NAME_KEY, name, now).await?;
        }
        if let Some(url) = base_url {
            meta::set(uow.tx(), BASE_URL_KEY, url, now).await?;
        }
        uow.audit(NewEntry::new(kinds::SETUP_COMPLETED));
        uow.commit().await?;
        ctx.set_identity(name, base_url);
        ctx.announce(crate::invalidation::IDENTITY).await;
    }
    tracing::info!(user = %created.user.id, "setup completed");
    Ok(created)
}

fn check_name(name: &str) -> Result<(), &'static str> {
    if name.chars().count() > INSTANCE_NAME_MAX_LEN {
        return Err(codes::TOO_LONG);
    }
    if name.chars().any(char::is_control) {
        return Err(codes::INVALID);
    }
    Ok(())
}

fn check_base_url(url: &str) -> Result<(), &'static str> {
    if url.len() > BASE_URL_MAX_LEN {
        return Err(codes::TOO_LONG);
    }
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .ok_or(codes::INVALID)?;
    let host = rest.split('/').next().unwrap_or_default();
    if host.is_empty()
        || host.starts_with(':')
        || url.contains(['?', '#', '@', '\\'])
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(codes::INVALID);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_match_in_their_normal_form_only() {
        let token = SetupToken::generate().unwrap();
        assert_eq!(token.expose().len(), 38);
        assert!(token.matches(token.expose()));
        assert!(token.matches(&token.expose().to_lowercase().replace('-', " ")));
        assert!(!token.matches(""));
        assert!(!token.matches("AAAAA-AAAAA"));
        assert_ne!(token.expose(), SetupToken::generate().unwrap().expose());
        assert!(!format!("{token:?}").contains(token.expose()));
    }

    #[test]
    fn base_urls() {
        for ok in [
            "http://localhost:3000",
            "https://git.example.org",
            "https://git.example.org/forge",
        ] {
            assert_eq!(check_base_url(ok), Ok(()), "{ok}");
        }
        for bad in [
            "git.example.org",
            "ftp://x",
            "https://",
            "https://a b",
            "https://a/?q=1",
            "https://u@h",
        ] {
            assert_eq!(check_base_url(bad), Err(codes::INVALID), "{bad}");
        }
    }
}
