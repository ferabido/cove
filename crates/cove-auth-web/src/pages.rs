//! The built-in pages: sign-in, sign-out and consent. Plain HTML forms without scripts; the web UI
//! restyles them later.

use std::fmt::Write as _;
use std::net::SocketAddr;

use axum::body::{Bytes, to_bytes};
use axum::extract::{ConnectInfo, RawQuery, Request, State};
use axum::response::{IntoResponse, Redirect, Response};
use cove_core::sessions::{self, SESSION_LIFETIME, SignIn, SignInStep, SignedIn};
use cove_core::users::{Credentials, Password, UserRef};
use cove_core::{Actor, Error};
use http::{HeaderMap, HeaderValue, StatusCode, header};
use serde::Deserialize;

use crate::consent::ConsentOutcome;
use crate::extract::{CsrfToken, SignedInUser};
use crate::layer::{Resolved, append_cookie};
use crate::renderer::AuthPage;
use crate::texts::Texts;
use crate::{AuthWeb, CONSENT_PATH, REDIRECT_PARAMETER, SECOND_FACTOR_PATH, SIGN_IN_PATH, SIGN_OUT_PATH};

/// The largest form body of these pages.
const MAX_BODY_BYTES: usize = 16 * 1024;
/// The longest path to return to after signing in.
const MAX_REDIRECT_LEN: usize = 2048;

const STYLE: &str = "body{font-family:system-ui,sans-serif;margin:0;background:#f6f7f9;color:#1f2328}\
main{max-width:24rem;margin:4rem auto;padding:2rem;background:#fff;border:1px solid #d0d7de;border-radius:8px}\
h1{font-size:1.4rem;margin-top:0}label{display:block;margin:1rem 0 .3rem}\
input[type=text],input[type=password]{width:100%;box-sizing:border-box;padding:.5rem;font-size:1rem}\
button{margin-top:1.2rem;padding:.5rem 1rem;font-size:1rem}.error{color:#b42318}\
@media (prefers-color-scheme:dark){body{background:#0d1117;color:#e6edf3}main{background:#161b22;border-color:#30363d}}";

/// Escapes text for HTML element content and quoted attribute values.
pub(crate) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// A whole page with the security headers. `form_action_self` limits where forms may post (not on the
/// consent page, whose decision may redirect to the client). With a [`PageRenderer`](crate::PageRenderer)
/// the styled page replaces the built-in one.
pub(crate) fn page(
    renderer: Option<&dyn crate::PageRenderer>,
    status: StatusCode,
    view: AuthPage<'_>,
    form_action_self: bool,
) -> Response {
    let t = view.texts();
    let (html, csp) = match renderer.and_then(|r| r.render(&view, form_action_self)) {
        Some(rendered) => (rendered.html, rendered.csp),
        None => (
            builtin(t, view.title(), &builtin_body(&view)),
            if form_action_self {
                "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'"
            } else {
                "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'"
            }
            .to_owned(),
        ),
    };
    let mut response = (status, html).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    if let Ok(csp) = HeaderValue::from_str(&csp) {
        headers.insert(header::CONTENT_SECURITY_POLICY, csp);
    }
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("same-origin"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn builtin(t: &Texts, title: &str, body: &str) -> String {
    format!(
        "<!DOCTYPE html>\n<html lang=\"{lang}\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <meta name=\"referrer\" content=\"same-origin\">\
         <title>{title} · ferabido-cove</title><style>{STYLE}</style></head>\
         <body><main class=\"auth\"><h1>{title}</h1>\n{body}</main></body></html>\n",
        lang = t.lang,
        title = escape(title),
    )
}

fn builtin_body(view: &AuthPage<'_>) -> String {
    match view {
        AuthPage::SignIn {
            texts,
            csrf,
            login,
            redirect_to,
            error,
            sources,
            local_form,
        } => sign_in_form(texts, csrf, login, redirect_to, *error, sources, *local_form),
        AuthPage::SignedIn { texts, csrf } => sign_out_form(texts, csrf),
        AuthPage::SecondFactor {
            texts,
            csrf,
            redirect_to,
            code,
            error,
            ..
        } => second_factor_form(texts, csrf, redirect_to, *code, *error),
        AuthPage::Consent {
            texts,
            csrf,
            request_id,
            request,
        } => consent_body(texts, csrf, request_id, request),
        AuthPage::Message { id, text, error, .. } => {
            if *error {
                format!("<p class=\"error\" id=\"{id}\">{}</p>\n", escape(text))
            } else {
                format!("<p id=\"{id}\">{}</p>\n", escape(text))
            }
        }
    }
}

/// The answer to a request whose CSRF check failed: `403` with a short page.
pub(crate) fn csrf_failed(auth: &AuthWeb, headers: &HeaderMap) -> Response {
    let t = auth.texts(headers);
    page(
        auth.renderer(),
        StatusCode::FORBIDDEN,
        AuthPage::Message {
            texts: t,
            title: t.csrf_title,
            id: "csrf-error",
            text: t.csrf_text,
            error: true,
        },
        true,
    )
}

/// The answer to a request other than a page view from a user who must set up a second factor first.
pub(crate) fn two_factor_required(auth: &AuthWeb, headers: &HeaderMap) -> Response {
    let t = auth.texts(headers);
    page(
        auth.renderer(),
        StatusCode::FORBIDDEN,
        AuthPage::Message {
            texts: t,
            title: t.second_factor_title,
            id: "two-factor-required",
            text: t.enrolment_required,
            error: true,
        },
        true,
    )
}

pub(crate) fn not_found(auth: &AuthWeb, t: &'static Texts) -> Response {
    page(
        auth.renderer(),
        StatusCode::NOT_FOUND,
        AuthPage::Message {
            texts: t,
            title: t.not_found_title,
            id: "not-found",
            text: t.not_found_text,
            error: false,
        },
        true,
    )
}

/// A local path to return to: starts with one `/` (not `//` or `/\`, which browsers read as another
/// host), no control characters, not too long. Anything else is `/`.
pub(crate) fn safe_redirect(target: Option<&str>) -> String {
    match target {
        Some(path)
            if path.starts_with('/')
                && !path.starts_with("//")
                && !path.starts_with("/\\")
                && path.len() <= MAX_REDIRECT_LEN
                && !path.chars().any(|c| c.is_control() || c.is_whitespace()) =>
        {
            path.to_owned()
        }
        _ => "/".to_owned(),
    }
}

pub(crate) fn query_field(query: Option<&str>, name: &str) -> Option<String> {
    serde_urlencoded::from_str::<Vec<(String, String)>>(query?)
        .ok()?
        .into_iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value)
}

/// The authentication sources of the sign-in page and whether it shows the password fields.
pub(crate) async fn sign_in_context(
    auth: &AuthWeb,
    local_requested: bool,
) -> (Vec<cove_core::auth_sources::SignInSource>, bool) {
    let sources = cove_core::auth_sources::list_sign_in_sources(auth.ctx())
        .await
        .unwrap_or_default();
    let local = local_requested
        || sources.is_empty()
        || !cove_core::auth_sources::local_passwords_disabled(auth.ctx());
    (sources, local)
}

fn sign_in_form(
    t: &Texts,
    csrf: &CsrfToken,
    login: &str,
    redirect_to: &str,
    error: Option<&str>,
    sources: &[cove_core::auth_sources::SignInSource],
    local_form: bool,
) -> String {
    let mut body = String::new();
    if let Some(error) = error {
        let _ = writeln!(
            body,
            "<p class=\"error\" id=\"sign-in-error\" role=\"alert\">{}</p>",
            escape(error)
        );
    }
    let fields = if local_form {
        format!(
            "<label for=\"login\">{login_label}</label>\
             <input type=\"text\" id=\"login\" name=\"login\" value=\"{login}\" autocomplete=\"username\" \
             autocapitalize=\"none\" spellcheck=\"false\" required autofocus>\n\
             <label for=\"password\">{password_label}</label>\
             <input type=\"password\" id=\"password\" name=\"password\" autocomplete=\"current-password\" required>\n\
             <button type=\"submit\">{button}</button>\n",
            login_label = escape(t.login_label),
            login = escape(login),
            password_label = escape(t.password_label),
            button = escape(t.sign_in_button),
        )
    } else {
        String::new()
    };
    let _ = write!(
        body,
        "<form method=\"post\" action=\"{SIGN_IN_PATH}\" id=\"sign-in\">\n{csrf}\n\
         <input type=\"hidden\" name=\"{REDIRECT_PARAMETER}\" value=\"{redirect}\">\n{fields}</form>\n",
        csrf = csrf.hidden_input(),
        redirect = escape(redirect_to),
    );
    if !sources.is_empty() {
        body.push_str("<ul id=\"sign-in-sources\">\n");
        for source in sources {
            let query = serde_urlencoded::to_string([(REDIRECT_PARAMETER, redirect_to)]).unwrap_or_default();
            let _ = writeln!(
                body,
                "<li><a href=\"/user/oauth2/{id}?{query}\" class=\"sign-in-source\" data-source=\"{id}\">{with} {name}</a></li>",
                id = source.id,
                with = escape(t.sign_in_with),
                name = escape(&source.name),
            );
        }
        body.push_str("</ul>\n");
        if !local_form {
            let _ = writeln!(
                body,
                "<p id=\"local-passwords-off\">{} <a href=\"{SIGN_IN_PATH}?local=1\" id=\"administrator-sign-in\">{}</a></p>",
                escape(t.local_passwords_off),
                escape(t.administrator_sign_in),
            );
        }
    }
    body
}

fn second_factor_form(
    t: &Texts,
    csrf: &CsrfToken,
    redirect_to: &str,
    code: bool,
    error: Option<&str>,
) -> String {
    let mut body = String::new();
    if let Some(error) = error {
        let _ = writeln!(
            body,
            "<p class=\"error\" id=\"second-factor-error\" role=\"alert\">{}</p>",
            escape(error)
        );
    }
    if code {
        let _ = write!(
            body,
            "<form method=\"post\" action=\"{SECOND_FACTOR_PATH}\" id=\"second-factor\">\n{csrf}\n\
             <input type=\"hidden\" name=\"{REDIRECT_PARAMETER}\" value=\"{redirect}\">\n\
             <p>{intro}</p>\n\
             <label for=\"code\">{label}</label>\
             <input type=\"text\" id=\"code\" name=\"code\" autocomplete=\"one-time-code\" \
             autocapitalize=\"none\" spellcheck=\"false\" required autofocus>\n\
             <p>{hint}</p>\n\
             <button type=\"submit\">{button}</button>\n</form>\n",
            csrf = csrf.hidden_input(),
            redirect = escape(redirect_to),
            intro = escape(t.second_factor_intro),
            label = escape(t.code_label),
            hint = escape(t.code_hint),
            button = escape(t.verify_button),
        );
    }
    body
}

fn sign_out_form(t: &Texts, csrf: &CsrfToken) -> String {
    format!(
        "<p id=\"signed-in\">{}</p>\n<form method=\"post\" action=\"{SIGN_OUT_PATH}\" id=\"sign-out\">\n{}\n\
         <button type=\"submit\">{}</button>\n</form>\n",
        escape(t.signed_in_as),
        csrf.hidden_input(),
        escape(t.sign_out_button),
    )
}

/// `GET /user/login`: the form, or for a signed-in user the way back (or a sign-out button).
pub(crate) async fn sign_in_page(State(auth): State<AuthWeb>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    let t = auth.texts(&parts.headers);
    let Some(resolved) = parts.extensions.get::<Resolved>() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let csrf = CsrfToken::new(resolved.csrf.clone());
    let back = query_field(parts.uri.query(), REDIRECT_PARAMETER);
    if resolved.session.is_some() {
        if back.is_some() {
            return Redirect::to(&safe_redirect(back.as_deref())).into_response();
        }
        return page(
            auth.renderer(),
            StatusCode::OK,
            AuthPage::SignedIn {
                texts: t,
                csrf: &csrf,
            },
            true,
        );
    }
    let redirect_to = safe_redirect(back.as_deref());
    let local_requested = query_field(parts.uri.query(), "local").is_some_and(|v| v == "1");
    let (sources, local_form) = sign_in_context(&auth, local_requested).await;
    let view = AuthPage::SignIn {
        texts: t,
        csrf: &csrf,
        login: "",
        redirect_to: &redirect_to,
        error: None,
        sources: &sources,
        local_form,
    };
    page(auth.renderer(), StatusCode::OK, view, true)
}

#[derive(Deserialize)]
struct SignInForm {
    #[serde(default)]
    login: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    redirect_to: Option<String>,
}

/// `POST /user/login`: signs in, sets the new session cookie and returns to where the user came from.
pub(crate) async fn sign_in(State(auth): State<AuthWeb>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let t = auth.texts(&parts.headers);
    let Some(resolved) = parts.extensions.get::<Resolved>().cloned() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let client = parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(addr)| addr.ip());
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let Ok(form) = serde_urlencoded::from_bytes::<SignInForm>(&bytes) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let redirect_to = safe_redirect(form.redirect_to.as_deref());
    let login = form.login.trim().to_owned();
    let input = SignIn::new(
        Credentials {
            login: login.clone(),
            password: Password::new(form.password),
        },
        client,
    )
    .previous(resolved.session_value.clone())
    .user_agent(
        parts
            .headers
            .get(header::USER_AGENT)
            .and_then(|value| value.to_str().ok()),
    );
    match sessions::begin_sign_in(auth.ctx(), &resolved.actor, input).await {
        Ok(SignInStep::Done(signed)) => session_redirect(&auth, &signed, &redirect_to),
        Ok(SignInStep::SecondFactor(pending)) => {
            let mode = auth.config().cookies;
            let query =
                serde_urlencoded::to_string([(REDIRECT_PARAMETER, redirect_to.as_str())]).unwrap_or_default();
            let mut response = Redirect::to(&format!("{SECOND_FACTOR_PATH}?{query}")).into_response();
            append_cookie(
                &mut response,
                mode.set_cookie(
                    mode.second_factor_cookie(),
                    pending.secret.expose(),
                    Some(cove_core::twofa::CHALLENGE_LIFETIME),
                ),
            );
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
        }
        Ok(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        Err(error) => {
            let csrf = CsrfToken::new(resolved.csrf);
            let (status, message) = match &error {
                Error::Unauthenticated => (StatusCode::UNAUTHORIZED, t.wrong_credentials),
                Error::Forbidden => (StatusCode::FORBIDDEN, t.account_disabled),
                Error::RateLimited { .. } => (StatusCode::TOO_MANY_REQUESTS, t.too_many_attempts),
                _ => (StatusCode::INTERNAL_SERVER_ERROR, t.failed),
            };
            let (sources, _) = sign_in_context(&auth, true).await;
            let view = AuthPage::SignIn {
                texts: t,
                csrf: &csrf,
                login: &login,
                redirect_to: &redirect_to,
                error: Some(message),
                sources: &sources,
                local_form: true,
            };
            let mut response = page(auth.renderer(), status, view, true);
            if let Error::RateLimited { retry_after } = error
                && let Ok(value) = HeaderValue::from_str(&retry_after.as_secs().max(1).to_string())
            {
                response.headers_mut().insert(header::RETRY_AFTER, value);
            }
            response
        }
    }
}

/// The answer to a finished sign-in: the new session cookie, the seed and pending cookies removed, and
/// the way back.
pub(crate) fn session_redirect(auth: &AuthWeb, signed: &SignedIn, redirect_to: &str) -> Response {
    let mut response = Redirect::to(redirect_to).into_response();
    set_session_cookies(auth, signed, &mut response);
    response
}

/// Adds the cookies of a new session to `response`.
pub(crate) fn set_session_cookies(auth: &AuthWeb, signed: &SignedIn, response: &mut Response) {
    let mode = auth.config().cookies;
    append_cookie(
        response,
        mode.set_cookie(
            mode.session_cookie(),
            signed.secret.expose(),
            Some(SESSION_LIFETIME),
        ),
    );
    append_cookie(response, mode.delete_cookie(mode.seed_cookie()));
    append_cookie(response, mode.delete_cookie(mode.second_factor_cookie()));
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
}

/// `POST /user/logout`: ends the session and removes its cookie.
pub(crate) async fn sign_out(State(auth): State<AuthWeb>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    let mode = auth.config().cookies;
    if let Some(value) = parts
        .extensions
        .get::<Resolved>()
        .and_then(|resolved| resolved.session_value.as_deref())
        && let Err(error) = sessions::sign_out(auth.ctx(), value).await
    {
        tracing::error!(%error, "could not end a session");
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let mut response = Redirect::to(SIGN_IN_PATH).into_response();
    append_cookie(&mut response, mode.delete_cookie(mode.session_cookie()));
    response
}

fn consent_body(t: &Texts, csrf: &CsrfToken, request_id: &str, request: &crate::ConsentRequest) -> String {
    let mut body = format!(
        "<p id=\"consent-client\"><strong>{}</strong> {}</p>\n\
         <p id=\"consent-redirect\">{} <code>{}</code></p>\n<h2>{}</h2>\n<ul id=\"consent-scopes\">\n",
        escape(&request.client_name),
        escape(t.consent_intro),
        escape(t.consent_redirect),
        escape(&request.redirect_host),
        escape(t.consent_scopes),
    );
    for scope in &request.scopes {
        match t.identity_scope(scope) {
            Some(text) => {
                let _ = writeln!(body, "<li><code>{}</code> {}</li>", escape(scope), escape(text));
            }
            None => {
                let _ = writeln!(body, "<li><code>{}</code></li>", escape(scope));
            }
        }
    }
    body.push_str("</ul>\n");
    if request.repositories.is_empty() {
        let _ = writeln!(
            body,
            "<p id=\"consent-all-repositories\">{}</p>",
            escape(t.consent_all_repositories)
        );
    } else {
        let _ = writeln!(
            body,
            "<h2>{}</h2>\n<ul id=\"consent-repositories\">",
            escape(t.consent_repositories)
        );
        for repo in &request.repositories {
            let _ = writeln!(body, "<li>{}</li>", escape(repo));
        }
        body.push_str("</ul>\n");
    }
    let _ = write!(
        body,
        "<form method=\"post\" action=\"{CONSENT_PATH}\" id=\"consent\">\n{}\n\
         <input type=\"hidden\" name=\"request\" value=\"{}\">\n\
         <button type=\"submit\" name=\"decision\" value=\"approve\" id=\"approve\">{}</button>\n\
         <button type=\"submit\" name=\"decision\" value=\"deny\" id=\"deny\">{}</button>\n</form>\n",
        csrf.hidden_input(),
        escape(request_id),
        escape(t.approve_button),
        escape(t.deny_button),
    );
    body
}

fn consent_error(auth: &AuthWeb, t: &'static Texts, error: &Error) -> Response {
    match error {
        Error::NotFound | Error::Unauthenticated | Error::Forbidden => not_found(auth, t),
        other => {
            tracing::error!(error = %other, "the consent handler failed");
            page(
                auth.renderer(),
                StatusCode::INTERNAL_SERVER_ERROR,
                AuthPage::Message {
                    texts: t,
                    title: t.consent_title,
                    id: "consent-error",
                    text: t.failed,
                    error: true,
                },
                false,
            )
        }
    }
}

/// `GET /user/consent?request=<id>`: what the client asks for, with "Approve" and "Deny".
pub(crate) async fn consent_page(
    State(auth): State<AuthWeb>,
    user: SignedInUser,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    let t = auth
        .texts_for_user(&headers, UserRef::Id(user.id()), user.actor())
        .await;
    let (Some(handler), Some(request_id)) = (&auth.inner.consent, query_field(query.as_deref(), "request"))
    else {
        return not_found(&auth, t);
    };
    match handler.pending(auth.ctx(), user.actor(), &request_id).await {
        Ok(request) => page(
            auth.renderer(),
            StatusCode::OK,
            AuthPage::Consent {
                texts: t,
                csrf: user.csrf(),
                request_id: &request_id,
                request: &request,
            },
            false,
        ),
        Err(error) => consent_error(&auth, t, &error),
    }
}

#[derive(Deserialize)]
struct ConsentForm {
    request: String,
    decision: String,
}

/// `POST /user/consent`: passes the decision to the handler and follows its outcome.
pub(crate) async fn consent_decide(
    State(auth): State<AuthWeb>,
    user: SignedInUser,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let t = auth
        .texts_for_user(&headers, UserRef::Id(user.id()), user.actor())
        .await;
    let Some(handler) = &auth.inner.consent else {
        return not_found(&auth, t);
    };
    let Ok(form) = serde_urlencoded::from_bytes::<ConsentForm>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let approved = match form.decision.as_str() {
        "approve" => true,
        "deny" => false,
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    let actor: &Actor = user.actor();
    match handler.decide(auth.ctx(), actor, &form.request, approved).await {
        Ok(ConsentOutcome::Redirect(url)) => Redirect::to(&url).into_response(),
        Ok(ConsentOutcome::Done { approved }) => {
            let (id, text) = if approved {
                ("consent-approved", t.approved)
            } else {
                ("consent-denied", t.denied)
            };
            page(
                auth.renderer(),
                StatusCode::OK,
                AuthPage::Message {
                    texts: t,
                    title: t.consent_title,
                    id,
                    text,
                    error: false,
                },
                false,
            )
        }
        Err(error) => consent_error(&auth, t, &error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_local_paths_are_redirect_targets() {
        assert_eq!(safe_redirect(Some("/alice/repo?tab=1")), "/alice/repo?tab=1");
        for bad in [
            "//evil.example",
            "/\\evil.example",
            "https://evil.example",
            "evil",
            "",
            "/a\nb",
            "/a b",
        ] {
            assert_eq!(safe_redirect(Some(bad)), "/", "{bad:?}");
        }
        assert_eq!(safe_redirect(None), "/");
        assert_eq!(safe_redirect(Some(&format!("/{}", "a".repeat(3000)))), "/");
    }

    #[test]
    fn escaping() {
        assert_eq!(
            escape(r#"<a href="x">'&'</a>"#),
            "&lt;a href=&quot;x&quot;&gt;&#39;&amp;&#39;&lt;/a&gt;"
        );
    }
}
