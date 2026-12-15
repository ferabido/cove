//! The texts of the built-in pages, in English and German, chosen by `Accept-Language`.

use http::{HeaderMap, header};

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
    scope_openid: "Sign you in and identify you",
    scope_profile: "Read your name, user name and picture",
    scope_email: "Read your email address",
    scope_groups: "Read your organizations and teams",
    consent_repositories: "Only these repositories",
    consent_all_repositories: "All repositories you can access",
    approve_button: "Approve",
    deny_button: "Deny",
    approved: "Access was granted. You can close this page.",
    denied: "Access was denied. You can close this page.",
    consent_redirect: "After your decision your browser is sent to:",
    authorize_invalid_title: "Invalid request",
    authorize_invalid_text: "The application's request is invalid: its client or redirect address is not known here. Nothing was sent to the application.",
    not_found_title: "Not found",
    not_found_text: "This request does not exist or has expired.",
    second_factor_title: "Two-factor authentication",
    second_factor_intro: "Enter the code of your authenticator app, or one of your recovery codes.",
    code_label: "Code",
    code_hint: "Six digits from the app, or a recovery code like abcde-fghij.",
    verify_button: "Verify",
    wrong_code: "The code is wrong or was used already.",
    second_factor_expired: "The sign-in took too long or failed too often. Sign in again.",
    use_security_key: "Use a passkey or security key",
    passkey_button: "Use a passkey",
    webauthn_failed: "The passkey or security key could not be used.",
    webauthn_refused: "The passkey or security key was not accepted.",
    or_text: "or",
    enrolment_required: "This instance requires two-factor authentication. Set it up to continue.",
    sign_in_with: "Sign in with",
    administrator_sign_in: "Sign in with a password (administrators)",
    local_passwords_off: "Passwords are switched off on this instance. Sign in with one of the services above or with a passkey.",
    external_title: "Sign-in through another service",
    external_failed: "Signing in through the other service failed. Go back to the sign-in page and try again.",
    external_unavailable: "The other service could not be reached. Try again later.",
    external_registration_closed: "This instance does not create accounts for first sign-ins through this service. Ask an administrator.",
    external_email_unverified: "The other service gave no verified e-mail address, which the account needs.",
    external_email_taken: "An account with this e-mail address exists but is not linked to the service. Sign in the usual way and link it in your settings.",
    external_group_required: "Your account at the other service is not in the group that may sign in here.",
    external_awaiting_approval: "Your account is created. An administrator has to approve it before you can sign in.",
    external_identity_taken: "This account of the other service is linked to another account here.",
    external_identity_exists: "Your account is linked to this service already.",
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
    scope_openid: "Sie anmelden und identifizieren",
    scope_profile: "Ihren Namen, Benutzernamen und Ihr Bild lesen",
    scope_email: "Ihre E-Mail-Adresse lesen",
    scope_groups: "Ihre Organisationen und Teams lesen",
    consent_repositories: "Nur diese Repositorys",
    consent_all_repositories: "Alle Repositorys, auf die Sie zugreifen können",
    approve_button: "Erlauben",
    deny_button: "Ablehnen",
    approved: "Der Zugriff wurde erlaubt. Sie können diese Seite schließen.",
    denied: "Der Zugriff wurde abgelehnt. Sie können diese Seite schließen.",
    consent_redirect: "Nach Ihrer Entscheidung wird Ihr Browser weitergeleitet an:",
    authorize_invalid_title: "Ungültige Anfrage",
    authorize_invalid_text: "Die Anfrage der Anwendung ist ungültig: Ihr Client oder die Weiterleitungsadresse ist hier nicht bekannt. Es wurde nichts an die Anwendung gesendet.",
    not_found_title: "Nicht gefunden",
    not_found_text: "Diese Anfrage gibt es nicht oder sie ist abgelaufen.",
    second_factor_title: "Zwei-Faktor-Authentifizierung",
    second_factor_intro: "Geben Sie den Code Ihrer Authenticator-App oder einen Ihrer Wiederherstellungscodes ein.",
    code_label: "Code",
    code_hint: "Sechs Ziffern aus der App oder ein Wiederherstellungscode wie abcde-fghij.",
    verify_button: "Bestätigen",
    wrong_code: "Der Code ist falsch oder wurde schon verwendet.",
    second_factor_expired: "Die Anmeldung hat zu lange gedauert oder ist zu oft fehlgeschlagen. Bitte erneut anmelden.",
    use_security_key: "Passkey oder Sicherheitsschlüssel verwenden",
    passkey_button: "Passkey verwenden",
    webauthn_failed: "Der Passkey oder Sicherheitsschlüssel konnte nicht verwendet werden.",
    webauthn_refused: "Der Passkey oder Sicherheitsschlüssel wurde nicht akzeptiert.",
    or_text: "oder",
    enrolment_required: "Diese Instanz verlangt eine Zwei-Faktor-Authentifizierung. Richten Sie sie ein, um fortzufahren.",
    sign_in_with: "Anmelden mit",
    administrator_sign_in: "Mit Passwort anmelden (Administratoren)",
    local_passwords_off: "Passwörter sind auf dieser Instanz abgeschaltet. Melden Sie sich mit einem der Dienste oben oder mit einem Passkey an.",
    external_title: "Anmeldung über einen anderen Dienst",
    external_failed: "Die Anmeldung über den anderen Dienst ist fehlgeschlagen. Gehen Sie zurück zur Anmeldeseite und versuchen Sie es erneut.",
    external_unavailable: "Der andere Dienst ist nicht erreichbar. Versuchen Sie es später erneut.",
    external_registration_closed: "Diese Instanz legt bei der ersten Anmeldung über diesen Dienst kein Konto an. Fragen Sie einen Administrator.",
    external_email_unverified: "Der andere Dienst hat keine bestätigte E-Mail-Adresse geliefert, die das Konto braucht.",
    external_email_taken: "Es gibt ein Konto mit dieser E-Mail-Adresse, das nicht mit dem Dienst verknüpft ist. Melden Sie sich wie gewohnt an und verknüpfen Sie es in Ihren Einstellungen.",
    external_group_required: "Ihr Konto beim anderen Dienst gehört nicht zur Gruppe, die sich hier anmelden darf.",
    external_awaiting_approval: "Ihr Konto ist angelegt. Ein Administrator muss es freigeben, bevor Sie sich anmelden können.",
    external_identity_taken: "Dieses Konto des anderen Dienstes ist hier mit einem anderen Konto verknüpft.",
    external_identity_exists: "Ihr Konto ist mit diesem Dienst schon verknüpft.",
};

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
