//! Rate limiting of the HTTP endpoints and the client address of every request (E20.1).
//!
//! One middleware ([`layer`]) runs outside everything else of the router:
//!
//! 1. It resolves the client address: the socket peer, or behind a trusted proxy
//!    (`http.trusted_proxies`, see [`crate::proxy`]) the address the proxy forwarded. The result replaces
//!    the `ConnectInfo` the server inserted, so every handler (the sign-in throttle, OAuth registration)
//!    sees the real client, and it is made available to the services for the audit log
//!    ([`cove_core::client::with_client_address`]).
//! 2. It classifies the request by its path ([`Class`]) and counts it against the class limit of the
//!    client address and, for a request with a bearer token to MCP, the API or git, against the limit of
//!    the token (a keyed hash of the value, never the value). A request over a limit is answered `429`
//!    with `Retry-After`; every limited response carries `RateLimit-Limit`, `RateLimit-Remaining` and
//!    `RateLimit-Reset` of the tighter of the two limits.
//!
//! Account limits (failed sign-ins with exponential backoff) live in `cove_core::sessions::throttle`;
//! they use the same address key.
//!
//! The counters of allowed and refused requests per class are read with [`RateLimits::stats`]; the first
//! refusal of a class and every hundredth after it is logged at `warn`.

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderName, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;
use cove_core::ratelimit::{Decision, Limiter, Quota, Stats, address_key};

use crate::config::RateLimitSettings;
use crate::proxy::TrustedProxies;

/// What a request is limited as. Paths are matched by prefix; anything else is not limited.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Class {
    /// Sign-in, sign-up, setup, consent and the authorization endpoint.
    Auth,
    /// The OAuth token, revocation, registration and user info endpoints.
    OAuth,
    /// The MCP endpoint.
    Mcp,
    /// The REST API.
    Api,
    /// Git over HTTP.
    Git,
}

impl Class {
    /// Every class.
    pub const ALL: [Class; 5] = [Class::Auth, Class::OAuth, Class::Mcp, Class::Api, Class::Git];

    /// The name in logs and counters.
    pub fn name(self) -> &'static str {
        match self {
            Class::Auth => "auth",
            Class::OAuth => "oauth",
            Class::Mcp => "mcp",
            Class::Api => "api",
            Class::Git => "git",
        }
    }

    fn index(self) -> usize {
        Self::ALL.iter().position(|c| *c == self).unwrap_or(0)
    }

    /// The class of a request path, if it is limited.
    pub fn of(path: &str) -> Option<Class> {
        let under =
            |prefix: &str| path == prefix || path.strip_prefix(prefix).is_some_and(|r| r.starts_with('/'));
        if under("/mcp") {
            Some(Class::Mcp)
        } else if under("/api/actions") || under("/api/actions_pipeline") {
            // The runner protocol (E22.1): runners poll every few seconds and prove themselves with their
            // secret, so the quota of the REST API is not theirs.
            None
        } else if under("/api") {
            Some(Class::Api)
        } else if path == cove_core::oauth::AUTHORIZE_PATH
            || matches!(
                path,
                "/user/login"
                    | "/user/logout"
                    | "/user/consent"
                    | "/user/sign_up"
                    | "/-/setup"
                    | "/forgot-password"
                    | "/reset-password"
                    | "/verify-email"
                    | "/unsubscribe"
            )
        {
            Some(Class::Auth)
        } else if under("/login/oauth") {
            Some(Class::OAuth)
        } else if path.ends_with(".git") || path.contains(".git/") {
            Some(Class::Git)
        } else {
            None
        }
    }

    fn bearer_limited(self) -> bool {
        matches!(self, Class::Mcp | Class::Api | Class::Git)
    }
}

/// The limiters of an instance.
#[derive(Debug)]
pub struct RateLimits {
    by_address: Vec<Limiter<IpAddr>>,
    by_token: Limiter<u64>,
    hasher: RandomState,
    logged: [std::sync::atomic::AtomicU64; 5],
}

impl RateLimits {
    /// Limiters with the quotas of the settings.
    pub fn new(settings: &RateLimitSettings) -> Self {
        let keys = usize::try_from(settings.max_keys).unwrap_or(usize::MAX);
        let quota = |per_minute: u32, burst: u32| Quota::per_minute(per_minute, burst);
        let by_address = Class::ALL
            .iter()
            .map(|class| {
                let (per_minute, burst) = match class {
                    Class::Auth => (settings.auth_per_minute, settings.auth_burst),
                    Class::OAuth => (settings.oauth_per_minute, settings.oauth_burst),
                    Class::Mcp => (settings.mcp_per_minute, settings.mcp_burst),
                    Class::Api => (settings.api_per_minute, settings.api_burst),
                    Class::Git => (settings.git_per_minute, settings.git_burst),
                };
                Limiter::new(quota(per_minute, burst), keys)
            })
            .collect();
        Self {
            by_address,
            by_token: Limiter::new(quota(settings.token_per_minute, settings.token_burst), keys),
            hasher: RandomState::new(),
            logged: Default::default(),
        }
    }

    /// Allowed and refused requests of a class, counted per client address.
    pub fn stats(&self, class: Class) -> Stats {
        self.by_address[class.index()].stats()
    }

    /// Allowed and refused requests counted per token (MCP, API and git together).
    pub fn token_stats(&self) -> Stats {
        self.by_token.stats()
    }

    fn token_key(&self, bearer: &str) -> u64 {
        self.hasher.hash_one(bearer)
    }

    /// Counts a request; the tighter decision of the address and the token.
    fn check(&self, class: Class, address: Option<IpAddr>, bearer: Option<&str>, now_ms: i64) -> Decision {
        let mut worst: Option<Decision> = None;
        let mut keep = |d: Decision| {
            worst = Some(match worst {
                None => d,
                Some(w) if !w.allowed => w,
                Some(_) if !d.allowed => d,
                Some(w) if d.remaining < w.remaining => d,
                Some(w) => w,
            });
        };
        if let Some(address) = address {
            keep(self.by_address[class.index()].check(&address_key(address), now_ms));
        }
        if class.bearer_limited()
            && let Some(bearer) = bearer
        {
            keep(self.by_token.check(&self.token_key(bearer), now_ms));
        }
        worst.unwrap_or(Decision {
            allowed: true,
            limit: 0,
            remaining: 0,
            reset: std::time::Duration::ZERO,
            retry_after: std::time::Duration::ZERO,
        })
    }
}

/// What the middleware needs; build it once at start.
#[derive(Debug)]
pub struct Guard {
    proxies: TrustedProxies,
    limits: Option<RateLimits>,
}

impl Guard {
    /// A guard for these settings; `proxies` is the parsed `http.trusted_proxies`.
    pub fn new(proxies: TrustedProxies, settings: &RateLimitSettings) -> Self {
        Self {
            proxies,
            limits: settings.enabled.then(|| RateLimits::new(settings)),
        }
    }

    /// The limiters, unless rate limiting is switched off.
    pub fn limits(&self) -> Option<&RateLimits> {
        self.limits.as_ref()
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn bearer(request: &Request) -> Option<&str> {
    let value = request.headers().get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    (scheme.eq_ignore_ascii_case("bearer") && !token.trim().is_empty()).then(|| token.trim())
}

/// The middleware: client address, then the rate limit. Add it with
/// `axum::middleware::from_fn_with_state(Arc<Guard>, limits::layer)` as the outermost layer.
pub async fn layer(State(guard): State<Arc<Guard>>, mut request: Request, next: Next) -> Response {
    let peer = request.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
    let client = peer.map(|peer| guard.proxies.client(peer.ip(), request.headers()));
    if let Some(peer) = peer {
        // The address the connection came from, for what must not trust forwarded addresses
        // (reverse-proxy authentication).
        request
            .extensions_mut()
            .insert(crate::reverse_proxy::SocketPeer(peer.ip()));
    }
    if let (Some(peer), Some(client)) = (peer, client) {
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(client, peer.port())));
    }
    let mut headers: Option<Decision> = None;
    if let (Some(limits), Some(class)) = (guard.limits.as_ref(), Class::of(request.uri().path())) {
        let decision = limits.check(class, client, bearer(&request), now_ms());
        if !decision.allowed {
            limits.report(class);
            let mut response = too_many_requests(&decision);
            decision_headers(&mut response, &decision);
            return response;
        }
        headers = Some(decision);
    }
    let mut response = cove_core::client::with_client_address(client, next.run(request)).await;
    if let Some(decision) = headers.filter(|d| d.limit > 0) {
        decision_headers(&mut response, &decision);
    }
    response
}

fn too_many_requests(decision: &Decision) -> Response {
    let mut response = Response::new(Body::from("too many requests\n"));
    *response.status_mut() = StatusCode::TOO_MANY_REQUESTS;
    let h = response.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    let seconds = decision.retry_after.as_secs() + u64::from(decision.retry_after.subsec_nanos() > 0);
    if let Ok(value) = HeaderValue::from_str(&seconds.max(1).to_string()) {
        h.insert(header::RETRY_AFTER, value);
    }
    response
}

/// `RateLimit-Limit`, `-Remaining` and `-Reset` (IETF draft "RateLimit header fields for HTTP").
fn decision_headers(response: &mut Response, decision: &Decision) {
    let h = response.headers_mut();
    let reset = decision.reset.as_secs() + u64::from(decision.reset.subsec_nanos() > 0);
    for (name, value) in [
        ("ratelimit-limit", u64::from(decision.limit)),
        ("ratelimit-remaining", u64::from(decision.remaining)),
        ("ratelimit-reset", reset),
    ] {
        if let Ok(value) = HeaderValue::from_str(&value.to_string()) {
            h.insert(HeaderName::from_static(name), value);
        }
    }
}

impl RateLimits {
    /// Logs a refusal: the first of a class and every hundredth after it.
    fn report(&self, class: Class) {
        let n = self.logged[class.index()].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if n.is_multiple_of(100) {
            tracing::warn!(class = class.name(), refused_before = n, "rate limit reached");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_have_their_class() {
        for (path, class) in [
            ("/mcp", Some(Class::Mcp)),
            ("/mcp/x", Some(Class::Mcp)),
            ("/mcpx", None),
            ("/api/v1/repos", Some(Class::Api)),
            ("/api/actions/runner.v1.RunnerService/FetchTask", None),
            ("/user/login", Some(Class::Auth)),
            ("/user/sign_up", Some(Class::Auth)),
            ("/-/setup", Some(Class::Auth)),
            ("/login/oauth/authorize", Some(Class::Auth)),
            ("/login/oauth/access_token", Some(Class::OAuth)),
            ("/login/oauth/register", Some(Class::OAuth)),
            ("/alice/repo.git/info/refs", Some(Class::Git)),
            ("/", None),
            ("/assets/app.js", None),
            ("/.well-known/oauth-authorization-server", None),
        ] {
            assert_eq!(Class::of(path), class, "{path}");
        }
    }

    #[test]
    fn address_and_token_limits_apply_and_the_tighter_one_is_reported() {
        let settings = RateLimitSettings {
            mcp_per_minute: 600,
            mcp_burst: 5,
            token_per_minute: 600,
            token_burst: 2,
            ..RateLimitSettings::default()
        };
        let limits = RateLimits::new(&settings);
        let ip: IpAddr = "192.0.2.1".parse().unwrap();
        let d = limits.check(Class::Mcp, Some(ip), Some("t1"), 0);
        assert!(d.allowed);
        assert_eq!((d.limit, d.remaining), (2, 1));
        assert!(limits.check(Class::Mcp, Some(ip), Some("t1"), 0).allowed);
        assert!(
            !limits.check(Class::Mcp, Some(ip), Some("t1"), 0).allowed,
            "token used up"
        );
        // Another token from the same address is fine, the address has room.
        assert!(limits.check(Class::Mcp, Some(ip), Some("t2"), 0).allowed);
        // Without a token only the address counts; auth has no token limit at all.
        assert!(limits.check(Class::Auth, Some(ip), Some("t1"), 0).allowed);
    }
}
