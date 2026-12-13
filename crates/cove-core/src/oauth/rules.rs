//! Forms and checks of OAuth values: names, redirect URIs, PKCE, scopes.

use base64ct::{Base64UrlUnpadded, Encoding};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use url::{Host, Url};

use super::oidc::IdentityScopes;
use crate::actor::{ScopeCategory, Scopes};
use crate::error::codes;

/// The longest application name, in characters.
pub const APPLICATION_NAME_MAX_LEN: usize = 100;
/// The longest redirect URI, in bytes.
pub const REDIRECT_URI_MAX_LEN: usize = 2048;
/// The most redirect URIs of one application.
pub const REDIRECT_URIS_MAX: usize = 10;
/// The longest `state` a request may carry, in bytes.
pub(crate) const STATE_MAX_LEN: usize = 2048;

/// Schemes a redirect URI may never use: they run code or read local files in the browser.
const FORBIDDEN_SCHEMES: &[&str] = &[
    "javascript",
    "data",
    "vbscript",
    "file",
    "about",
    "blob",
    "ftp",
    "ws",
    "wss",
];

pub(crate) fn check_name(name: &str) -> Result<(), &'static str> {
    if name.is_empty() {
        Err(codes::REQUIRED)
    } else if name.chars().count() > APPLICATION_NAME_MAX_LEN {
        Err(codes::TOO_LONG)
    } else if name.chars().any(char::is_control) {
        Err(codes::INVALID)
    } else {
        Ok(())
    }
}

/// A redirect URI an application may register: absolute, without fragment and credentials; `https`, `http`
/// to a loopback address (RFC 8252), or a private-use scheme of a native app (not one that runs code).
/// Compared exactly, so there are no wildcards.
pub(crate) fn check_redirect_uri(uri: &str) -> Result<(), &'static str> {
    if uri.is_empty() {
        return Err(codes::REQUIRED);
    }
    if uri.len() > REDIRECT_URI_MAX_LEN {
        return Err(codes::TOO_LONG);
    }
    if uri.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(codes::INVALID);
    }
    let url = Url::parse(uri).map_err(|_| codes::INVALID)?;
    if url.fragment().is_some() || !url.username().is_empty() || url.password().is_some() {
        return Err(codes::INVALID);
    }
    match url.scheme() {
        "https" if url.host().is_some() => Ok(()),
        "https" => Err(codes::INVALID),
        "http" if is_loopback(&url) => Ok(()),
        "http" => Err(codes::NOT_ALLOWED),
        scheme if FORBIDDEN_SCHEMES.contains(&scheme) => Err(codes::NOT_ALLOWED),
        _ => Ok(()),
    }
}

/// A redirect URI of a client that registers itself (RFC 7591): `https`, or `http` to a loopback address.
/// No private-use schemes: nobody vouches for who owns them.
pub(crate) fn check_dynamic_redirect_uri(uri: &str) -> Result<(), &'static str> {
    check_redirect_uri(uri)?;
    match Url::parse(uri).map_err(|_| codes::INVALID)?.scheme() {
        "https" | "http" => Ok(()),
        _ => Err(codes::NOT_ALLOWED),
    }
}

fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

fn is_loopback_literal(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    }
}

/// Whether the presented redirect URI is the registered one: exactly equal, except that for `http` to a
/// loopback IP literal (`127.0.0.1`, `[::1]`) the port may differ (RFC 8252 section 7.3, OAuth 2.1): a
/// native app takes a free port at run time.
pub(crate) fn redirect_matches(registered: &str, presented: &str) -> bool {
    if registered == presented {
        return true;
    }
    let (Ok(a), Ok(b)) = (Url::parse(registered), Url::parse(presented)) else {
        return false;
    };
    a.scheme() == "http"
        && b.scheme() == "http"
        && is_loopback_literal(&a)
        && is_loopback_literal(&b)
        && a.host() == b.host()
        && a.path() == b.path()
        && a.query() == b.query()
        && b.username().is_empty()
        && b.fragment().is_none()
}

/// What the consent page shows as the place the client goes to: the host (with port) of a web URI, the
/// scheme of an app URI.
pub(crate) fn redirect_label(uri: &str) -> String {
    match Url::parse(uri) {
        Ok(url) => match url.host_str() {
            Some(host) => match url.port() {
                Some(port) => format!("{host}:{port}"),
                None => host.to_owned(),
            },
            None => format!("{}:", url.scheme()),
        },
        Err(_) => String::new(),
    }
}

/// A PKCE challenge: the base64url form of a SHA-256, 43 characters.
pub(crate) fn valid_challenge(challenge: &str) -> bool {
    challenge.len() == 43
        && challenge
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A PKCE verifier (RFC 7636): 43 to 128 unreserved characters.
pub(crate) fn valid_verifier(verifier: &str) -> bool {
    (43..=128).contains(&verifier.len())
        && verifier
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
}

/// Whether `verifier` belongs to `challenge` (`S256`), in constant time.
pub(crate) fn verifier_matches(verifier: &str, challenge: &str) -> bool {
    let computed = Base64UrlUnpadded::encode_string(&Sha256::digest(verifier.as_bytes()));
    bool::from(computed.as_bytes().ct_eq(challenge.as_bytes()))
}

/// Parses the `scope` parameter of a request that may carry the identity scopes (`openid`, `profile`,
/// `email`, `groups`) next to the API scopes. Identity scopes alone are fine (the access token then opens
/// nothing but the userinfo endpoint); an empty parameter or an unknown name is not.
pub(crate) fn parse_scope_request(scope: &str) -> Result<(Scopes, IdentityScopes), ()> {
    let items: Vec<&str> = scope.split(' ').filter(|item| !item.is_empty()).collect();
    if items.is_empty() {
        return Err(());
    }
    let mut scopes = Scopes::NONE;
    let mut identity = IdentityScopes::NONE;
    for item in items {
        if identity.insert(item) {
            continue;
        }
        scopes.insert(item.parse::<crate::actor::Scope>().map_err(|_| ())?);
    }
    Ok((scopes, identity))
}

/// The scopes in the form of the `scope` parameter and response field (spaces).
pub(crate) fn scope_parameter(scopes: Scopes, identity: IdentityScopes) -> String {
    let api = scopes.to_string().replace(',', " ");
    let identity = identity.to_string();
    match (api.is_empty(), identity.is_empty()) {
        (_, true) => api,
        (true, false) => identity,
        (false, false) => format!("{api} {identity}"),
    }
}

/// Whether the scopes include the administration category (only administrators may grant it).
pub(crate) fn has_admin(scopes: Scopes) -> bool {
    scopes.allows(ScopeCategory::Admin, crate::actor::Access::Read)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirect_uris_are_checked() {
        for ok in [
            "https://client.example/cb",
            "https://client.example:8443/a/b?x=1",
            "http://127.0.0.1:8123/cb",
            "http://[::1]/cb",
            "http://localhost:3000/cb",
            "cursor://anysphere.cursor-mcp/oauth/callback",
            "com.example.app:/oauth2redirect",
        ] {
            assert_eq!(check_redirect_uri(ok), Ok(()), "{ok}");
        }
        for bad in [
            "",
            "http://client.example/cb",
            "https://client.example/cb#frag",
            "https://user:pw@client.example/cb",
            "javascript:alert(1)",
            "data:text/html,x",
            "file:///etc/passwd",
            "/relative",
            "client.example/cb",
            "https://client.example/a b",
        ] {
            assert!(check_redirect_uri(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn redirect_matching_is_exact_but_for_loopback_ports() {
        assert!(redirect_matches("https://a.example/cb", "https://a.example/cb"));
        for no in [
            "https://a.example/cb/",
            "https://a.example/cb?x=1",
            "https://a.example:444/cb",
            "https://A.example/cb",
            "https://a.example.evil.test/cb",
            "https://a.example/cb2",
        ] {
            assert!(!redirect_matches("https://a.example/cb", no), "{no}");
        }
        assert!(redirect_matches(
            "http://127.0.0.1/cb",
            "http://127.0.0.1:5555/cb"
        ));
        assert!(redirect_matches("http://[::1]:1/cb", "http://[::1]:2/cb"));
        assert!(!redirect_matches(
            "http://127.0.0.1/cb",
            "http://127.0.0.1:5555/other"
        ));
        assert!(!redirect_matches("http://127.0.0.1/cb", "http://[::1]/cb"));
        // `localhost` is a name, not a literal: exact only.
        assert!(!redirect_matches(
            "http://localhost/cb",
            "http://localhost:5555/cb"
        ));
        assert!(!redirect_matches("http://127.0.0.1/cb", "https://127.0.0.1/cb"));
    }

    #[test]
    fn pkce() {
        // The example of RFC 7636 appendix B.
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let challenge = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert!(valid_verifier(verifier) && valid_challenge(challenge));
        assert!(verifier_matches(verifier, challenge));
        assert!(!verifier_matches("x".repeat(43).as_str(), challenge));
        assert!(!valid_verifier("short"));
        assert!(!valid_verifier(&"a".repeat(129)));
        assert!(!valid_verifier(&format!("{}!", "a".repeat(43))));
        assert!(!valid_challenge("plain"));
    }

    #[test]
    fn identity_scopes_may_stand_alone_or_beside_api_scopes() {
        let (scopes, identity) = parse_scope_request("openid email read:user").unwrap();
        assert_eq!(scope_parameter(scopes, identity), "read:user openid email");
        let (scopes, identity) = parse_scope_request("openid").unwrap();
        assert!(scopes.is_empty());
        assert_eq!(scope_parameter(scopes, identity), "openid");
        assert!(parse_scope_request("").is_err());
        assert!(parse_scope_request("openid nonsense").is_err());
    }

    #[test]
    fn scope_parameters() {
        let (scopes, _) = parse_scope_request("read:repository write:issue").unwrap();
        assert_eq!(
            scope_parameter(scopes, IdentityScopes::NONE),
            "write:issue read:repository"
        );
        assert!(parse_scope_request("").is_err());
        assert!(parse_scope_request("read:nothing").is_err());
        assert!(parse_scope_request("read:repository,write:issue").is_err());
        assert_eq!(redirect_label("https://a.example:8443/x"), "a.example:8443");
        assert_eq!(redirect_label("cursor://x/y"), "x");
        assert_eq!(redirect_label("com.example.app:/cb"), "com.example.app:");
    }
}
