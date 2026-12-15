//! The sign-in, sign-out, consent and message pages of `cove-auth-web`, rendered with the design system
//! (E04.5). [`styled`] gives an [`AuthWeb`] this renderer; the forms, field names and element ids stay
//! those of the built-in pages.

use std::sync::Arc;

use askama::Template;
use cove_auth_web::{AuthPage, AuthWeb, PageRenderer, RenderedPage, Texts};
use cove_core::Ctx;
use cove_core::users::{self, RegistrationPolicy};

use crate::i18n::{self, Locale};
use crate::pages::shell::Shell;

/// `auth` with its pages rendered by the web UI.
pub fn styled(auth: AuthWeb) -> AuthWeb {
    let renderer = Styled {
        ctx: auth.ctx().clone(),
    };
    auth.with_renderer(Arc::new(renderer))
}

struct Styled {
    ctx: Ctx,
}

#[derive(Template)]
#[template(path = "pages/auth/sign_in.html")]
struct SignInPage<'a> {
    shell: Shell,
    texts: &'static Texts,
    login: &'a str,
    redirect_to: &'a str,
    error: Option<&'a str>,
    /// The instance lets people register: link to the sign-up page.
    signup: bool,
    /// The instance sends e-mail: link to the password reset.
    forgot: bool,
    /// The enabled authentication sources (buttons).
    sources: &'a [cove_core::auth_sources::SignInSource],
    /// The password fields are shown.
    local_form: bool,
    /// `redirect_to` as a query value.
    redirect_query: String,
}

#[derive(Template)]
#[template(path = "pages/auth/second_factor.html")]
struct SecondFactorPage<'a> {
    shell: Shell,
    texts: &'static Texts,
    redirect_to: &'a str,
    code: bool,
    webauthn: bool,
    error: Option<&'a str>,
}

#[derive(Template)]
#[template(path = "pages/auth/signed_in.html")]
struct SignedInPage {
    shell: Shell,
    texts: &'static Texts,
}

#[derive(Template)]
#[template(path = "pages/auth/message.html")]
struct MessagePage<'a> {
    shell: Shell,
    title: &'a str,
    id: &'a str,
    text: &'a str,
    is_error: bool,
}

#[derive(Template)]
#[template(path = "pages/auth/consent.html")]
struct ConsentPage<'a> {
    shell: Shell,
    texts: &'static Texts,
    request_id: &'a str,
    request: &'a cove_auth_web::ConsentRequest,
}

impl PageRenderer for Styled {
    fn render(&self, page: &AuthPage<'_>, form_action_self: bool) -> Option<RenderedPage> {
        // These pages are served outside the web router: set the locale of their language here.
        let locale = Locale::from_tag(page.texts().lang)
            .unwrap_or_default()
            .with_form(None, self.ctx.ui_policy().german_address.as_deref());
        let shell = |csrf: &str| Shell::minimal(&self.ctx, csrf);
        let html = i18n::in_locale(locale, || match page {
            AuthPage::SignIn {
                texts,
                csrf,
                login,
                redirect_to,
                error,
                sources,
                local_form,
            } => SignInPage {
                shell: shell(csrf.as_str()),
                texts,
                login,
                redirect_to,
                error: *error,
                signup: users::registration_policy(&self.ctx) != RegistrationPolicy::Closed,
                forgot: self.ctx.mail_enabled(),
                sources,
                local_form: *local_form,
                redirect_query: percent_encode(redirect_to),
            }
            .render(),
            AuthPage::SignedIn { texts, csrf } => SignedInPage {
                shell: shell(csrf.as_str()),
                texts,
            }
            .render(),
            AuthPage::SecondFactor {
                texts,
                csrf,
                redirect_to,
                code,
                webauthn,
                error,
            } => SecondFactorPage {
                shell: shell(csrf.as_str()),
                texts,
                redirect_to,
                code: *code,
                webauthn: *webauthn,
                error: *error,
            }
            .render(),
            AuthPage::Consent {
                texts,
                csrf,
                request_id,
                request,
            } => ConsentPage {
                shell: shell(csrf.as_str()),
                texts,
                request_id,
                request,
            }
            .render(),
            AuthPage::Message {
                title,
                id,
                text,
                error,
                ..
            } => MessagePage {
                shell: shell(""),
                title,
                id,
                text,
                is_error: *error,
            }
            .render(),
            _ => Err(askama::Error::Custom("unknown page".into())),
        });
        match html {
            Ok(html) => Some(RenderedPage {
                html,
                csp: crate::security::content_security_policy_for(form_action_self),
            }),
            Err(error) => {
                tracing::error!(%error, "rendering an authentication page failed");
                None
            }
        }
    }
}

/// `text` as a URL query value.
fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}
