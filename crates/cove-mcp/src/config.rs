//! The settings of the MCP server, filled by the wiring from the instance settings (`mcp.*`,
//! docs/config.md).

use std::time::Duration;

/// Settings of the MCP server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpConfig {
    /// The public URL of the instance. Its origin is always an allowed browser origin.
    pub base_url: String,
    /// More browser origins allowed to call the endpoint (`https://app.example.org`,
    /// `http://localhost:*`). Requests without an `Origin` header (every non-browser client) pass;
    /// requests from any other origin are refused with 403.
    pub allowed_origins: Vec<String>,
    /// The largest request body in bytes (413 above it).
    pub max_request_bytes: usize,
    /// The most sessions open at the same time; an `initialize` beyond it is answered with 503.
    pub max_sessions: usize,
    /// A session without any request for this long is closed.
    pub session_idle: Duration,
    /// The time limit of one tool call. It becomes the deadline of the services the tool calls.
    pub call_timeout: Duration,
}

impl McpConfig {
    /// 4 MiB per request.
    pub const DEFAULT_MAX_REQUEST_BYTES: usize = 4 * 1024 * 1024;
    /// 64 sessions.
    pub const DEFAULT_MAX_SESSIONS: usize = 64;
    /// 30 minutes.
    pub const DEFAULT_SESSION_IDLE: Duration = Duration::from_secs(30 * 60);
    /// 30 seconds.
    pub const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(30);

    /// The defaults for an instance at `base_url`.
    pub fn new(base_url: impl Into<String>) -> McpConfig {
        McpConfig {
            base_url: base_url.into(),
            allowed_origins: Vec::new(),
            max_request_bytes: Self::DEFAULT_MAX_REQUEST_BYTES,
            max_sessions: Self::DEFAULT_MAX_SESSIONS,
            session_idle: Self::DEFAULT_SESSION_IDLE,
            call_timeout: Self::DEFAULT_CALL_TIMEOUT,
        }
    }

    /// The allowed browser origins: the instance's own and the configured ones.
    pub(crate) fn origins(&self) -> Vec<String> {
        let mut origins = Vec::with_capacity(self.allowed_origins.len() + 1);
        if let Some(own) = origin_of(&self.base_url) {
            origins.push(own);
        }
        origins.extend(self.allowed_origins.iter().cloned());
        origins
    }
}

/// `scheme://host:port` of a URL, with the default port written out (the origin of the base URL).
fn origin_of(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() {
        return None;
    }
    let has_port = match authority.rfind(':') {
        Some(colon) => !authority[colon..].contains(']'),
        None => false,
    };
    if has_port {
        return Some(format!("{scheme}://{authority}"));
    }
    let port = match scheme {
        "https" => 443,
        "http" => 80,
        _ => return None,
    };
    Some(format!("{scheme}://{authority}:{port}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_own_origin_comes_first() {
        let mut config = McpConfig::new("https://git.example.org/forge/");
        config.allowed_origins = vec!["http://localhost:*".into()];
        assert_eq!(
            config.origins(),
            ["https://git.example.org:443", "http://localhost:*"]
        );
        assert_eq!(
            origin_of("http://127.0.0.1:3000"),
            Some("http://127.0.0.1:3000".into())
        );
        assert_eq!(origin_of("http://[::1]:8080/x"), Some("http://[::1]:8080".into()));
        assert_eq!(origin_of("http://[::1]"), Some("http://[::1]:80".into()));
        assert_eq!(origin_of("not a url"), None);
    }
}
