//! The signing settings of the administration (E20.5, E20.6): the trust model, the rule for the commits the
//! instance signs, and the instance's public key (with the line for git's allowed-signers file).
//!
//! | Path | What |
//! |---|---|
//! | `GET\|POST /-/admin/signing` | the settings (editable) and the published key |

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use cove_auth_web::SignedInUser;
use cove_core::signing::{self, InstanceRule, TrustModel, UpdateSigningSettings};
use cove_core::{Ctx, Error};
use serde::Deserialize;

use super::admin::failure;
use super::shell::Shell;
use crate::render;

const MAX_BODY_BYTES: usize = 4 * 1024;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new().route("/-/admin/signing", get(page).post(save))
}

#[derive(Template)]
#[template(path = "pages/admin/signing.html")]
struct SigningPage {
    shell: Shell,
    nav: &'static str,
    saved: bool,
    trust_model: &'static str,
    instance_rule: &'static str,
    public_key: String,
    fingerprint: String,
    allowed_signers: String,
}

#[derive(Default, Deserialize)]
struct Notice {
    #[serde(default)]
    saved: Option<String>,
}

async fn page(State(ctx): State<Ctx>, user: SignedInUser, Query(notice): Query<Notice>) -> Response {
    let settings = match signing::get_signing_settings(&ctx, user.actor()).await {
        Ok(settings) => settings,
        Err(error) => return failure(&error),
    };
    let key = match signing::instance_signing_key(&ctx).await {
        Ok(key) => key,
        Err(error) => return failure(&error),
    };
    render(&SigningPage {
        shell: Shell::new(&ctx, user.viewer(), "/-/admin/signing", "admin").await,
        nav: "signing",
        saved: notice.saved.is_some(),
        trust_model: settings.trust_model.as_str(),
        instance_rule: settings.instance_rule.as_str(),
        public_key: key.public_key,
        fingerprint: key.fingerprint,
        allowed_signers: key.allowed_signers,
    })
}

#[derive(Deserialize)]
struct Form {
    trust_model: String,
    instance_rule: String,
}

async fn save(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(form) = serde_urlencoded::from_bytes::<Form>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let trust_model = match form.trust_model.as_str() {
        "collaborator" => TrustModel::Collaborator,
        "committer" => TrustModel::Committer,
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    let instance_rule = match form.instance_rule.as_str() {
        "never" => InstanceRule::Never,
        "always" => InstanceRule::Always,
        "verified_users" => InstanceRule::VerifiedUsers,
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    let input = UpdateSigningSettings {
        trust_model: Some(trust_model),
        instance_rule: Some(instance_rule),
    };
    match signing::update_signing_settings(&ctx, user.actor(), input).await {
        Ok(_) => Redirect::to("/-/admin/signing?saved=1").into_response(),
        Err(Error::NotFound | Error::Forbidden) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => failure(&error),
    }
}
