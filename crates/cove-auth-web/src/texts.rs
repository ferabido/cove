//! The texts of the built-in pages (`locales/`), in the language chosen by `Accept-Language` and, for German, in the
//! form of address (Sie or du) the instance or the signed-in user chose (E08.11). The files are described in
//! `cove_core::text`: `<lang>.toml`, `<lang>.<form>.toml`; a new language or form is a new file.

use std::collections::HashMap;
use std::sync::OnceLock;

use cove_core::text::Catalogues;
use http::{HeaderMap, header};

include!(concat!(env!("OUT_DIR"), "/auth_locales.rs"));

fn catalogues() -> &'static Catalogues {
    static CATALOGUES: OnceLock<Catalogues> = OnceLock::new();
    CATALOGUES.get_or_init(|| Catalogues::load(SOURCES))
}

/// The texts of one language.
#[derive(Debug)]
pub struct Texts {
    /// The language tag of the page (`en`, `de`).
    pub lang: &'static str,
    /// Text of the built-in pages.
    pub sign_in_title: &'static str,
    /// Text of the built-in pages.
    pub login_label: &'static str,
    /// Text of the built-in pages.
    pub password_label: &'static str,
    /// Text of the built-in pages.
    pub sign_in_button: &'static str,
    /// Text of the built-in pages.
    pub wrong_credentials: &'static str,
    /// Text of the built-in pages.
    pub account_disabled: &'static str,
    /// Text of the built-in pages.
    pub too_many_attempts: &'static str,
    /// Text of the built-in pages.
    pub failed: &'static str,
    /// Text of the built-in pages.
    pub signed_in_as: &'static str,
    /// Text of the built-in pages.
    pub sign_out_button: &'static str,
    /// Text of the built-in pages.
    pub csrf_title: &'static str,
    /// Text of the built-in pages.
    pub csrf_text: &'static str,
    /// Text of the built-in pages.
    pub consent_title: &'static str,
    /// Text of the built-in pages.
    pub consent_intro: &'static str,
    /// Text of the built-in pages.
    pub consent_scopes: &'static str,
    /// Text of the built-in pages: what the scope `openid` lets the application do.
    pub scope_openid: &'static str,
    /// Text of the built-in pages: what the scope `profile` lets the application do.
    pub scope_profile: &'static str,
    /// Text of the built-in pages: what the scope `email` lets the application do.
    pub scope_email: &'static str,
    /// Text of the built-in pages: what the scope `groups` lets the application do.
    pub scope_groups: &'static str,
    /// Text of the built-in pages.
    pub consent_repositories: &'static str,
    /// Text of the built-in pages.
    pub consent_all_repositories: &'static str,
    /// Text of the built-in pages.
    pub approve_button: &'static str,
    /// Text of the built-in pages.
    pub deny_button: &'static str,
    /// Text of the built-in pages.
    pub approved: &'static str,
    /// Text of the built-in pages.
    pub denied: &'static str,
    /// Text of the built-in pages.
    pub consent_redirect: &'static str,
    /// Text of the built-in pages.
    pub authorize_invalid_title: &'static str,
    /// Text of the built-in pages.
    pub authorize_invalid_text: &'static str,
    /// Text of the built-in pages.
    pub not_found_title: &'static str,
    /// Text of the built-in pages.
    pub not_found_text: &'static str,
    /// Second-factor page (E04.8).
    pub second_factor_title: &'static str,
    /// Second-factor page: what to enter.
    pub second_factor_intro: &'static str,
    /// Second-factor page: the label of the code field.
    pub code_label: &'static str,
    /// Second-factor page: the hint under the code field.
    pub code_hint: &'static str,
    /// Second-factor page: the button.
    pub verify_button: &'static str,
    /// Second-factor page: a wrong code.
    pub wrong_code: &'static str,
    /// Second-factor page: the pending sign-in ended.
    pub second_factor_expired: &'static str,
    /// Second-factor page: the button for a security key or passkey.
    pub use_security_key: &'static str,
    /// Sign-in page: the button for a passkey.
    pub passkey_button: &'static str,
    /// Shown by the script when the browser's ceremony failed.
    pub webauthn_failed: &'static str,
    /// Shown when the script's answer was refused.
    pub webauthn_refused: &'static str,
    /// The separator between the password form and the passkey button.
    pub or_text: &'static str,
    /// Why a page is replaced by the security settings (the instance requires two-factor).
    pub enrolment_required: &'static str,
    /// Sign-in page: the start of the button text of an authentication source ("Sign in with" + name).
    pub sign_in_with: &'static str,
    /// Sign-in page: the link that shows the password form while local passwords are off.
    pub administrator_sign_in: &'static str,
    /// Sign-in page: the hint when only other services can sign people in.
    pub local_passwords_off: &'static str,
    /// Title of the page that reports a failed sign-in through another service.
    pub external_title: &'static str,
    /// A sign-in through another service failed (unknown, expired or used state, refused code, bad token).
    pub external_failed: &'static str,
    /// The provider could not be reached.
    pub external_unavailable: &'static str,
    /// The instance does not create accounts at the first sign-in through a service.
    pub external_registration_closed: &'static str,
    /// The service gave no verified e-mail address.
    pub external_email_unverified: &'static str,
    /// The e-mail address belongs to an account that is not linked.
    pub external_email_taken: &'static str,
    /// The person is not in the group the source requires.
    pub external_group_required: &'static str,
    /// The account waits for an administrator.
    pub external_awaiting_approval: &'static str,
    /// The external account is linked to another account.
    pub external_identity_taken: &'static str,
    /// This account is linked at that source already.
    pub external_identity_exists: &'static str,
}

impl Texts {
    /// What an identity scope means, for the consent page; `None` for the API scopes (shown by name).
    pub fn identity_scope(&self, scope: &str) -> Option<&'static str> {
        match scope {
            "openid" => Some(self.scope_openid),
            "profile" => Some(self.scope_profile),
            "email" => Some(self.scope_email),
            "groups" => Some(self.scope_groups),
            _ => None,
        }
    }
}

/// Builds the texts of a language and form from the catalogue; a missing key is a bug (a test checks every
/// one) and shows as an empty text.
fn build(lang: &'static str, form: Option<&'static str>) -> Texts {
    let catalogue = catalogues();
    let get = |key: &str| -> &'static str {
        catalogue.get(lang, form, key).unwrap_or_else(|| {
            tracing::warn!(key, lang, "missing text of the built-in pages");
            ""
        })
    };
    Texts {
        lang,
        sign_in_title: get("sign_in_title"),
        login_label: get("login_label"),
        password_label: get("password_label"),
        sign_in_button: get("sign_in_button"),
        wrong_credentials: get("wrong_credentials"),
        account_disabled: get("account_disabled"),
        too_many_attempts: get("too_many_attempts"),
        failed: get("failed"),
        signed_in_as: get("signed_in_as"),
        sign_out_button: get("sign_out_button"),
        csrf_title: get("csrf_title"),
        csrf_text: get("csrf_text"),
        consent_title: get("consent_title"),
        consent_intro: get("consent_intro"),
        consent_scopes: get("consent_scopes"),
        scope_openid: get("scope_openid"),
        scope_profile: get("scope_profile"),
        scope_email: get("scope_email"),
        scope_groups: get("scope_groups"),
        consent_repositories: get("consent_repositories"),
        consent_all_repositories: get("consent_all_repositories"),
        approve_button: get("approve_button"),
        deny_button: get("deny_button"),
        approved: get("approved"),
        denied: get("denied"),
        consent_redirect: get("consent_redirect"),
        authorize_invalid_title: get("authorize_invalid_title"),
        authorize_invalid_text: get("authorize_invalid_text"),
        not_found_title: get("not_found_title"),
        not_found_text: get("not_found_text"),
        second_factor_title: get("second_factor_title"),
        second_factor_intro: get("second_factor_intro"),
        code_label: get("code_label"),
        code_hint: get("code_hint"),
        verify_button: get("verify_button"),
        wrong_code: get("wrong_code"),
        second_factor_expired: get("second_factor_expired"),
        use_security_key: get("use_security_key"),
        passkey_button: get("passkey_button"),
        webauthn_failed: get("webauthn_failed"),
        webauthn_refused: get("webauthn_refused"),
        or_text: get("or_text"),
        enrolment_required: get("enrolment_required"),
        sign_in_with: get("sign_in_with"),
        administrator_sign_in: get("administrator_sign_in"),
        local_passwords_off: get("local_passwords_off"),
        external_title: get("external_title"),
        external_failed: get("external_failed"),
        external_unavailable: get("external_unavailable"),
        external_registration_closed: get("external_registration_closed"),
        external_email_unverified: get("external_email_unverified"),
        external_email_taken: get("external_email_taken"),
        external_group_required: get("external_group_required"),
        external_awaiting_approval: get("external_awaiting_approval"),
        external_identity_taken: get("external_identity_taken"),
        external_identity_exists: get("external_identity_exists"),
    }
}

/// The texts of every language and form, built once, leaked for the life of the process.
fn all() -> &'static HashMap<(&'static str, Option<&'static str>), &'static Texts> {
    static ALL: OnceLock<HashMap<(&'static str, Option<&'static str>), &'static Texts>> = OnceLock::new();
    ALL.get_or_init(|| {
        let catalogue = catalogues();
        let mut all = HashMap::new();
        for lang in catalogue.languages() {
            let forms = catalogue.forms(lang);
            let forms: Vec<Option<&'static str>> = if forms.is_empty() {
                vec![None]
            } else {
                forms.into_iter().map(Some).collect()
            };
            for form in forms {
                all.insert((lang, form), &*Box::leak(Box::new(build(lang, form))));
            }
        }
        all
    })
}

/// The texts of `lang` in the form of address `chosen` (a user's choice), else `instance` (the instance's),
/// else the language's default; a language without forms ignores both.
pub(crate) fn texts_for(lang: &str, chosen: Option<&str>, instance: Option<&str>) -> &'static Texts {
    let catalogue = catalogues();
    let lang = catalogue.language(lang).unwrap_or("en");
    let form = catalogue.form(lang, chosen, instance);
    all()[&(lang, form)]
}

/// The language of the request: the most preferred of the languages that have texts in `Accept-Language`,
/// else English. The form of address is chosen by the caller (see [`texts_for`]).
pub(crate) fn language_of(headers: &HeaderMap) -> &'static str {
    let Some(accept) = headers
        .get(header::ACCEPT_LANGUAGE)
        .and_then(|value| value.to_str().ok())
    else {
        return "en";
    };
    let mut best: Option<(f32, &'static str)> = None;
    for item in accept.split(',') {
        let mut pieces = item.split(';');
        let tag = pieces.next().unwrap_or_default();
        let quality = pieces
            .find_map(|p| p.trim().strip_prefix("q="))
            .and_then(|q| q.trim().parse::<f32>().ok())
            .unwrap_or(1.0);
        let Some(lang) = catalogues().language(tag) else {
            continue;
        };
        if quality > 0.0 && best.is_none_or(|(q, _)| quality > q) {
            best = Some((quality, lang));
        }
    }
    best.map_or("en", |(_, lang)| lang)
}

/// The texts of a request: its language and the form of address of `chosen` / `instance`.
pub(crate) fn for_request(
    headers: &HeaderMap,
    chosen: Option<&str>,
    instance: Option<&str>,
) -> &'static Texts {
    texts_for(language_of(headers), chosen, instance)
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;

    fn lang(accept: &str) -> &'static str {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT_LANGUAGE, HeaderValue::from_str(accept).unwrap());
        for_request(&headers, None, None).lang
    }

    #[test]
    fn the_language_follows_accept_language() {
        assert_eq!(for_request(&HeaderMap::new(), None, None).lang, "en");
        assert_eq!(lang("de-DE,de;q=0.9,en;q=0.8"), "de");
        assert_eq!(lang("en-US,de;q=0.5"), "en");
        assert_eq!(lang("fr,de;q=0.7,en;q=0.3"), "de");
        assert_eq!(lang("fr"), "en");
        assert_eq!(lang("de;q=0,en;q=0.1"), "en");
    }

    #[test]
    fn the_catalogues_are_complete_and_every_text_is_there() {
        let problems = catalogues().problems("en");
        assert!(problems.is_empty(), "{problems:#?}");
        for (key, texts) in all() {
            // `build` leaves a missing key empty.
            let debug = format!("{texts:?}");
            assert!(!debug.contains(": \"\""), "{key:?} has an empty text: {debug}");
        }
    }

    #[test]
    fn the_form_of_address_is_the_users_choice_then_the_instances() {
        let text = |chosen, instance| texts_for("de", chosen, instance).signed_in_as;
        assert_eq!(text(None, None), "Sie sind angemeldet.");
        assert_eq!(text(None, Some("informal")), "Du bist angemeldet.");
        assert_eq!(text(Some("formal"), Some("informal")), "Sie sind angemeldet.");
        assert_eq!(text(Some("informal"), None), "Du bist angemeldet.");
        assert_eq!(text(Some("nonsense"), Some("informal")), "Du bist angemeldet.");
        // English has no forms.
        assert_eq!(
            texts_for("en", Some("informal"), None).signed_in_as,
            "You are signed in."
        );
    }

    #[test]
    fn the_informal_form_has_no_sie_and_the_formal_form_no_du() {
        for form in catalogues().forms("de") {
            let texts = catalogues().texts("de", Some(form));
            let found = cove_core::text::german_address_problems(
                form,
                texts.iter().map(|(k, v)| (k.as_str(), v.as_str())),
                &[],
            );
            assert!(found.is_empty(), "{form}: {found:#?}");
        }
    }
}
