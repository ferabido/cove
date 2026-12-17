//! User settings `/user/settings` (E04.7), one page per section, all on the services:
//!
//! | Path | Section |
//! |---|---|
//! | `/user/settings` | profile: display name, biography, website, avatar |
//! | `/user/settings/account` | password, data export and account deletion (`account_data.rs`) |
//! | `/user/settings/sessions` | signed-in devices and connected applications, revoke (`sessions.rs`) |
//! | `/user/settings/appearance` | language and theme |
//! | `/user/settings/keys` | SSH keys: list, add, delete |
//! | `/user/settings/applications` | access tokens, connected applications (OAuth grants) with revoke, the user's own OAuth applications |
//! | `/user/settings/applications/oauth/{id}` | edit, rotate the secret of and delete an OAuth application |
//!
//! A saved form redirects to its page with `?saved=1`; a refused one shows the field errors (status 422).
//! The avatar form is `multipart/form-data`, so its CSRF token travels in the query string of its action.

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Multipart, Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::{SessionCookieUpdate, SignedInUser};
use cove_core::oauth::{
    self, ApplicationInfo, ApplicationQuery, CreateApplication, GrantInfo, GrantQuery, UpdateApplication,
};
use cove_core::signing::{self, AddSigningKey};
use cove_core::ssh_keys::{self, AddSshKey, SshKeyQuery};
use cove_core::tokens::{self, CreateToken, TokenQuery};
use cove_core::users::{
    self, AVATAR_MAX_UPLOAD_BYTES, Password, SetPassword, Theme, UpdatePreferences, UpdateProfile,
    UpdateUser, UserRef,
};
use cove_core::{
    Access, ApplicationId, Ctx, Error, GrantId, PageRequest, Scope, ScopeCategory, Scopes, SshKeyId,
    Timestamp, TokenId, codes,
};
use serde::Deserialize;

use super::avatar;
use super::shell::Shell;
use crate::i18n::{self, LANG_COOKIE, Locale};
use crate::render;

const MAX_BODY_BYTES: usize = 32 * 1024;
/// The most tokens the list shows.
const MAX_TOKENS: u32 = 100;
/// The most SSH keys the list shows (a user may have this many).
const MAX_KEYS: u32 = 100;
/// Expiry choices of a new token, in days (0: never).
const EXPIRY_DAYS: [i64; 5] = [0, 7, 30, 90, 365];

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/user/settings", get(profile_page).post(profile_save))
        .route("/user/settings/avatar", post(avatar_upload))
        .route("/user/settings/avatar/delete", post(avatar_delete))
        .route("/user/settings/account", get(account_page).post(password_save))
        .route(
            "/user/settings/appearance",
            get(appearance_page).post(appearance_save),
        )
        .route("/user/settings/keys", get(keys_page).post(key_add))
        .route("/user/settings/keys/{id}/delete", post(key_delete))
        .route("/user/settings/signing-keys", post(signing_key_add))
        .route(
            "/user/settings/signing-keys/{id}/delete",
            post(signing_key_delete),
        )
        .route(
            "/user/settings/applications",
            get(applications_page).post(token_create),
        )
        .route("/user/settings/applications/{id}/revoke", post(token_revoke))
        .route(
            "/user/settings/applications/grants/{id}/revoke",
            post(grant_revoke),
        )
        .route("/user/settings/applications/oauth", post(oauth_create))
        .route(
            "/user/settings/applications/oauth/{id}",
            get(oauth_edit_page).post(oauth_update),
        )
        .route(
            "/user/settings/applications/oauth/{id}/secret",
            post(oauth_rotate),
        )
        .route(
            "/user/settings/applications/oauth/{id}/delete",
            post(oauth_delete),
        )
}

#[derive(Default, Deserialize)]
pub(super) struct SavedQuery {
    #[serde(default)]
    pub(super) saved: Option<String>,
    /// Why the account deletion form was refused: `confirm`, `password`, `blocked`, `last_admin`.
    #[serde(default)]
    delete_error: Option<String>,
}

fn unprocessable(mut response: Response) -> Response {
    *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    response
}

fn text_for(code: &'static str) -> Option<String> {
    Some(i18n::error_text(i18n::current(), code))
}

// ---------------------------------------------------------------------------------------------------
// Profile

#[derive(Default)]
struct ProfileErrors {
    display_name: Option<String>,
    biography: Option<String>,
    website: Option<String>,
    avatar: Option<String>,
}

#[derive(Template)]
#[template(path = "pages/settings/profile.html")]
struct ProfilePage {
    shell: Shell,
    saved: bool,
    general_error: Option<String>,
    section: &'static str,
    name: String,
    display_name: String,
    biography: String,
    website: String,
    avatar_url: String,
    has_avatar: bool,
    max_upload_kib: String,
    errors: ProfileErrors,
}

#[derive(Default, Deserialize)]
struct ProfileForm {
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    biography: String,
    #[serde(default)]
    website: String,
}

async fn profile_view(
    ctx: &Ctx,
    user: &SignedInUser,
    saved: bool,
    errors: ProfileErrors,
    form: Option<ProfileForm>,
) -> Response {
    let account = users::get_user(ctx, user.actor(), UserRef::Id(user.id())).await;
    let profile = users::get_profile(ctx, user.actor(), UserRef::Id(user.id())).await;
    let (Ok(account), Ok(profile)) = (account, profile) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let form = form.unwrap_or(ProfileForm {
        display_name: account.display_name.clone(),
        biography: profile.biography.clone(),
        website: profile.website.clone(),
    });
    let failed = errors.display_name.is_some()
        || errors.biography.is_some()
        || errors.website.is_some()
        || errors.avatar.is_some();
    let response = render(&ProfilePage {
        shell: Shell::new(ctx, user.viewer(), "/user/settings", "settings").await,
        saved,
        general_error: None,
        section: "profile",
        avatar_url: avatar::url(&account.name, profile.avatar_version.map(|v| v.as_unix_millis())),
        has_avatar: profile.avatar_version.is_some(),
        name: account.name,
        display_name: form.display_name,
        biography: form.biography,
        website: form.website,
        max_upload_kib: (AVATAR_MAX_UPLOAD_BYTES / 1024).to_string(),
        errors,
    });
    if failed { unprocessable(response) } else { response }
}

async fn profile_page(State(ctx): State<Ctx>, user: SignedInUser, Query(q): Query<SavedQuery>) -> Response {
    profile_view(&ctx, &user, q.saved.is_some(), ProfileErrors::default(), None).await
}

async fn profile_save(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(form) = serde_urlencoded::from_bytes::<ProfileForm>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let mut errors = ProfileErrors::default();
    let mut change = UpdateUser::of(UserRef::Id(user.id()));
    change.display_name = Some(form.display_name.clone());
    let named = users::update_user(&ctx, user.actor(), change).await;
    let profiled = users::update_profile(
        &ctx,
        user.actor(),
        UpdateProfile {
            user: UserRef::Id(user.id()),
            biography: Some(form.biography.clone()),
            website: Some(form.website.clone()),
        },
    )
    .await;
    for result in [named.map(|_| ()), profiled.map(|_| ())] {
        match result {
            Ok(()) => {}
            Err(Error::Invalid { fields }) => {
                for field in fields {
                    let text = text_for(field.code);
                    match field.field.as_ref() {
                        "display_name" => errors.display_name = text,
                        "biography" => errors.biography = text,
                        "website" => errors.website = text,
                        _ => {}
                    }
                }
            }
            Err(other) => {
                tracing::warn!(error = %other, "the profile could not be saved");
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
        }
    }
    if errors.display_name.is_some() || errors.biography.is_some() || errors.website.is_some() {
        return profile_view(&ctx, &user, false, errors, Some(form)).await;
    }
    Redirect::to("/user/settings?saved=1").into_response()
}

async fn avatar_upload(State(ctx): State<Ctx>, user: SignedInUser, mut multipart: Multipart) -> Response {
    let mut upload = None;
    let mut errors = ProfileErrors::default();
    loop {
        match multipart.next_field().await {
            Ok(Some(field)) if field.name() == Some("avatar") => match field.bytes().await {
                Ok(bytes) => upload = Some(bytes.to_vec()),
                Err(_) => errors.avatar = text_for(codes::TOO_LONG),
            },
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(_) => {
                errors.avatar = text_for(codes::TOO_LONG);
                break;
            }
        }
    }
    if errors.avatar.is_none() {
        match users::set_avatar(
            &ctx,
            user.actor(),
            UserRef::Id(user.id()),
            upload.unwrap_or_default(),
        )
        .await
        {
            Ok(_) => return Redirect::to("/user/settings?saved=1").into_response(),
            Err(Error::Invalid { fields }) => {
                errors.avatar = fields.first().and_then(|f| text_for(f.code));
            }
            Err(other) => {
                tracing::warn!(error = %other, "the avatar could not be saved");
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
        }
    }
    profile_view(&ctx, &user, false, errors, None).await
}

async fn avatar_delete(State(ctx): State<Ctx>, user: SignedInUser) -> Response {
    match users::remove_avatar(&ctx, user.actor(), UserRef::Id(user.id())).await {
        Ok(()) => Redirect::to("/user/settings?saved=1").into_response(),
        Err(error) => {
            tracing::warn!(%error, "the avatar could not be removed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// Password

#[derive(Default)]
struct PasswordErrors {
    current: Option<String>,
    new: Option<String>,
    confirm: Option<String>,
}

#[derive(Template)]
#[template(path = "pages/settings/account.html")]
struct AccountPage {
    shell: Shell,
    saved: bool,
    general_error: Option<String>,
    section: &'static str,
    email: String,
    errors: PasswordErrors,
    danger: DangerZone,
}

/// The state of the "delete account" section (E04.11).
#[derive(Default)]
struct DangerZone {
    /// The explanation, with the grace period.
    text: String,
    /// Repositories that block the deletion.
    repositories: Vec<String>,
    /// Organizations the user alone owns.
    organizations: Vec<String>,
    /// The error of the last attempt.
    error: Option<String>,
    /// The name to type.
    name: String,
}

#[derive(Default, Deserialize)]
struct PasswordForm {
    #[serde(default)]
    current_password: String,
    #[serde(default)]
    new_password: String,
    #[serde(default)]
    password_confirm: String,
}

async fn danger_zone(ctx: &Ctx, user: &SignedInUser, error: Option<&str>) -> DangerZone {
    let days = users::account_deletion_grace_days(ctx)
        .await
        .unwrap_or(users::DEFAULT_GRACE_DAYS);
    let blockers = users::account_deletion_blockers(ctx, user.actor(), UserRef::Id(user.id()))
        .await
        .unwrap_or_default();
    let name = users::get_user(ctx, user.actor(), UserRef::Id(user.id()))
        .await
        .map(|u| u.name)
        .unwrap_or_default();
    let error = error.and_then(|code| match code {
        "confirm" => Some(i18n::t("settings.delete_error_confirm").into_owned()),
        "password" => Some(i18n::t("settings.delete_error_password").into_owned()),
        "blocked" => Some(i18n::t("settings.delete_error_blocked").into_owned()),
        "last_admin" => Some(i18n::t("settings.delete_error_last_admin").into_owned()),
        _ => None,
    });
    DangerZone {
        text: i18n::tn("settings.delete_text", i64::from(days)),
        repositories: blockers.repositories.into_iter().map(|r| r.name).collect(),
        organizations: blockers.organizations.into_iter().map(|o| o.name).collect(),
        error,
        name,
    }
}

async fn account_view(ctx: &Ctx, user: &SignedInUser, saved: bool, errors: PasswordErrors) -> Response {
    account_view_with(ctx, user, saved, errors, None).await
}

async fn account_view_with(
    ctx: &Ctx,
    user: &SignedInUser,
    saved: bool,
    errors: PasswordErrors,
    delete_error: Option<&str>,
) -> Response {
    let email = users::get_user(ctx, user.actor(), UserRef::Id(user.id()))
        .await
        .ok()
        .and_then(|u| u.private.map(|p| p.email))
        .unwrap_or_default();
    let failed = errors.current.is_some() || errors.new.is_some() || errors.confirm.is_some();
    let response = render(&AccountPage {
        shell: Shell::new(ctx, user.viewer(), "/user/settings/account", "settings").await,
        saved,
        general_error: None,
        section: "account",
        email,
        errors,
        danger: danger_zone(ctx, user, delete_error).await,
    });
    if failed { unprocessable(response) } else { response }
}

async fn account_page(State(ctx): State<Ctx>, user: SignedInUser, Query(q): Query<SavedQuery>) -> Response {
    account_view_with(
        &ctx,
        &user,
        q.saved.is_some(),
        PasswordErrors::default(),
        q.delete_error.as_deref(),
    )
    .await
}

async fn password_save(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(form) = serde_urlencoded::from_bytes::<PasswordForm>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let mut errors = PasswordErrors::default();
    if form.new_password != form.password_confirm {
        errors.confirm = Some(i18n::current().t("setup.password_mismatch").into_owned());
        return account_view(&ctx, &user, false, errors).await;
    }
    let input = SetPassword {
        user: UserRef::Id(user.id()),
        current: Some(Password::new(form.current_password)),
        new: Password::new(form.new_password),
    };
    // The other sessions end and this one gets a new value (E04.10).
    match users::set_password_keeping(&ctx, user.actor(), input, user.session().id).await {
        Ok(rotated) => {
            let mut response = Redirect::to("/user/settings/account?saved=1").into_response();
            if let Some(secret) = rotated.secret {
                response
                    .extensions_mut()
                    .insert(SessionCookieUpdate::NewValue(secret));
            }
            return response;
        }
        Err(Error::Invalid { fields }) => {
            for field in fields {
                let text = text_for(field.code);
                match field.field.as_ref() {
                    "current" => errors.current = text,
                    "new" => errors.new = text,
                    _ => {}
                }
            }
        }
        Err(other) => {
            tracing::warn!(error = %other, "the password could not be changed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    }
    account_view(&ctx, &user, false, errors).await
}

// ---------------------------------------------------------------------------------------------------
// Appearance

#[derive(Template)]
#[template(path = "pages/settings/appearance.html")]
struct AppearancePage {
    shell: Shell,
    saved: bool,
    general_error: Option<String>,
    section: &'static str,
    /// `""` (follow the browser), `en` or `de`.
    language: String,
    theme: &'static str,
    languages: Vec<(&'static str, &'static str)>,
    /// `""` (the instance's default) or a form of German (E08.11).
    address: String,
    /// The forms of German: the value and the label.
    address_forms: Vec<(&'static str, String)>,
    /// The label of the instance's default form.
    address_default: String,
}

#[derive(Default, Deserialize)]
struct AppearanceForm {
    #[serde(default)]
    language: String,
    #[serde(default)]
    theme: String,
    #[serde(default)]
    address: String,
}

async fn appearance_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Query(q): Query<SavedQuery>,
) -> Response {
    let Ok(preferences) = users::get_preferences(&ctx, user.actor(), UserRef::Id(user.id())).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    render(&AppearancePage {
        shell: Shell::new(&ctx, user.viewer(), "/user/settings/appearance", "settings").await,
        saved: q.saved.is_some(),
        general_error: None,
        section: "appearance",
        language: preferences.language.unwrap_or_default(),
        theme: preferences.theme.as_str(),
        languages: Locale::all().map(|l| (l.code(), l.name())).collect(),
        address: preferences.german_address.unwrap_or_default(),
        address_forms: Locale::DE
            .forms()
            .into_iter()
            .map(|form| (form, form_label(form)))
            .collect(),
        address_default: form_label(
            Locale::DE
                .with_form(None, ctx.ui_policy().german_address.as_deref())
                .form()
                .unwrap_or_default(),
        ),
    })
}

/// The label of a form of German in the language of the page.
fn form_label(form: &str) -> String {
    let key = format!("form.de.{form}");
    if crate::i18n::has(&key) {
        crate::i18n::t(&key).into_owned()
    } else {
        form.to_owned()
    }
}

async fn appearance_save(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(form) = serde_urlencoded::from_bytes::<AppearanceForm>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    // Only the languages the UI has, and the known themes; anything else is a forged form.
    let language = Locale::from_tag(&form.language).filter(|_| !form.language.is_empty());
    let (Some(theme), true) = (
        Theme::parse(&form.theme),
        form.language.is_empty() || language.is_some(),
    ) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    // The form of German: one the catalogues have, or empty for the instance's default.
    if !form.address.is_empty() && !Locale::DE.forms().contains(&form.address.as_str()) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let input = UpdatePreferences {
        user: UserRef::Id(user.id()),
        language: Some(language.map(|l| l.code().to_owned()).unwrap_or_default()),
        theme: Some(theme),
        german_address: Some(form.address.clone()),
    };
    if let Err(error) = users::update_preferences(&ctx, user.actor(), input).await {
        tracing::warn!(%error, "the preferences could not be saved");
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let mut response = Redirect::to("/user/settings/appearance?saved=1").into_response();
    // The language also goes into the cookie, for the pages outside the session (sign-in, errors).
    // HttpOnly (no script reads it) and, where the session cookie is `Secure`, Secure too (E20.3).
    let flags = if cove_auth_web::CookieMode::for_base_url(&ctx.base_url()) == cove_auth_web::CookieMode::Host
    {
        "; HttpOnly; Secure"
    } else {
        "; HttpOnly"
    };
    let cookie = match language {
        Some(locale) => format!(
            "{LANG_COOKIE}={}; Path=/; Max-Age=31536000; SameSite=Lax{flags}",
            locale.code()
        ),
        None => format!("{LANG_COOKIE}=; Path=/; Max-Age=0; SameSite=Lax{flags}"),
    };
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

// ---------------------------------------------------------------------------------------------------
// SSH keys

struct KeyRow {
    id: i64,
    title: String,
    key_type: String,
    bits: u32,
    fingerprint: String,
    created: i64,
    last_used: Option<i64>,
    /// Already marked for signing.
    signing: bool,
}

struct SigningRow {
    id: i64,
    title: String,
    kind: String,
    key_type: String,
    bits: u32,
    fingerprint: String,
    created: i64,
    addresses: Vec<(String, bool)>,
}

#[derive(Default)]
struct KeyErrors {
    key: Option<String>,
    title: Option<String>,
}

#[derive(Template)]
#[template(path = "pages/settings/keys.html")]
struct KeysPage {
    shell: Shell,
    saved: bool,
    general_error: Option<String>,
    section: &'static str,
    keys: Vec<KeyRow>,
    signing_keys: Vec<SigningRow>,
    signing_error: Option<String>,
    key_text: String,
    title: String,
    errors: KeyErrors,
}

async fn keys_view(
    ctx: &Ctx,
    user: &SignedInUser,
    saved: bool,
    errors: KeyErrors,
    form: &KeyForm,
) -> Response {
    keys_view_with(ctx, user, saved, errors, form, None).await
}

async fn keys_view_with(
    ctx: &Ctx,
    user: &SignedInUser,
    saved: bool,
    errors: KeyErrors,
    form: &KeyForm,
    signing_error: Option<String>,
) -> Response {
    let listed = ssh_keys::list_keys(
        ctx,
        user.actor(),
        SshKeyQuery::default(),
        PageRequest::first().with_limit(MAX_KEYS),
    )
    .await;
    let Ok(listed) = listed else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let Ok(signing_listed) =
        signing::list_signing_keys(ctx, user.actor(), None, PageRequest::first().with_limit(MAX_KEYS)).await
    else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let marked: std::collections::HashSet<i64> = signing_listed
        .items
        .iter()
        .filter_map(|k| k.ssh_key.map(|s| s.get()))
        .collect();
    let failed = errors.key.is_some() || errors.title.is_some() || signing_error.is_some();
    let response = render(&KeysPage {
        shell: Shell::new(ctx, user.viewer(), "/user/settings/keys", "settings").await,
        saved,
        general_error: None,
        section: "keys",
        keys: listed
            .items
            .into_iter()
            .map(|key| KeyRow {
                id: key.id.get(),
                title: key.title,
                key_type: key.key_type,
                bits: key.bits,
                fingerprint: key.fingerprint,
                created: key.created_at.as_unix_millis() / 1000,
                last_used: key.last_used_at.map(|at| at.as_unix_millis() / 1000),
                signing: marked.contains(&key.id.get()),
            })
            .collect(),
        signing_keys: signing_listed
            .items
            .into_iter()
            .map(|key| SigningRow {
                id: key.id,
                title: key.title,
                kind: key.kind,
                key_type: key.key_type,
                bits: key.bits,
                fingerprint: key.fingerprint,
                created: key.created_at.as_unix_millis() / 1000,
                addresses: key.addresses.into_iter().map(|a| (a.email, a.verified)).collect(),
            })
            .collect(),
        signing_error,
        key_text: form.key.clone(),
        title: form.title.clone(),
        errors,
    });
    if failed { unprocessable(response) } else { response }
}

#[derive(Default, Deserialize)]
struct KeyForm {
    #[serde(default)]
    key: String,
    #[serde(default)]
    title: String,
}

async fn keys_page(State(ctx): State<Ctx>, user: SignedInUser, Query(q): Query<SavedQuery>) -> Response {
    keys_view(
        &ctx,
        &user,
        q.saved.is_some(),
        KeyErrors::default(),
        &KeyForm::default(),
    )
    .await
}

async fn key_add(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(form) = serde_urlencoded::from_bytes::<KeyForm>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let input = AddSshKey {
        title: Some(form.title.clone()),
        key: form.key.clone(),
        ..Default::default()
    };
    let mut errors = KeyErrors::default();
    match ssh_keys::add_key(&ctx, user.actor(), input).await {
        Ok(_) => return Redirect::to("/user/settings/keys?saved=1").into_response(),
        Err(Error::Conflict { code }) => errors.key = text_for(code),
        Err(Error::Invalid { fields }) => {
            for field in fields {
                let text = text_for(field.code);
                match field.field.as_ref() {
                    "key" => errors.key = text,
                    "title" => errors.title = text,
                    _ => {}
                }
            }
        }
        Err(other) => {
            tracing::warn!(error = %other, "the SSH key could not be added");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    }
    keys_view(&ctx, &user, false, errors, &form).await
}

#[derive(Default, Deserialize)]
struct SigningForm {
    #[serde(default)]
    key: String,
    #[serde(default)]
    ssh_key: String,
}

async fn signing_key_add(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(form) = serde_urlencoded::from_bytes::<SigningForm>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let ssh_key = form.ssh_key.trim().parse::<i64>().ok();
    let input = AddSigningKey {
        key: Some(form.key.clone()).filter(|k| ssh_key.is_none() && !k.trim().is_empty()),
        ssh_key,
        ..Default::default()
    };
    let message = match signing::add_signing_key(&ctx, user.actor(), input).await {
        Ok(_) => return Redirect::to("/user/settings/keys?saved=1").into_response(),
        Err(Error::Conflict { code }) => text_for(code),
        Err(Error::Invalid { fields }) => fields.into_iter().next().and_then(|f| text_for(f.code)),
        Err(other) => {
            tracing::warn!(error = %other, "the signing key could not be added");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let shown = KeyForm {
        key: String::new(),
        title: String::new(),
    };
    keys_view_with(&ctx, &user, false, KeyErrors::default(), &shown, message).await
}

async fn signing_key_delete(State(ctx): State<Ctx>, user: SignedInUser, Path(id): Path<i64>) -> Response {
    match signing::delete_signing_key(&ctx, user.actor(), id).await {
        Ok(()) | Err(Error::NotFound) => Redirect::to("/user/settings/keys?saved=1").into_response(),
        Err(error) => {
            tracing::warn!(%error, "the signing key could not be deleted");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

async fn key_delete(State(ctx): State<Ctx>, user: SignedInUser, Path(id): Path<i64>) -> Response {
    match ssh_keys::delete_key(&ctx, user.actor(), SshKeyId::new(id)).await {
        Ok(()) | Err(Error::NotFound) => Redirect::to("/user/settings/keys?saved=1").into_response(),
        Err(error) => {
            tracing::warn!(%error, "the SSH key could not be deleted");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// Access tokens

struct TokenRow {
    id: i64,
    name: String,
    prefix: String,
    scopes: String,
    read_only: bool,
    expires: Option<i64>,
    last_used: Option<i64>,
}

/// One row of the scope table of the creation form.
struct ScopeChoice {
    category: &'static str,
    selected: &'static str,
}

#[derive(Default)]
struct TokenErrors {
    name: Option<String>,
    scopes: Option<String>,
    expires: Option<String>,
}

#[derive(Template)]
#[template(path = "pages/settings/applications.html")]
struct ApplicationsPage {
    shell: Shell,
    saved: bool,
    general_error: Option<String>,
    section: &'static str,
    tokens: Vec<TokenRow>,
    /// The value of a token created just now: shown this once.
    new_token: Option<String>,
    /// The connected applications (OAuth grants) of the user.
    grants: Vec<GrantRow>,
    /// The user's own OAuth applications.
    apps: Vec<AppRow>,
    /// The client secret shown once after creating an application.
    new_secret: Option<NewSecret>,
    app_form: AppForm,
    app_errors: AppErrors,
    name: String,
    choices: Vec<ScopeChoice>,
    read_only: bool,
    expiry_days: i64,
    expiry_options: [i64; 5],
    errors: TokenErrors,
}

/// The OAuth parts of the page that differ from request to request.
#[derive(Default)]
struct OauthState {
    new_secret: Option<NewSecret>,
    form: AppForm,
    errors: AppErrors,
}

async fn applications_view(
    ctx: &Ctx,
    user: &SignedInUser,
    saved: bool,
    new_token: Option<String>,
    errors: TokenErrors,
    form: &TokenForm,
    oauth_state: OauthState,
) -> Response {
    let listed = tokens::list_tokens(
        ctx,
        user.actor(),
        TokenQuery::default(),
        PageRequest::first().with_limit(MAX_TOKENS),
    )
    .await;
    let Ok(listed) = listed else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let grants = oauth::list_grants(
        ctx,
        user.actor(),
        GrantQuery::default(),
        PageRequest::first().with_limit(MAX_TOKENS),
    )
    .await;
    let apps = oauth::list_applications(
        ctx,
        user.actor(),
        ApplicationQuery::default(),
        PageRequest::first().with_limit(MAX_TOKENS),
    )
    .await;
    let (Ok(grants), Ok(apps)) = (grants, apps) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let is_admin = users::get_user(ctx, user.actor(), UserRef::Id(user.id()))
        .await
        .ok()
        .and_then(|u| u.private.map(|p| p.is_admin))
        .unwrap_or(false);
    let choices = ScopeCategory::ALL
        .into_iter()
        .filter(|c| is_admin || *c != ScopeCategory::Admin)
        .map(|category| ScopeChoice {
            category: category.as_str(),
            selected: match form.level(category.as_str()) {
                "write" => "write",
                "read" => "read",
                _ => "none",
            },
        })
        .collect();
    let failed = errors.name.is_some()
        || errors.scopes.is_some()
        || errors.expires.is_some()
        || oauth_state.errors.any();
    let secret = new_token.is_some() || oauth_state.new_secret.is_some();
    let mut response = render(&ApplicationsPage {
        shell: Shell::new(ctx, user.viewer(), "/user/settings/applications", "settings").await,
        saved,
        general_error: None,
        section: "applications",
        tokens: listed
            .items
            .into_iter()
            .map(|t| TokenRow {
                id: t.id.get(),
                name: t.name,
                prefix: t.prefix,
                scopes: t.scopes.to_string(),
                read_only: t.read_only,
                expires: t.expires_at.map(|e| e.as_unix_millis() / 1000),
                last_used: t.last_used_at.map(|e| e.as_unix_millis() / 1000),
            })
            .collect(),
        new_token,
        grants: grants.items.into_iter().map(GrantRow::from).collect(),
        apps: apps.items.into_iter().map(AppRow::from).collect(),
        new_secret: oauth_state.new_secret,
        app_form: oauth_state.form,
        app_errors: oauth_state.errors,
        name: form.name.clone(),
        choices,
        read_only: form.read_only.is_some(),
        expiry_days: form.expires.parse().unwrap_or(0),
        expiry_options: EXPIRY_DAYS,
        errors,
    });
    if secret {
        // The value must not be kept by caches.
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    if failed { unprocessable(response) } else { response }
}

/// The creation form. Every scope category is a field `scope_<category>` with `none`, `read` or `write`.
#[derive(Default)]
struct TokenForm {
    name: String,
    read_only: Option<String>,
    expires: String,
    levels: Vec<(String, String)>,
}

impl TokenForm {
    fn parse(body: &[u8]) -> Result<TokenForm, serde_urlencoded::de::Error> {
        let pairs: Vec<(String, String)> = serde_urlencoded::from_bytes(body)?;
        let mut form = TokenForm::default();
        for (key, value) in pairs {
            match key.as_str() {
                "name" => form.name = value,
                "read_only" => form.read_only = Some(value),
                "expires" => form.expires = value,
                other => {
                    if let Some(category) = other.strip_prefix("scope_") {
                        form.levels.push((category.to_owned(), value));
                    }
                }
            }
        }
        Ok(form)
    }

    fn level(&self, category: &str) -> &str {
        self.levels
            .iter()
            .find(|(c, _)| c == category)
            .map_or("none", |(_, level)| level.as_str())
    }

    fn scopes(&self) -> Scopes {
        ScopeCategory::ALL
            .into_iter()
            .filter_map(|category| match self.level(category.as_str()) {
                "write" => Some(Scope::Category(Access::Write, category)),
                "read" => Some(Scope::Category(Access::Read, category)),
                _ => None,
            })
            .collect()
    }
}

async fn applications_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Query(q): Query<SavedQuery>,
) -> Response {
    applications_view(
        &ctx,
        &user,
        q.saved.is_some(),
        None,
        TokenErrors::default(),
        &TokenForm::default(),
        OauthState::default(),
    )
    .await
}

async fn token_create(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(form) = TokenForm::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Ok(days) = form.expires.parse::<i64>() else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if !EXPIRY_DAYS.contains(&days) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let expires_at =
        (days > 0).then(|| Timestamp::from_unix_millis(ctx.now().as_unix_millis() + days * 24 * 3600 * 1000));
    let input = CreateToken {
        name: form.name.clone(),
        scopes: form.scopes(),
        expires_at,
        read_only: form.read_only.is_some(),
        ..Default::default()
    };
    let mut errors = TokenErrors::default();
    match tokens::create_token(&ctx, user.actor(), input).await {
        Ok(created) => {
            let secret = created.secret.expose().to_owned();
            return applications_view(
                &ctx,
                &user,
                false,
                Some(secret),
                TokenErrors::default(),
                &TokenForm::default(),
                OauthState::default(),
            )
            .await;
        }
        Err(Error::Conflict { code }) if code == codes::NAME_TAKEN => errors.name = text_for(code),
        Err(Error::Invalid { fields }) => {
            for field in fields {
                let text = text_for(field.code);
                match field.field.as_ref() {
                    "name" => errors.name = text,
                    "scopes" => errors.scopes = text,
                    "expires_at" => errors.expires = text,
                    _ => {}
                }
            }
        }
        Err(other) => {
            tracing::warn!(error = %other, "the token could not be created");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    }
    applications_view(&ctx, &user, false, None, errors, &form, OauthState::default()).await
}

async fn token_revoke(State(ctx): State<Ctx>, user: SignedInUser, Path(id): Path<i64>) -> Response {
    match tokens::revoke_token(&ctx, user.actor(), TokenId::new(id)).await {
        Ok(()) | Err(Error::NotFound) => Redirect::to("/user/settings/applications?saved=1").into_response(),
        Err(error) => {
            tracing::warn!(%error, "the token could not be revoked");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// OAuth: connected applications (grants) and the user's own applications

struct GrantRow {
    id: i64,
    application: String,
    scopes: String,
    repositories: Option<i64>,
    created: i64,
}

impl From<GrantInfo> for GrantRow {
    fn from(grant: GrantInfo) -> Self {
        GrantRow {
            id: grant.id.get(),
            application: grant.application.name,
            scopes: grant.scopes.to_string(),
            repositories: grant
                .repositories
                .map(|list| i64::try_from(list.len()).unwrap_or(i64::MAX)),
            created: grant.created_at.as_unix_millis() / 1000,
        }
    }
}

struct AppRow {
    id: i64,
    name: String,
    client_id: String,
    confidential: bool,
}

impl From<ApplicationInfo> for AppRow {
    fn from(app: ApplicationInfo) -> Self {
        AppRow {
            id: app.id.get(),
            name: app.name,
            client_id: app.client_id,
            confidential: app.confidential,
        }
    }
}

/// The client id, and for a confidential client the secret, shown once.
struct NewSecret {
    name: String,
    client_id: String,
    secret: Option<String>,
}

/// The form of a new or changed application. `redirect_uris` is the text of the textarea, one per line.
#[derive(Default)]
struct AppForm {
    name: String,
    redirect_uris: String,
    confidential: bool,
}

#[derive(Default)]
struct AppErrors {
    name: Option<String>,
    redirect_uris: Option<String>,
}

impl AppErrors {
    fn any(&self) -> bool {
        self.name.is_some() || self.redirect_uris.is_some()
    }

    fn from_error(error: &Error) -> Option<AppErrors> {
        let mut errors = AppErrors::default();
        match error {
            Error::Conflict { code } if *code == codes::NAME_TAKEN => errors.name = text_for(code),
            Error::Invalid { fields } => {
                for field in fields {
                    match field.field.as_ref() {
                        "name" => errors.name = text_for(field.code),
                        "redirect_uris" => errors.redirect_uris = text_for(field.code),
                        _ => {}
                    }
                }
            }
            _ => return None,
        }
        errors.any().then_some(errors)
    }
}

fn parse_app_form(body: &[u8]) -> Result<AppForm, serde_urlencoded::de::Error> {
    let pairs: Vec<(String, String)> = serde_urlencoded::from_bytes(body)?;
    let mut form = AppForm::default();
    for (key, value) in pairs {
        match key.as_str() {
            "name" => form.name = value,
            "redirect_uris" => form.redirect_uris = value,
            "confidential" => form.confidential = true,
            _ => {}
        }
    }
    Ok(form)
}

fn uris_of(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

async fn oauth_create(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(form) = parse_app_form(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let input = CreateApplication {
        name: form.name.clone(),
        redirect_uris: uris_of(&form.redirect_uris),
        confidential: form.confidential,
        ..Default::default()
    };
    let state = match oauth::create_application(&ctx, user.actor(), input).await {
        Ok(created) => OauthState {
            new_secret: Some(NewSecret {
                name: created.application.name,
                client_id: created.application.client_id,
                secret: created.secret.map(|secret| secret.expose().to_owned()),
            }),
            ..Default::default()
        },
        Err(error) => match AppErrors::from_error(&error) {
            Some(errors) => OauthState {
                form,
                errors,
                ..Default::default()
            },
            None => {
                tracing::warn!(%error, "the application could not be created");
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
        },
    };
    applications_view(
        &ctx,
        &user,
        false,
        None,
        TokenErrors::default(),
        &TokenForm::default(),
        state,
    )
    .await
}

async fn grant_revoke(State(ctx): State<Ctx>, user: SignedInUser, Path(id): Path<i64>) -> Response {
    match oauth::revoke_grant(&ctx, user.actor(), GrantId::new(id)).await {
        Ok(()) | Err(Error::NotFound) => Redirect::to("/user/settings/applications?saved=1").into_response(),
        Err(error) => {
            tracing::warn!(%error, "the grant could not be revoked");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

#[derive(Template)]
#[template(path = "pages/settings/application_edit.html")]
struct ApplicationEditPage {
    shell: Shell,
    saved: bool,
    general_error: Option<String>,
    section: &'static str,
    app: AppRow,
    new_secret: Option<NewSecret>,
    name: String,
    redirect_uris: String,
    errors: AppErrors,
}

async fn oauth_edit_view(
    ctx: &Ctx,
    user: &SignedInUser,
    app: ApplicationInfo,
    saved: bool,
    new_secret: Option<NewSecret>,
    form: Option<AppForm>,
    errors: AppErrors,
) -> Response {
    let secret = new_secret.is_some();
    let failed = errors.any();
    let (name, redirect_uris) = match form {
        Some(form) => (form.name, form.redirect_uris),
        None => (app.name.clone(), app.redirect_uris.join("\n")),
    };
    let mut response = render(&ApplicationEditPage {
        shell: Shell::new(ctx, user.viewer(), "/user/settings/applications", "settings").await,
        saved,
        general_error: None,
        section: "applications",
        app: AppRow::from(app),
        new_secret,
        name,
        redirect_uris,
        errors,
    });
    if secret {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    if failed { unprocessable(response) } else { response }
}

async fn oauth_edit_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path(id): Path<i64>,
    Query(q): Query<SavedQuery>,
) -> Response {
    match oauth::get_application(&ctx, user.actor(), ApplicationId::new(id)).await {
        Ok(app) => {
            oauth_edit_view(
                &ctx,
                &user,
                app,
                q.saved.is_some(),
                None,
                None,
                AppErrors::default(),
            )
            .await
        }
        Err(Error::NotFound | Error::Forbidden) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => {
            tracing::warn!(%error, "the application could not be read");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

async fn oauth_update(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path(id): Path<i64>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(form) = parse_app_form(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let application = ApplicationId::new(id);
    let input = UpdateApplication {
        application,
        name: Some(form.name.clone()),
        redirect_uris: Some(uris_of(&form.redirect_uris)),
    };
    match oauth::update_application(&ctx, user.actor(), input).await {
        Ok(_) => Redirect::to(&format!("/user/settings/applications/oauth/{id}?saved=1")).into_response(),
        Err(Error::NotFound | Error::Forbidden) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => match AppErrors::from_error(&error) {
            Some(errors) => match oauth::get_application(&ctx, user.actor(), application).await {
                Ok(app) => oauth_edit_view(&ctx, &user, app, false, None, Some(form), errors).await,
                Err(_) => StatusCode::NOT_FOUND.into_response(),
            },
            None => {
                tracing::warn!(%error, "the application could not be changed");
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
        },
    }
}

async fn oauth_rotate(State(ctx): State<Ctx>, user: SignedInUser, Path(id): Path<i64>) -> Response {
    match oauth::rotate_application_secret(&ctx, user.actor(), ApplicationId::new(id)).await {
        Ok(created) => {
            let secret = NewSecret {
                name: created.application.name.clone(),
                client_id: created.application.client_id.clone(),
                secret: created.secret.map(|secret| secret.expose().to_owned()),
            };
            oauth_edit_view(
                &ctx,
                &user,
                created.application,
                false,
                Some(secret),
                None,
                AppErrors::default(),
            )
            .await
        }
        Err(Error::NotFound | Error::Forbidden) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => {
            tracing::warn!(%error, "the secret could not be rotated");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

async fn oauth_delete(State(ctx): State<Ctx>, user: SignedInUser, Path(id): Path<i64>) -> Response {
    match oauth::delete_application(&ctx, user.actor(), ApplicationId::new(id)).await {
        Ok(()) => Redirect::to("/user/settings/applications?saved=1").into_response(),
        Err(Error::NotFound | Error::Forbidden) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => {
            tracing::warn!(%error, "the application could not be deleted");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}
