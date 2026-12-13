//! The authorization server metadata (RFC 8414).

use serde_json::{Value, json};

use crate::actor::{Access, Scope, ScopeCategory};

use super::{AUTHORIZE_PATH, METADATA_PATH, REGISTER_PATH, REVOKE_PATH, TOKEN_PATH};

/// The issuer identifier: the instance's base URL without a trailing slash.
pub fn issuer(base_url: &str) -> String {
    base_url.trim_end_matches('/').to_owned()
}

/// The path of the metadata for this base URL: [`METADATA_PATH`], with the path of the issuer appended when
/// it has one (RFC 8414 section 3.1).
pub fn metadata_path(base_url: &str) -> String {
    let issuer = issuer(base_url);
    let path = url::Url::parse(&issuer)
        .map(|url| url.path().trim_end_matches('/').to_owned())
        .unwrap_or_default();
    format!("{METADATA_PATH}{path}")
}

/// The scope names clients may ask for: `all`, then `read:` and `write:` of every category.
pub fn supported_scopes() -> Vec<String> {
    let mut names = vec![Scope::All.to_string()];
    for category in ScopeCategory::ALL {
        for access in [Access::Read, Access::Write] {
            names.push(Scope::Category(access, category).to_string());
        }
    }
    names
}

/// The metadata document of the authorization server of an instance with this base URL.
pub fn authorization_server_metadata(base_url: &str) -> Value {
    let issuer = issuer(base_url);
    json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{issuer}{AUTHORIZE_PATH}"),
        "token_endpoint": format!("{issuer}{TOKEN_PATH}"),
        "revocation_endpoint": format!("{issuer}{REVOKE_PATH}"),
        "scopes_supported": supported_scopes(),
        "response_types_supported": ["code"],
        "response_modes_supported": ["query"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "token_endpoint_auth_methods_supported": ["none", "client_secret_basic", "client_secret_post"],
        "revocation_endpoint_auth_methods_supported": ["none", "client_secret_basic", "client_secret_post"],
        "code_challenge_methods_supported": ["S256"],
        "authorization_response_iss_parameter_supported": true,
    })
}

/// The metadata document of this instance's authorization server with what depends on its configuration:
/// the `registration_endpoint` (RFC 7591) while dynamic client registration is on, and
/// `client_id_metadata_document_supported` while the server can fetch client ID metadata documents.
pub fn authorization_server_metadata_for(ctx: &crate::Ctx) -> Value {
    let base_url = ctx.base_url();
    let mut metadata = authorization_server_metadata(&base_url);
    if super::registration_enabled(ctx) {
        metadata["registration_endpoint"] = json!(format!("{}{REGISTER_PATH}", issuer(&base_url)));
    }
    if super::metadata_documents_supported(ctx) {
        metadata["client_id_metadata_document_supported"] = json!(true);
    }
    metadata
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_metadata_names_the_endpoints_and_requires_s256() {
        let metadata = authorization_server_metadata("https://git.example.org/");
        assert_eq!(metadata["issuer"], "https://git.example.org");
        assert_eq!(
            metadata["token_endpoint"],
            "https://git.example.org/login/oauth/access_token"
        );
        assert_eq!(metadata["code_challenge_methods_supported"], json!(["S256"]));
        assert_eq!(
            metadata_path("https://git.example.org/"),
            "/.well-known/oauth-authorization-server"
        );
        assert_eq!(
            metadata_path("https://git.example.org/forge/"),
            "/.well-known/oauth-authorization-server/forge"
        );
    }
}
