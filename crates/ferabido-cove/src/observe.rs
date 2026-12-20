//! Health and metrics (E14.7): `/readyz`, the request counters and the Prometheus endpoint `/metrics`.
//!
//! - `/healthz` (in [`crate::http`]) says the process runs. `/readyz` says it can serve: the database
//!   answers and no shutdown has begun (`503` otherwise, so a load balancer stops sending requests while
//!   the instance drains).
//! - `/metrics` exists only with `metrics.enabled`. It answers a request that carries the bearer token of
//!   `metrics.token_file`; without a token file only a request from the machine itself (a loopback peer,
//!   and no `Forwarded` or `X-Forwarded-For` header, so a request that came through a reverse proxy on the
//!   same machine does not count). Anything else is `401`.
//! - What it reports: requests by status class and their total time, git library calls and the cache,
//!   database queries, background jobs by name and state, tool calls and their failures, repositories,
//!   users and sizes. Names start with `cove_`; the text format is Prometheus' 0.0.4.

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use axum::Router;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use cove_core::{Actor, Ctx};
use subtle::ConstantTimeEq;

/// Counters of the HTTP requests.
#[derive(Debug, Default)]
pub struct Requests {
    classes: [AtomicU64; 5],
    micros: AtomicU64,
    in_flight: AtomicU64,
}

/// Counts every request that passes through: by status class, with its time.
pub async fn count(State(counters): State<Arc<Requests>>, request: Request, next: Next) -> Response {
    let started = Instant::now();
    counters.in_flight.fetch_add(1, Ordering::Relaxed);
    let response = next.run(request).await;
    counters.in_flight.fetch_sub(1, Ordering::Relaxed);
    let class = usize::from(response.status().as_u16() / 100).clamp(1, 5) - 1;
    counters.classes[class].fetch_add(1, Ordering::Relaxed);
    counters.micros.fetch_add(
        u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
        Ordering::Relaxed,
    );
    response
}

/// What the endpoints need.
#[derive(Debug)]
pub struct Observe {
    ctx: Ctx,
    requests: Arc<Requests>,
    draining: Arc<AtomicBool>,
    metrics_enabled: bool,
    token: Option<String>,
}

impl Observe {
    /// The state of the endpoints. `token` is the content of `metrics.token_file`, trimmed.
    pub fn new(
        ctx: Ctx,
        requests: Arc<Requests>,
        draining: Arc<AtomicBool>,
        metrics_enabled: bool,
        token: Option<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            ctx,
            requests,
            draining,
            metrics_enabled,
            token: token.filter(|t| !t.is_empty()),
        })
    }
}

/// `/readyz`, and `/metrics` when enabled.
pub fn router(observe: Arc<Observe>) -> Router {
    let mut router = Router::new().route("/readyz", get(readyz));
    if observe.metrics_enabled {
        router = router.route("/metrics", get(metrics));
    }
    router.with_state(observe)
}

async fn readyz(State(observe): State<Arc<Observe>>) -> Response {
    let headers = [(header::CACHE_CONTROL, "no-store")];
    if observe.draining.load(Ordering::Relaxed) {
        return (StatusCode::SERVICE_UNAVAILABLE, headers, "shutting down\n").into_response();
    }
    match cove_core::system::ping(&observe.ctx).await {
        Ok(()) => (StatusCode::OK, headers, "ready\n").into_response(),
        Err(_) => (StatusCode::SERVICE_UNAVAILABLE, headers, "database unavailable\n").into_response(),
    }
}

/// Whether the request may read the metrics.
fn authorized(observe: &Observe, headers: &HeaderMap, peer: Option<std::net::IpAddr>) -> bool {
    match &observe.token {
        Some(token) => headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .is_some_and(|given| bool::from(given.trim().as_bytes().ct_eq(token.as_bytes()))),
        None => {
            let forwarded = headers.contains_key("x-forwarded-for") || headers.contains_key("forwarded");
            !forwarded && peer.is_some_and(|p| p.to_canonical().is_loopback())
        }
    }
}

async fn metrics(State(observe): State<Arc<Observe>>, request: Request) -> Response {
    // The address of the connection, before forwarded addresses are applied (the limits layer sets it).
    let peer = request
        .extensions()
        .get::<crate::reverse_proxy::SocketPeer>()
        .map(|p| p.0)
        .or_else(|| {
            request
                .extensions()
                .get::<ConnectInfo<SocketAddr>>()
                .map(|c| c.0.ip())
        });
    if !authorized(&observe, request.headers(), peer) {
        return (
            StatusCode::UNAUTHORIZED,
            [
                (header::WWW_AUTHENTICATE, "Bearer"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            "metrics need the bearer token\n",
        )
            .into_response();
    }
    match cove_core::system::metrics(&observe.ctx, &Actor::System).await {
        Ok(snapshot) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "text/plain; version=0.0.4; charset=utf-8"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            render(&observe.requests, &snapshot),
        )
            .into_response(),
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, "cannot read the metrics\n").into_response(),
    }
}

/// The exposition text.
pub fn render(requests: &Requests, m: &cove_core::system::Metrics) -> String {
    let mut out = String::new();
    macro_rules! metric {
        ($name:expr, $kind:expr, $help:expr) => {
            let _ = writeln!(
                out,
                "# HELP {} {}\n# TYPE {} {}",
                $name, $help, $name, $kind
            );
        };
    }
    metric!("cove_build_info", "gauge", "The version of the program.");
    let _ = writeln!(
        out,
        "cove_build_info{{version=\"{}\"}} 1",
        cove_core::system::VERSION
    );
    metric!("cove_uptime_seconds", "gauge", "Seconds since the start.");
    let _ = writeln!(out, "cove_uptime_seconds {}", m.uptime_secs);

    metric!(
        "cove_http_requests_total",
        "counter",
        "HTTP requests by status class."
    );
    for (i, class) in ["1xx", "2xx", "3xx", "4xx", "5xx"].iter().enumerate() {
        let _ = writeln!(
            out,
            "cove_http_requests_total{{class=\"{class}\"}} {}",
            requests.classes[i].load(Ordering::Relaxed)
        );
    }
    metric!(
        "cove_http_request_seconds_total",
        "counter",
        "Time spent answering HTTP requests (up to the end of the response head)."
    );
    let _ = writeln!(
        out,
        "cove_http_request_seconds_total {:.6}",
        requests.micros.load(Ordering::Relaxed) as f64 / 1e6
    );
    metric!(
        "cove_http_requests_in_flight",
        "gauge",
        "HTTP requests being answered now."
    );
    let _ = writeln!(
        out,
        "cove_http_requests_in_flight {}",
        requests.in_flight.load(Ordering::Relaxed)
    );

    metric!(
        "cove_git_calls_total",
        "counter",
        "Library calls started on the git executor."
    );
    let _ = writeln!(out, "cove_git_calls_total {}", m.git.calls);
    metric!("cove_git_calls_in_flight", "gauge", "Library calls running now.");
    let _ = writeln!(out, "cove_git_calls_in_flight {}", m.git.in_flight);
    metric!(
        "cove_git_permit_waits_total",
        "counter",
        "Calls that waited for a free slot."
    );
    let _ = writeln!(out, "cove_git_permit_waits_total {}", m.git.permit_waits);
    metric!(
        "cove_git_deadline_exceeded_total",
        "counter",
        "Calls that ran out of time."
    );
    let _ = writeln!(
        out,
        "cove_git_deadline_exceeded_total {}",
        m.git.deadline_exceeded
    );
    metric!(
        "cove_git_cache_lookups_total",
        "counter",
        "Lookups of open repository handles."
    );
    let _ = writeln!(
        out,
        "cove_git_cache_lookups_total{{result=\"hit\"}} {}",
        m.git.cache.hits
    );
    let _ = writeln!(
        out,
        "cove_git_cache_lookups_total{{result=\"miss\"}} {}",
        m.git.cache.misses
    );

    metric!("cove_db_queries_total", "counter", "Queries run on the database.");
    let _ = writeln!(out, "cove_db_queries_total {}", m.db_queries);
    metric!("cove_db_bytes", "gauge", "Size of the database.");
    let _ = writeln!(out, "cove_db_bytes {}", m.database_bytes);

    metric!("cove_jobs", "gauge", "Background jobs by name and state.");
    for job in &m.jobs {
        let _ = writeln!(
            out,
            "cove_jobs{{name=\"{}\",state=\"{}\"}} {}",
            escape(&job.name),
            job.state.as_str(),
            job.count
        );
    }

    metric!("cove_tool_calls_total", "counter", "MCP tool calls recorded.");
    let _ = writeln!(
        out,
        "cove_tool_calls_total{{outcome=\"ok\"}} {}",
        m.tool_calls.saturating_sub(m.tool_calls_failed)
    );
    let _ = writeln!(
        out,
        "cove_tool_calls_total{{outcome=\"error\"}} {}",
        m.tool_calls_failed
    );

    metric!("cove_repositories", "gauge", "Repositories.");
    let _ = writeln!(out, "cove_repositories {}", m.repositories);
    metric!("cove_users", "gauge", "User accounts.");
    let _ = writeln!(out, "cove_users {}", m.users);
    metric!(
        "cove_repository_bytes",
        "gauge",
        "Object storage of all repositories, as last measured."
    );
    let _ = writeln!(out, "cove_repository_bytes {}", m.repositories_bytes);
    out
}

fn escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}
