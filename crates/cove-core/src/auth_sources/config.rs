//! The typed settings of the authentication sources.
//!
//! A source's settings are a [`SourceConfig`]: one variant per kind, serialised as JSON into
//! `auth_sources.config` (with a `kind` tag). Secret members are listed by [`SourceKind::secret_fields`];
//! the services seal them before storing and leave them out of every view.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use crate::error::{Error, FieldError, codes};

/// The longest source name.
pub const NAME_MAX_LEN: usize = 64;
/// The most group mappings of a source.
pub const GROUP_MAPPINGS_MAX: usize = 200;

/// What kind of source it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    /// OpenID Connect and OAuth2 providers (E04.12).
    Oidc,
    /// LDAP and Active Directory (E04.13; not implemented yet).
    Ldap,
    /// Authenticating against an SMTP server (E04.16; not implemented yet).
    Smtp,
}

impl SourceKind {
    /// The stored and displayed form.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Oidc => "oidc",
            Self::Ldap => "ldap",
            Self::Smtp => "smtp",
        }
    }

    /// Parses the stored form.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "oidc" => Some(Self::Oidc),
            "ldap" => Some(Self::Ldap),
            "smtp" => Some(Self::Smtp),
            _ => None,
        }
    }

    /// Whether people type a login and a password that the source checks (LDAP, SMTP), as opposed to a
    /// redirect to the provider (OpenID Connect).
    pub fn is_password_based(self) -> bool {
        matches!(self, Self::Ldap | Self::Smtp)
    }

    /// The members of the kind's settings that are secrets: sealed in the database, never shown.
    pub fn secret_fields(self) -> &'static [&'static str] {
        match self {
            Self::Oidc => &["client_secret"],
            // E04.13: `bind_password`; E04.16: `password`. Add them here and they are sealed and hidden.
            Self::Ldap => &["bind_password"],
            Self::Smtp => &["password"],
        }
    }
}

/// The settings of a source, by kind.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
// The kinds will grow (LDAP, SMTP); a source is built once per request, so the size of the variant is no cost.
#[allow(clippy::large_enum_variant)]
pub enum SourceConfig {
    /// An OpenID Connect or OAuth2 provider.
    Oidc(OidcConfig),
    /// LDAP (E04.13 replaces [`LdapConfig`] by the real settings).
    Ldap(LdapConfig),
    /// SMTP (E04.16 replaces [`SmtpConfig`] by the real settings).
    Smtp(SmtpConfig),
}

/// Placeholder of E04.13: the LDAP settings go here.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LdapConfig {}

/// Placeholder of E04.16: the SMTP settings go here.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmtpConfig {}

impl SourceConfig {
    /// The kind.
    pub fn kind(&self) -> SourceKind {
        match self {
            Self::Oidc(_) => SourceKind::Oidc,
            Self::Ldap(_) => SourceKind::Ldap,
            Self::Smtp(_) => SourceKind::Smtp,
        }
    }

    /// Reads the settings of `kind` from a JSON object (the members of the kind's struct: what the
    /// interfaces collect). A missing or wrongly typed member is `Invalid` on that member.
    pub fn from_settings(kind: SourceKind, settings: serde_json::Map<String, Value>) -> Result<Self, Error> {
        let mut object = settings;
        object.insert("kind".to_owned(), Value::String(kind.as_str().to_owned()));
        serde_json::from_value(Value::Object(object)).map_err(|error| {
            let text = error.to_string();
            let field = if text.starts_with("unknown variant") {
                "provider".to_owned()
            } else {
                text.split('`')
                    .nth(1)
                    .filter(|name| name.chars().all(|c| c.is_ascii_lowercase() || c == '_'))
                    .unwrap_or("settings")
                    .to_owned()
            };
            let code = if text.starts_with("missing field") {
                codes::REQUIRED
            } else {
                codes::INVALID
            };
            Error::invalid(field, code)
        })
    }

    /// Checks the settings; all faults at once. `LDAP` and `SMTP` are refused until they exist.
    pub(crate) fn validate(&self) -> Result<(), Error> {
        let mut fields = Vec::new();
        match self {
            Self::Oidc(config) => config.validate(&mut fields),
            Self::Ldap(_) | Self::Smtp(_) => fields.push(FieldError::new("kind", codes::NOT_IMPLEMENTED)),
        }
        if fields.is_empty() {
            Ok(())
        } else {
            Err(Error::Invalid { fields })
        }
    }

    /// The policy of automatic registration and group mapping the kind carries, if it has one.
    pub fn sign_in_policy(&self) -> Option<&SignInPolicy> {
        match self {
            Self::Oidc(config) => Some(&config.policy),
            Self::Ldap(_) | Self::Smtp(_) => None,
        }
    }
}

/// The rules every source applies to the people who come through it. Kinds embed it with
/// `#[serde(flatten)]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignInPolicy {
    /// Create an account for a person who signs in for the first time, as far as the instance's
    /// registration policy (E04.6) allows it: `closed` forbids it, `approval` creates a disabled account
    /// that waits, `open` an active one; the allow-list of e-mail domains applies.
    #[serde(default = "yes")]
    pub auto_register: bool,
    /// Refuse an address the provider did not mark as verified (default on).
    #[serde(default = "yes")]
    pub require_verified_email: bool,
    /// Teams to put people in by their groups at the source (members of a mapped team whose group the
    /// source no longer reports are taken out).
    #[serde(default)]
    pub group_mappings: Vec<GroupMapping>,
    /// People in this group are site administrators; others lose the flag when they sign in (never the last
    /// administrator). Empty: the flag is left alone.
    #[serde(default)]
    pub admin_group: Option<String>,
    /// Only people in this group may sign in. Empty: everyone the source authenticates.
    #[serde(default)]
    pub required_group: Option<String>,
    /// Copy the picture the source reports into the account's avatar at each sign-in.
    #[serde(default)]
    pub sync_avatar: bool,
}

fn yes() -> bool {
    true
}

impl Default for SignInPolicy {
    fn default() -> Self {
        Self {
            auto_register: true,
            require_verified_email: true,
            group_mappings: Vec::new(),
            admin_group: None,
            required_group: None,
            sync_avatar: false,
        }
    }
}

/// A group at the source and the team of an organization it puts people in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupMapping {
    /// The group, as the source reports it.
    pub group: String,
    /// The organization.
    pub organization: String,
    /// The team of the organization.
    pub team: String,
}

/// Which provider the settings are for. Presets fill in endpoints and defaults.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    /// Any OpenID Connect provider with a discovery document at `issuer_url`.
    #[default]
    Generic,
    /// GitHub (plain OAuth2: the user API instead of an ID token).
    Github,
    /// GitLab (gitlab.com or `issuer_url`).
    Gitlab,
    /// Google.
    Google,
    /// Microsoft identity platform (`tenant`).
    Microsoft,
    /// Keycloak (`issuer_url` is the realm URL).
    Keycloak,
    /// Authentik (`issuer_url` is the application's issuer).
    Authentik,
    /// Plain OAuth2 with the three endpoints given by hand.
    Oauth2,
}

impl Provider {
    /// The stored and displayed form.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Generic => "generic",
            Self::Github => "github",
            Self::Gitlab => "gitlab",
            Self::Google => "google",
            Self::Microsoft => "microsoft",
            Self::Keycloak => "keycloak",
            Self::Authentik => "authentik",
            Self::Oauth2 => "oauth2",
        }
    }

    /// Parses the stored form.
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "generic" => Self::Generic,
            "github" => Self::Github,
            "gitlab" => Self::Gitlab,
            "google" => Self::Google,
            "microsoft" => Self::Microsoft,
            "keycloak" => Self::Keycloak,
            "authentik" => Self::Authentik,
            "oauth2" => Self::Oauth2,
            _ => return None,
        })
    }

    /// Whether the provider speaks OpenID Connect (discovery, ID token); GitHub and plain OAuth2 do not.
    pub fn is_openid(self) -> bool {
        !matches!(self, Self::Github | Self::Oauth2)
    }
}

/// The settings of an OpenID Connect or OAuth2 source.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct OidcConfig {
    /// The provider (default `generic`).
    #[serde(default)]
    pub provider: Provider,
    /// The issuer URL whose `/.well-known/openid-configuration` is fetched: required for `generic`,
    /// `keycloak` and `authentik`; optional for `gitlab` (default `https://gitlab.com`).
    #[serde(default)]
    pub issuer_url: Option<String>,
    /// The tenant of `microsoft` (a tenant id or domain; default `common`).
    #[serde(default)]
    pub tenant: Option<String>,
    /// The client id the provider gave this instance.
    pub client_id: String,
    /// The client secret. `None` on an update keeps the stored one; views never show it.
    #[serde(default)]
    pub client_secret: Option<String>,
    /// More scopes than the preset asks for (`openid profile email`, `read:user user:email` for GitHub).
    #[serde(default)]
    pub scopes: Vec<String>,
    /// Overrides the authorization endpoint (required for `oauth2`).
    #[serde(default)]
    pub authorization_endpoint: Option<String>,
    /// Overrides the token endpoint (required for `oauth2`).
    #[serde(default)]
    pub token_endpoint: Option<String>,
    /// Overrides the userinfo endpoint (required for `oauth2`; for `github` the user API).
    #[serde(default)]
    pub userinfo_endpoint: Option<String>,
    /// The claim with the stable subject for plain OAuth2 (`id` for GitHub, else `sub`).
    #[serde(default)]
    pub claim_subject: Option<String>,
    /// The claim for the user name (default `preferred_username`, `login` for GitHub).
    #[serde(default)]
    pub claim_username: Option<String>,
    /// The claim for the e-mail address (default `email`).
    #[serde(default)]
    pub claim_email: Option<String>,
    /// The claim for the full name (default `name`).
    #[serde(default)]
    pub claim_name: Option<String>,
    /// The claim for the picture URL (default `picture`, `avatar_url` for GitHub).
    #[serde(default)]
    pub claim_picture: Option<String>,
    /// The claim for the groups, a list of strings (default `groups`, `groups_direct` for GitLab).
    #[serde(default)]
    pub claim_groups: Option<String>,
    /// Registration, group mapping and the like.
    #[serde(flatten)]
    pub policy: SignInPolicy,
}

impl std::fmt::Debug for OidcConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OidcConfig")
            .field("provider", &self.provider)
            .field("issuer_url", &self.issuer_url)
            .field("client_id", &self.client_id)
            .field("client_secret", &self.client_secret.as_ref().map(|_| "***"))
            .finish_non_exhaustive()
    }
}

impl OidcConfig {
    /// Minimal settings for `provider` with a client.
    pub fn new(provider: Provider, client_id: impl Into<String>, client_secret: Option<String>) -> Self {
        Self {
            provider,
            issuer_url: None,
            tenant: None,
            client_id: client_id.into(),
            client_secret,
            scopes: Vec::new(),
            authorization_endpoint: None,
            token_endpoint: None,
            userinfo_endpoint: None,
            claim_subject: None,
            claim_username: None,
            claim_email: None,
            claim_name: None,
            claim_picture: None,
            claim_groups: None,
            policy: SignInPolicy::default(),
        }
    }

    fn validate(&self, fields: &mut Vec<FieldError>) {
        let mut bad = |field: &'static str, code: &'static str| fields.push(FieldError::new(field, code));
        if self.client_id.trim().is_empty() {
            bad("client_id", codes::REQUIRED);
        } else if self.client_id.len() > 512 {
            bad("client_id", codes::TOO_LONG);
        }
        let url_ok = |value: &Option<String>| value.as_deref().is_none_or(|v| http_url(v).is_some());
        if !url_ok(&self.issuer_url) {
            bad("issuer_url", codes::INVALID);
        }
        if !url_ok(&self.authorization_endpoint) {
            bad("authorization_endpoint", codes::INVALID);
        }
        if !url_ok(&self.token_endpoint) {
            bad("token_endpoint", codes::INVALID);
        }
        if !url_ok(&self.userinfo_endpoint) {
            bad("userinfo_endpoint", codes::INVALID);
        }
        let given = |value: &Option<String>| value.as_deref().is_some_and(|v| !v.trim().is_empty());
        match self.provider {
            Provider::Generic | Provider::Keycloak | Provider::Authentik if !given(&self.issuer_url) => {
                bad("issuer_url", codes::REQUIRED);
            }
            Provider::Oauth2 => {
                if !given(&self.authorization_endpoint) {
                    bad("authorization_endpoint", codes::REQUIRED);
                }
                if !given(&self.token_endpoint) {
                    bad("token_endpoint", codes::REQUIRED);
                }
                if !given(&self.userinfo_endpoint) {
                    bad("userinfo_endpoint", codes::REQUIRED);
                }
            }
            _ => {}
        }
        if self.scopes.len() > 50
            || self
                .scopes
                .iter()
                .any(|s| s.is_empty() || s.len() > 200 || s.contains(' '))
        {
            bad("scopes", codes::INVALID);
        }
        for claim in [
            &self.claim_subject,
            &self.claim_username,
            &self.claim_email,
            &self.claim_name,
            &self.claim_picture,
            &self.claim_groups,
        ] {
            if claim.as_deref().is_some_and(|c| c.len() > 100) {
                bad("claims", codes::TOO_LONG);
            }
        }
        if self.policy.group_mappings.len() > GROUP_MAPPINGS_MAX {
            bad("group_mappings", codes::TOO_LONG);
        } else if self.policy.group_mappings.iter().any(|m| {
            m.group.trim().is_empty() || m.organization.trim().is_empty() || m.team.trim().is_empty()
        }) {
            bad("group_mappings", codes::INVALID);
        }
    }
}

/// `value` as an `http` or `https` URL with a host, or `None`.
pub(crate) fn http_url(value: &str) -> Option<Url> {
    let url = Url::parse(value.trim()).ok()?;
    (matches!(url.scheme(), "http" | "https") && url.host_str().is_some()).then_some(url)
}

/// The names of the members of a stored JSON config that are secrets, from the config's `kind`.
pub(crate) fn secret_members(value: &Value) -> &'static [&'static str] {
    value
        .get("kind")
        .and_then(Value::as_str)
        .and_then(SourceKind::parse)
        .map(SourceKind::secret_fields)
        .unwrap_or(&[])
}

/// The preset's endpoints and defaults, resolved from the settings.
#[derive(Clone, Debug)]
pub(crate) struct Resolved {
    pub openid: bool,
    pub issuer: Option<String>,
    pub authorization_endpoint: Option<String>,
    pub token_endpoint: Option<String>,
    pub userinfo_endpoint: Option<String>,
    pub emails_endpoint: Option<String>,
    pub scopes: Vec<String>,
    pub claim_subject: String,
    pub claim_username: String,
    pub claim_email: String,
    pub claim_name: String,
    pub claim_picture: String,
    pub claim_groups: String,
    /// Microsoft's multi-tenant issuer contains `{tenantid}`.
    pub issuer_is_template: bool,
}

impl OidcConfig {
    /// Resolves presets and defaults.
    pub(crate) fn resolve(&self) -> Resolved {
        let trim = |v: &Option<String>| v.as_deref().map(|s| s.trim().trim_end_matches('/').to_owned());
        let mut scopes: Vec<String> = match self.provider {
            Provider::Github => vec!["read:user".into(), "user:email".into()],
            Provider::Oauth2 => Vec::new(),
            _ => vec!["openid".into(), "profile".into(), "email".into()],
        };
        for scope in &self.scopes {
            if !scopes.contains(scope) {
                scopes.push(scope.clone());
            }
        }
        let issuer = match self.provider {
            Provider::Google => Some("https://accounts.google.com".to_owned()),
            Provider::Gitlab => Some(trim(&self.issuer_url).unwrap_or_else(|| "https://gitlab.com".into())),
            Provider::Microsoft => {
                let tenant = self
                    .tenant
                    .as_deref()
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .unwrap_or("common");
                Some(format!("https://login.microsoftonline.com/{tenant}/v2.0"))
            }
            Provider::Generic | Provider::Keycloak | Provider::Authentik => trim(&self.issuer_url),
            Provider::Github | Provider::Oauth2 => None,
        };
        let github = self.provider == Provider::Github;
        let userinfo =
            trim(&self.userinfo_endpoint).or_else(|| github.then(|| "https://api.github.com/user".into()));
        Resolved {
            openid: self.provider.is_openid(),
            issuer_is_template: self.provider == Provider::Microsoft
                && matches!(
                    self.tenant.as_deref().map(str::trim),
                    None | Some("" | "common" | "organizations" | "consumers")
                ),
            issuer,
            authorization_endpoint: trim(&self.authorization_endpoint)
                .or_else(|| github.then(|| "https://github.com/login/oauth/authorize".into())),
            token_endpoint: trim(&self.token_endpoint)
                .or_else(|| github.then(|| "https://github.com/login/oauth/access_token".into())),
            emails_endpoint: github.then(|| format!("{}/emails", userinfo.clone().unwrap_or_default())),
            userinfo_endpoint: userinfo,
            scopes,
            claim_subject: self
                .claim_subject
                .clone()
                .unwrap_or_else(|| if github { "id" } else { "sub" }.into()),
            claim_username: self
                .claim_username
                .clone()
                .unwrap_or_else(|| if github { "login" } else { "preferred_username" }.into()),
            claim_email: self.claim_email.clone().unwrap_or_else(|| "email".into()),
            claim_name: self.claim_name.clone().unwrap_or_else(|| "name".into()),
            claim_picture: self
                .claim_picture
                .clone()
                .unwrap_or_else(|| if github { "avatar_url" } else { "picture" }.into()),
            claim_groups: self.claim_groups.clone().unwrap_or_else(|| {
                if self.provider == Provider::Gitlab {
                    "groups_direct"
                } else {
                    "groups"
                }
                .into()
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_resolve_their_endpoints() {
        let github = OidcConfig::new(Provider::Github, "id", None).resolve();
        assert!(!github.openid);
        assert_eq!(
            github.userinfo_endpoint.as_deref(),
            Some("https://api.github.com/user")
        );
        assert_eq!(
            github.emails_endpoint.as_deref(),
            Some("https://api.github.com/user/emails")
        );
        let ms = OidcConfig::new(Provider::Microsoft, "id", None).resolve();
        assert_eq!(
            ms.issuer.as_deref(),
            Some("https://login.microsoftonline.com/common/v2.0")
        );
        assert!(ms.issuer_is_template);
        let mut gitlab = OidcConfig::new(Provider::Gitlab, "id", None);
        assert_eq!(gitlab.resolve().issuer.as_deref(), Some("https://gitlab.com"));
        gitlab.issuer_url = Some("https://git.example.com/".into());
        assert_eq!(
            gitlab.resolve().issuer.as_deref(),
            Some("https://git.example.com")
        );
    }

    #[test]
    fn settings_are_validated() {
        let mut generic = OidcConfig::new(Provider::Generic, "id", None);
        let err = SourceConfig::Oidc(generic.clone()).validate().unwrap_err();
        assert!(matches!(err, Error::Invalid { ref fields } if fields[0].field == "issuer_url"));
        generic.issuer_url = Some("https://idp.example.com".into());
        SourceConfig::Oidc(generic.clone()).validate().unwrap();
        generic.issuer_url = Some("ftp://x".into());
        assert!(SourceConfig::Oidc(generic).validate().is_err());
        assert!(SourceConfig::Ldap(LdapConfig {}).validate().is_err());
    }
}
