//! Sign-in by authenticating against an SMTP server (E04.16): the login is an e-mail address in one of the
//! allowed domains and the password is the one of the mailbox, checked by `AUTH` at the server. No message
//! is sent. The behaviour follows Gitea's SMTP source (MIT).
//!
//! - The address is checked against the allowed domains *before* anything leaves the instance, so the
//!   server never learns passwords of other domains.
//! - A working mailbox counts as a verified address: the account gets the address verified.
//! - The subject of the identity is the lowercase address; the user name of a new account is the part before
//!   the `@`, with `-2` ... `-9` appended when taken (so `ann@a.example` and `ann@b.example` become `ann` and
//!   `ann-2`). An existing account with the same address is never linked automatically (`email_taken`).

use std::time::Duration;

use cove_store::auth_sources::SourceRow;

use super::config::{SmtpConfig, SmtpSecurity};
use super::directory::{SmtpAnswer, SmtpLogin};
use super::identity::ExternalProfile;
use super::test::TestOutcome;
use crate::ctx::Ctx;
use crate::error::{Error, codes};

const LOGIN_MAX_LEN: usize = 320;
const TIMEOUT: Duration = Duration::from_secs(15);

fn login_for(config: &SmtpConfig, user: String, password: Option<String>) -> SmtpLogin {
    SmtpLogin {
        host: config.host.trim().to_owned(),
        port: if config.port == 0 {
            match config.security {
                SmtpSecurity::StartTls => 587,
                SmtpSecurity::Tls => 465,
                SmtpSecurity::None => 25,
            }
        } else {
            config.port
        },
        security: config.security,
        skip_verify: config.skip_verify,
        user,
        password,
        timeout: TIMEOUT,
    }
}

/// The sign-in of the password form against one SMTP source.
pub(crate) async fn authenticate(
    ctx: &Ctx,
    row: &SourceRow,
    config: &SmtpConfig,
    login: &str,
    password: &str,
) -> Option<ExternalProfile> {
    if login.len() > LOGIN_MAX_LEN || password.is_empty() {
        return None;
    }
    let address = config.allowed_address(login)?;
    let Some(auth) = ctx.smtp_auth() else {
        tracing::warn!(
            source = row.id,
            "the instance has no SMTP client for authentication sources"
        );
        return None;
    };
    let request = login_for(config, address.clone(), Some(password.to_owned()));
    let answer = tokio::time::timeout(TIMEOUT * 3, auth.check(&request)).await;
    match answer {
        Ok(Ok(SmtpAnswer::Accepted)) => {
            let local = address
                .rsplit_once('@')
                .map_or(address.as_str(), |(local, _)| local);
            Some(ExternalProfile {
                subject: address.clone(),
                username: Some(local.to_owned()),
                email: Some(address),
                email_verified: Some(true),
                ..Default::default()
            })
        }
        Ok(Ok(SmtpAnswer::Refused)) => None,
        Ok(Err(error)) => {
            tracing::warn!(source = row.id, %error, "the SMTP source could not check a sign-in");
            None
        }
        Err(_) => {
            tracing::warn!(source = row.id, "the SMTP source took too long for a sign-in");
            None
        }
    }
}

/// The connection test of an SMTP source: connect, secure the connection, `EHLO`. No login is tried.
pub(crate) async fn test(ctx: &Ctx, config: &SmtpConfig) -> Result<TestOutcome, Error> {
    let Some(auth) = ctx.smtp_auth() else {
        return Err(Error::conflict(codes::NO_DIRECTORY_CLIENT));
    };
    let secured = match config.security {
        SmtpSecurity::StartTls => "with STARTTLS",
        SmtpSecurity::Tls => "with TLS",
        SmtpSecurity::None => "without encryption",
    };
    let request = login_for(config, String::new(), None);
    Ok(
        match tokio::time::timeout(TIMEOUT * 3, auth.check(&request)).await {
            Ok(Ok(_)) => TestOutcome {
                ok: true,
                message: format!(
                    "Connected {secured}. Sign-in tries the logins of {} allowed domain(s).",
                    config.allowed_domains.len()
                ),
            },
            Ok(Err(error)) => TestOutcome {
                ok: false,
                message: format!("The SMTP server does not work: {error}."),
            },
            Err(_) => TestOutcome {
                ok: false,
                message: "The SMTP server took too long to answer.".into(),
            },
        },
    )
}
