//! The texts of the built-in pages, in English and German, chosen by `Accept-Language`.

use http::{HeaderMap, header};

/// The texts of one language.
#[derive(Debug)]
pub(crate) struct Texts {
    pub(crate) lang: &'static str,
    pub(crate) sign_in_title: &'static str,
    pub(crate) login_label: &'static str,
    pub(crate) password_label: &'static str,
    pub(crate) sign_in_button: &'static str,
    pub(crate) wrong_credentials: &'static str,
    pub(crate) account_disabled: &'static str,
    pub(crate) too_many_attempts: &'static str,
    pub(crate) failed: &'static str,
    pub(crate) signed_in_as: &'static str,
    pub(crate) sign_out_button: &'static str,
    pub(crate) csrf_title: &'static str,
    pub(crate) csrf_text: &'static str,
    pub(crate) consent_title: &'static str,
    pub(crate) consent_intro: &'static str,
    pub(crate) consent_scopes: &'static str,
    pub(crate) consent_repositories: &'static str,
    pub(crate) consent_all_repositories: &'static str,
    pub(crate) approve_button: &'static str,
    pub(crate) deny_button: &'static str,
    pub(crate) approved: &'static str,
    pub(crate) denied: &'static str,
    pub(crate) not_found_title: &'static str,
    pub(crate) not_found_text: &'static str,
}

pub(crate) const EN: Texts = Texts {
    lang: "en",
    sign_in_title: "Sign in",
    login_label: "User name or e-mail address",
    password_label: "Password",
    sign_in_button: "Sign in",
    wrong_credentials: "The user name or the password is wrong.",
    account_disabled: "This account is disabled.",
    too_many_attempts: "Too many failed attempts. Try again in a few minutes.",
    failed: "Signing in failed. Try again later.",
    signed_in_as: "You are signed in.",
    sign_out_button: "Sign out",
    csrf_title: "Form expired",
    csrf_text: "The form could not be accepted. Go back, reload the page and try again.",
    consent_title: "Authorize access",
    consent_intro: "wants to access your account.",
    consent_scopes: "Permissions",
    consent_repositories: "Only these repositories",
    consent_all_repositories: "All repositories you can access",
    approve_button: "Approve",
    deny_button: "Deny",
    approved: "Access was granted. You can close this page.",
    denied: "Access was denied. You can close this page.",
    not_found_title: "Not found",
    not_found_text: "This request does not exist or has expired.",
};

pub(crate) const DE: Texts = Texts {
    lang: "de",
    sign_in_title: "Anmelden",
    login_label: "Benutzername oder E-Mail-Adresse",
    password_label: "Passwort",
    sign_in_button: "Anmelden",
    wrong_credentials: "Benutzername oder Passwort ist falsch.",
    account_disabled: "Dieses Konto ist deaktiviert.",
    too_many_attempts: "Zu viele Fehlversuche. Bitte in einigen Minuten erneut versuchen.",
    failed: "Die Anmeldung ist fehlgeschlagen. Bitte später erneut versuchen.",
    signed_in_as: "Sie sind angemeldet.",
    sign_out_button: "Abmelden",
    csrf_title: "Formular abgelaufen",
    csrf_text: "Das Formular konnte nicht angenommen werden. Bitte zurückgehen, die Seite neu laden und erneut versuchen.",
    consent_title: "Zugriff erlauben",
    consent_intro: "möchte auf Ihr Konto zugreifen.",
    consent_scopes: "Berechtigungen",
    consent_repositories: "Nur diese Repositorys",
    consent_all_repositories: "Alle Repositorys, auf die Sie zugreifen können",
    approve_button: "Erlauben",
    deny_button: "Ablehnen",
    approved: "Der Zugriff wurde erlaubt. Sie können diese Seite schließen.",
    denied: "Der Zugriff wurde abgelehnt. Sie können diese Seite schließen.",
    not_found_title: "Nicht gefunden",
    not_found_text: "Diese Anfrage gibt es nicht oder sie ist abgelaufen.",
};

/// German when the most preferred of English and German in `Accept-Language` is German, else English.
pub(crate) fn for_request(headers: &HeaderMap) -> &'static Texts {
    let Some(accept) = headers
        .get(header::ACCEPT_LANGUAGE)
        .and_then(|value| value.to_str().ok())
    else {
        return &EN;
    };
    let mut best: Option<(f32, &'static Texts)> = None;
    for item in accept.split(',') {
        let mut pieces = item.split(';');
        let tag = pieces.next().unwrap_or_default().trim().to_ascii_lowercase();
        let quality = pieces
            .find_map(|p| p.trim().strip_prefix("q="))
            .and_then(|q| q.trim().parse::<f32>().ok())
            .unwrap_or(1.0);
        let primary = tag.split('-').next().unwrap_or_default();
        let texts = match primary {
            "de" => &DE,
            "en" => &EN,
            _ => continue,
        };
        if quality > 0.0 && best.is_none_or(|(q, _)| quality > q) {
            best = Some((quality, texts));
        }
    }
    best.map_or(&EN, |(_, texts)| texts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;

    fn lang(accept: &str) -> &'static str {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT_LANGUAGE, HeaderValue::from_str(accept).unwrap());
        for_request(&headers).lang
    }

    #[test]
    fn the_language_follows_accept_language() {
        assert_eq!(for_request(&HeaderMap::new()).lang, "en");
        assert_eq!(lang("de-DE,de;q=0.9,en;q=0.8"), "de");
        assert_eq!(lang("en-US,de;q=0.5"), "en");
        assert_eq!(lang("fr,de;q=0.7,en;q=0.3"), "de");
        assert_eq!(lang("fr"), "en");
        assert_eq!(lang("de;q=0,en;q=0.1"), "en");
    }
}
