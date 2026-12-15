//! "Test connection" per kind. A kind adds its arm to [`test_connection`]; the result is stored with the
//! source and shown by every interface.

use cove_store::auth_sources::SourceRow;
use serde::Serialize;

use super::config::SourceConfig;
use super::http::HttpRequest;
use super::load_config;
use super::oidc;
use crate::ctx::Ctx;
use crate::error::{Error, codes};

/// What a connection test found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct TestOutcome {
    /// Whether the source can be used as configured.
    pub ok: bool,
    /// A short English text for people; never contains a secret.
    pub message: String,
}

impl TestOutcome {
    fn ok(message: impl Into<String>) -> Self {
        Self {
            ok: true,
            message: message.into(),
        }
    }

    fn failed(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            message: message.into(),
        }
    }
}

/// Runs the test of the row's kind.
///
/// Errors: `Conflict` with [`codes::NO_HTTP_CLIENT`] (the instance cannot make requests at all); a source
/// that does not work is `Ok` with `ok: false`.
pub(super) async fn test_connection(ctx: &Ctx, row: &SourceRow) -> Result<TestOutcome, Error> {
    match load_config(ctx, row).await? {
        SourceConfig::Oidc(config) => {
            let Some(http) = ctx.external_http() else {
                return Err(Error::conflict(codes::NO_HTTP_CLIENT));
            };
            let endpoints = config.resolve();
            if endpoints.openid {
                // The discovery document, the issuer it names and a key set with a usable key.
                let discovery = match oidc::discover(ctx, row, &endpoints, true).await {
                    Ok(discovery) => discovery,
                    Err(Error::Conflict { code }) if code == codes::PROVIDER_UNAVAILABLE => {
                        return Ok(TestOutcome::failed(
                            "The discovery document could not be fetched, or it names another issuer than configured.",
                        ));
                    }
                    Err(error) => return Err(error),
                };
                return Ok(
                    match oidc::jwks(ctx, row, &discovery.jwks_uri, std::time::Duration::ZERO).await {
                        Ok(keys) if oidc::usable_keys(&keys) > 0 => TestOutcome::ok(format!(
                            "Discovery works for issuer {}; the key set has {} usable key(s).",
                            discovery.issuer,
                            oidc::usable_keys(&keys)
                        )),
                        Ok(_) => TestOutcome::failed("The key set has no RS256 or ES256 signing key."),
                        Err(_) => TestOutcome::failed("The key set could not be fetched."),
                    },
                );
            }
            // Plain OAuth2: the endpoints must answer (any HTTP answer below 500 counts as reachable).
            let mut seen = 0;
            for url in [
                &endpoints.authorization_endpoint,
                &endpoints.token_endpoint,
                &endpoints.userinfo_endpoint,
            ]
            .into_iter()
            .flatten()
            {
                match http.send(HttpRequest::get(url.clone())).await {
                    Ok(response) if response.status < 500 => seen += 1,
                    _ => return Ok(TestOutcome::failed("An endpoint of the provider did not answer.")),
                }
            }
            Ok(TestOutcome::ok(format!(
                "{seen} endpoint(s) of the provider answer."
            )))
        }
        // E04.13 and E04.16: connect, bind or log in with the configured test account, and say what failed.
        SourceConfig::Ldap(_) | SourceConfig::Smtp(_) => {
            Ok(TestOutcome::failed("This kind of source is not implemented yet."))
        }
    }
}
