//! The two cookies: the session and the CSRF seed of a visitor not signed in.

use std::time::Duration;

use http::{HeaderMap, HeaderValue, header};

/// Which cookies an instance uses (see the crate documentation).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CookieMode {
    /// `__Host-cove_session` and `__Host-cove_csrf`, with `Secure`: HTTPS, and plain HTTP on `localhost`
    /// and loopback addresses.
    Host,
    /// `cove_session` and `cove_csrf` without `Secure`: plain HTTP under any other name, where a browser
    /// would drop a `Secure` cookie.
    Insecure,
}

impl CookieMode {
    /// [`CookieMode::Host`] for `https://` base URLs and for `http://` ones on `localhost`, a
    /// `*.localhost` name, `127.0.0.0/8` or `[::1]`; [`CookieMode::Insecure`] for other `http://` ones.
    pub fn for_base_url(base_url: &str) -> Self {
        let lower = base_url.trim().to_ascii_lowercase();
        if lower.starts_with("https://") {
            return Self::Host;
        }
        let Some(rest) = lower.strip_prefix("http://") else {
            return Self::Host;
        };
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        let authority = authority.rsplit('@').next().unwrap_or_default();
        let host = if let Some(v6) = authority.strip_prefix('[') {
            v6.split(']').next().unwrap_or_default()
        } else {
            authority.split(':').next().unwrap_or_default()
        };
        let loopback = host == "localhost"
            || host.ends_with(".localhost")
            || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback());
        if loopback { Self::Host } else { Self::Insecure }
    }

    /// The name of the session cookie.
    pub fn session_cookie(self) -> &'static str {
        match self {
            Self::Host => "__Host-cove_session",
            Self::Insecure => "cove_session",
        }
    }

    /// The name of the CSRF seed cookie.
    pub fn seed_cookie(self) -> &'static str {
        match self {
            Self::Host => "__Host-cove_csrf",
            Self::Insecure => "cove_csrf",
        }
    }

    /// The name of the cookie that holds a pending second-factor sign-in (E04.8).
    pub fn second_factor_cookie(self) -> &'static str {
        match self {
            Self::Host => "__Host-cove_2fa",
            Self::Insecure => "cove_2fa",
        }
    }

    /// The name of the cookie that binds an external sign-in (E04.12) to the browser that started it.
    pub fn external_cookie(self) -> &'static str {
        match self {
            Self::Host => "__Host-cove_ext",
            Self::Insecure => "cove_ext",
        }
    }

    /// A `Set-Cookie` value. `max_age` `None` makes a cookie that ends with the browser session;
    /// `Some(ZERO)` deletes it.
    pub(crate) fn set_cookie(self, name: &str, value: &str, max_age: Option<Duration>) -> HeaderValue {
        let mut text = format!("{name}={value}; Path=/; HttpOnly; SameSite=Lax");
        if self == Self::Host {
            text.push_str("; Secure");
        }
        if let Some(age) = max_age {
            text.push_str(&format!("; Max-Age={}", age.as_secs()));
        }
        // Names are constants and values base64url, so the header value is always valid.
        HeaderValue::from_str(&text).unwrap_or_else(|_| HeaderValue::from_static(""))
    }

    /// A `Set-Cookie` value that deletes the cookie.
    pub(crate) fn delete_cookie(self, name: &str) -> HeaderValue {
        self.set_cookie(name, "", Some(Duration::ZERO))
    }
}

/// The value of the cookie `name` in the request's `Cookie` headers (the first one).
pub(crate) fn get<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|line| line.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value.trim_matches('"'))
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mode_follows_the_base_url() {
        for url in [
            "https://git.example.org",
            "HTTPS://git.example.org:8443/forge",
            "http://localhost:3000",
            "http://app.localhost",
            "http://127.0.0.1:4711",
            "http://127.1.2.3",
            "http://[::1]:8080",
        ] {
            assert_eq!(CookieMode::for_base_url(url), CookieMode::Host, "{url}");
        }
        for url in [
            "http://192.168.1.10:3000",
            "http://git.example.org",
            "http://[2001:db8::1]:3000",
            "http://localhost.example.org",
        ] {
            assert_eq!(CookieMode::for_base_url(url), CookieMode::Insecure, "{url}");
        }
    }

    #[test]
    fn set_and_read_cookies() {
        let set = CookieMode::Host.set_cookie("__Host-cove_session", "abc", Some(Duration::from_secs(60)));
        assert_eq!(
            set,
            "__Host-cove_session=abc; Path=/; HttpOnly; SameSite=Lax; Secure; Max-Age=60"
        );
        assert_eq!(
            CookieMode::Insecure.delete_cookie("cove_csrf"),
            "cove_csrf=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0"
        );
        let mut headers = HeaderMap::new();
        headers.append(header::COOKIE, HeaderValue::from_static("a=1; b=2"));
        headers.append(header::COOKIE, HeaderValue::from_static("c=\"3\"; empty="));
        assert_eq!(get(&headers, "b"), Some("2"));
        assert_eq!(get(&headers, "c"), Some("3"));
        assert_eq!(get(&headers, "empty"), None);
        assert_eq!(get(&headers, "d"), None);
    }
}
