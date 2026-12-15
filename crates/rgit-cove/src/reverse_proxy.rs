//! Reverse-proxy authentication of the web interface (E04.14; docs/dev/reverse-proxy-auth.md).
//!
//! A request is believed only when the socket address of its connection ([`SocketPeer`], set by the limits
//! layer before forwarded addresses are applied) is in `auth.reverse_proxy.trusted_proxies`. That list is
//! separate from `http.trusted_proxies` on purpose: believing a client address and believing a sign-in are
//! different amounts of trust. `X-Forwarded-For` plays no part here.

use std::net::IpAddr;

use cove_auth_web::ReverseProxyAuth;
use cove_core::users::reverse_proxy::{ProxyIdentity, ProxyOptions};
use http::{HeaderName, HeaderValue};

use crate::config::ReverseProxySettings;
use crate::proxy::TrustedProxies;

/// The address the connection of a request came from (not a forwarded one), as a request extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SocketPeer(pub IpAddr);

/// [`ReverseProxyAuth`] from the settings.
#[derive(Debug)]
pub struct HeaderAuth {
    trusted: TrustedProxies,
    user: HeaderName,
    email: Option<HeaderName>,
    full_name: Option<HeaderName>,
    auto_create: bool,
}

impl HeaderAuth {
    /// The authenticator for enabled settings; `Ok(None)` while the method is switched off.
    pub fn from_settings(settings: &ReverseProxySettings) -> Result<Option<Self>, (&'static str, String)> {
        settings.validate()?;
        if !settings.enabled {
            return Ok(None);
        }
        let name = |value: &str| HeaderName::from_bytes(value.as_bytes()).ok();
        Ok(Some(Self {
            trusted: TrustedProxies::parse(&settings.trusted_proxies)
                .map_err(|message| ("auth.reverse_proxy.trusted_proxies", message))?,
            user: name(&settings.user_header)
                .ok_or(("auth.reverse_proxy.user_header", "not a header name".to_owned()))?,
            email: name(&settings.email_header),
            full_name: name(&settings.full_name_header),
            auto_create: settings.auto_create,
        }))
    }
}

fn text(value: &HeaderValue) -> Option<String> {
    let text = value.to_str().ok()?.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

impl ReverseProxyAuth for HeaderAuth {
    fn identify(&self, request: &http::request::Parts) -> Option<ProxyIdentity> {
        let value = request.headers.get(&self.user)?;
        let peer = request.extensions.get::<SocketPeer>().map(|peer| peer.0);
        if !peer.is_some_and(|peer| self.trusted.trusts(peer)) {
            // Never trusted: a client can send any header.
            tracing::debug!(
                header = %self.user,
                peer = ?peer,
                "the reverse-proxy user header of a request from an untrusted address is ignored"
            );
            return None;
        }
        let mut identity = ProxyIdentity::new(text(value)?);
        let read =
            |name: &Option<HeaderName>| name.as_ref().and_then(|n| request.headers.get(n)).and_then(text);
        if let Some(email) = read(&self.email) {
            identity = identity.email(email);
        }
        if let Some(full_name) = read(&self.full_name) {
            identity = identity.full_name(full_name);
        }
        Some(identity)
    }

    fn options(&self) -> ProxyOptions {
        ProxyOptions::new(self.auto_create)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auth(proxies: &[&str]) -> HeaderAuth {
        HeaderAuth::from_settings(&ReverseProxySettings {
            enabled: true,
            email_header: "X-Forwarded-Email".into(),
            full_name_header: "X-Forwarded-Name".into(),
            trusted_proxies: proxies.iter().map(|p| (*p).to_owned()).collect(),
            ..ReverseProxySettings::default()
        })
        .unwrap()
        .unwrap()
    }

    fn request(peer: Option<&str>, headers: &[(&str, &str)]) -> http::request::Parts {
        let mut builder = http::Request::builder().uri("/");
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let (mut parts, ()) = builder.body(()).unwrap().into_parts();
        if let Some(peer) = peer {
            parts.extensions.insert(SocketPeer(peer.parse().unwrap()));
        }
        parts
    }

    #[test]
    fn only_trusted_peers_are_believed() {
        let a = auth(&["10.0.0.0/8", "fd00::/8", "127.0.0.1"]);
        let user = [("x-forwarded-user", "alice")];
        assert_eq!(a.identify(&request(Some("203.0.113.9"), &user)), None);
        assert_eq!(a.identify(&request(None, &user)), None);
        assert_eq!(
            a.identify(&request(Some("10.1.2.3"), &user)),
            Some(ProxyIdentity::new("alice"))
        );
        assert_eq!(
            a.identify(&request(Some("fd12::7"), &user)),
            Some(ProxyIdentity::new("alice"))
        );
        // IPv4 peer shown as an IPv4-mapped IPv6 address.
        assert!(a.identify(&request(Some("::ffff:127.0.0.1"), &user)).is_some());
        assert_eq!(a.identify(&request(Some("fe80::1"), &user)), None);
        // Forwarded headers do not make a peer trusted.
        let forged = [("x-forwarded-user", "alice"), ("x-forwarded-for", "10.0.0.1")];
        assert_eq!(a.identify(&request(Some("203.0.113.9"), &forged)), None);
    }

    #[test]
    fn email_and_full_name_are_read_and_blank_values_are_not_a_user() {
        let a = auth(&["127.0.0.1"]);
        let full = [
            ("x-forwarded-user", " alice "),
            ("x-forwarded-email", "a@example.com"),
            ("x-forwarded-name", "Alice A."),
        ];
        assert_eq!(
            a.identify(&request(Some("127.0.0.1"), &full)),
            Some(
                ProxyIdentity::new("alice")
                    .email("a@example.com")
                    .full_name("Alice A.")
            )
        );
        assert_eq!(
            a.identify(&request(Some("127.0.0.1"), &[("x-forwarded-user", "  ")])),
            None
        );
        assert_eq!(a.identify(&request(Some("127.0.0.1"), &[])), None);
    }

    #[test]
    fn settings_are_validated() {
        let on = ReverseProxySettings {
            enabled: true,
            ..ReverseProxySettings::default()
        };
        assert!(on.validate().is_err(), "no trusted proxy");
        let mut bad = on.clone();
        bad.trusted_proxies = vec!["nonsense".into()];
        assert!(bad.validate().is_err());
        let mut bad = on.clone();
        bad.trusted_proxies = vec!["127.0.0.1".into()];
        bad.user_header = "not a header".into();
        assert!(bad.validate().is_err());
        assert!(
            ReverseProxySettings::default().validate().is_ok(),
            "off: nothing is checked"
        );
        assert!(
            HeaderAuth::from_settings(&ReverseProxySettings::default())
                .unwrap()
                .is_none()
        );
    }
}
