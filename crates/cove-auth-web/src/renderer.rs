//! Styled pages: the web UI (`cove-web`) renders the sign-in, sign-out, consent and message pages with
//! its design system by implementing [`PageRenderer`]. Without one the built-in plain pages are served.
//!
//! The forms, field names, element ids and status codes stay the ones of the built-in pages
//! ([`AuthPage`] says which data a page has); a renderer only changes how they look.

use cove_core::sessions::SESSION_LIFETIME;

use crate::consent::ConsentRequest;
use crate::extract::CsrfToken;
use crate::texts::Texts;
use crate::{AuthWeb, CookieMode};

/// What a page shows. The texts are those of the visitor's language.
#[derive(Debug)]
#[non_exhaustive]
pub enum AuthPage<'a> {
    /// The sign-in form (`POST` to [`SIGN_IN_PATH`](crate::SIGN_IN_PATH)): fields `login`, `password` and
    /// the hidden `redirect_to`, plus the CSRF field.
    SignIn {
        /// The texts.
        texts: &'static Texts,
        /// The CSRF token for the form.
        csrf: &'a CsrfToken,
        /// The login typed before a failed attempt.
        login: &'a str,
        /// The local path to return to after signing in.
        redirect_to: &'a str,
        /// Why the last attempt failed.
        error: Option<&'a str>,
        /// The enabled authentication sources, in order: a link `GET /user/oauth2/{id}?redirect_to=...`
        /// each (the button "Sign in with" and the name).
        sources: &'a [cove_core::auth_sources::SignInSource],
        /// Whether the password fields are shown. `false` while local passwords are switched off: the page
        /// then offers [`SIGN_IN_PATH`](crate::SIGN_IN_PATH)`?local=1` for administrators, and the form
        /// stays for passkeys (hidden fields only).
        local_form: bool,
    },
    /// A signed-in user opened the sign-in page: a sign-out button (`POST` to
    /// [`SIGN_OUT_PATH`](crate::SIGN_OUT_PATH)).
    SignedIn {
        /// The texts.
        texts: &'static Texts,
        /// The CSRF token for the form.
        csrf: &'a CsrfToken,
    },
    /// The second step of a sign-in (E04.8): a form `POST` to
    /// [`SECOND_FACTOR_PATH`](crate::SECOND_FACTOR_PATH) with the field `code` (a TOTP or recovery code) and
    /// the hidden `redirect_to`; with `webauthn` also a button that runs the script (a security key or
    /// passkey answers instead).
    SecondFactor {
        /// The texts.
        texts: &'static Texts,
        /// The CSRF token for the form.
        csrf: &'a CsrfToken,
        /// The local path to return to after signing in.
        redirect_to: &'a str,
        /// A code can be entered (an authenticator app or recovery codes exist).
        code: bool,
        /// A passkey or security key can answer.
        webauthn: bool,
        /// Why the last attempt failed.
        error: Option<&'a str>,
    },
    /// What an application asks for, with the buttons `approve` and `deny` (the field `decision`).
    Consent {
        /// The texts.
        texts: &'static Texts,
        /// The CSRF token for the form.
        csrf: &'a CsrfToken,
        /// The id of the pending request, a hidden field named `request`.
        request_id: &'a str,
        /// The request.
        request: &'a ConsentRequest,
    },
    /// A title and one message: a failed CSRF check, an unknown request, a decision.
    Message {
        /// The texts.
        texts: &'static Texts,
        /// The title.
        title: &'a str,
        /// The `id` the message element carries (tests and scripts find it by it).
        id: &'a str,
        /// The message.
        text: &'a str,
        /// Whether it is an error.
        error: bool,
    },
}

impl<'a> AuthPage<'a> {
    /// The texts of the page.
    pub fn texts(&self) -> &'static Texts {
        match self {
            Self::SignIn { texts, .. }
            | Self::SignedIn { texts, .. }
            | Self::SecondFactor { texts, .. }
            | Self::Consent { texts, .. }
            | Self::Message { texts, .. } => texts,
        }
    }

    /// The title of the page.
    pub fn title(&self) -> &'a str {
        match self {
            Self::SignIn { texts, .. } | Self::SignedIn { texts, .. } => texts.sign_in_title,
            Self::SecondFactor { texts, .. } => texts.second_factor_title,
            Self::Consent { texts, .. } => texts.consent_title,
            Self::Message { title, .. } => title,
        }
    }
}

/// A page a renderer made.
#[derive(Debug)]
pub struct RenderedPage {
    /// The whole HTML document.
    pub html: String,
    /// The `Content-Security-Policy` of the page.
    pub csp: String,
}

/// Renders the pages of [`AuthWeb`] with the web UI's design system.
pub trait PageRenderer: Send + Sync + 'static {
    /// The page, or `None` to serve the built-in one. `form_action_self` is `false` on pages whose form
    /// may lead to another origin (the consent decision redirects to the client): the policy must then
    /// not restrict `form-action`.
    fn render(&self, page: &AuthPage<'_>, form_action_self: bool) -> Option<RenderedPage>;
}

impl AuthWeb {
    /// The `Set-Cookie` values that start a session whose secret is `secret` (a session value from
    /// [`sessions::sign_in`](cove_core::sessions::sign_in)) and remove the CSRF seed cookie. For
    /// interfaces that sign a user in themselves, such as the first-run setup.
    pub fn session_cookies(&self, secret: &str) -> [http::HeaderValue; 2] {
        let mode: CookieMode = self.config().cookies;
        [
            mode.set_cookie(mode.session_cookie(), secret, Some(SESSION_LIFETIME)),
            mode.delete_cookie(mode.seed_cookie()),
        ]
    }
}
