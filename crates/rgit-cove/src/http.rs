//! The HTTP server core (E01.9): axum on tokio, middleware, `/healthz` and graceful shutdown.
//!
//! Later milestones build their routes (MCP, web, REST, git smart HTTP) and pass them to [`router`], which
//! adds `/healthz` and the middleware stack. [`Server::bind`] binds first (so tests can use port 0) and
//! [`Server::serve`] runs until the shutdown future completes, then drains requests in flight for at most
//! `shutdown_grace_secs`.
//!
//! Every request carries the client's address as `axum::extract::ConnectInfo<SocketAddr>`.
//!
//! Protocols: HTTP/1.1 and HTTP/2 over cleartext (prior knowledge) on the same port.
//! Middleware, outermost first: request id (`x-request-id`, generated when absent, echoed in the response),
//! trace span with the request id, client address and rate limits ([`crate::limits`], when a guard is
//! given), compression (zstd, br, gzip), panic to 500, request timeout (503).

use crate::config::HttpSettings;
use axum::extract::ConnectInfo;
use axum::{
    Router,
    http::{HeaderName, HeaderValue, Request, StatusCode, header},
    routing::get,
};
use hyper_util::{
    rt::{TokioExecutor, TokioIo},
    server::{conn::auto, graceful::GracefulShutdown},
    service::TowerToHyperService,
};
use std::{future::Future, io, net::SocketAddr, time::Duration};
use tokio::{net::TcpListener, task::JoinSet};
use tower::{ServiceBuilder, ServiceExt};
use tower_http::{
    catch_panic::CatchPanicLayer,
    compression::{CompressionLayer, DefaultPredicate, Predicate, predicate::NotForContentType},
    request_id::{MakeRequestId, PropagateRequestIdLayer, RequestId, SetRequestIdLayer},
    trace::TraceLayer,
};

/// Name of the request id header.
pub const REQUEST_ID_HEADER: HeaderName = HeaderName::from_static("x-request-id");

/// Generates 128-bit random hex request ids.
#[derive(Clone, Copy, Debug, Default)]
struct RandomRequestId;

impl MakeRequestId for RandomRequestId {
    fn make_request_id<B>(&mut self, _request: &Request<B>) -> Option<RequestId> {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).ok()?;
        let mut id = String::with_capacity(32);
        for b in bytes {
            id.push_str(&format!("{b:02x}"));
        }
        HeaderValue::from_str(&id).ok().map(RequestId::new)
    }
}

/// Adds `/healthz` and the middleware stack to the routes of the application.
///
/// The request timeout comes from `settings.request_timeout_secs` and is answered with 503.
pub fn router(app_routes: Router, settings: &HttpSettings) -> Router {
    router_with(app_routes, settings, None)
}

/// Like [`router`], with the guard (client address and rate limits, [`crate::limits`]).
pub fn router_with(
    app_routes: Router,
    settings: &HttpSettings,
    guard: Option<std::sync::Arc<crate::limits::Guard>>,
) -> Router {
    router_secured(app_routes, settings, guard, None)
}

/// Like [`router_with`], with the security headers and the user content host ([`crate::headers`]).
pub fn router_secured(
    app_routes: Router,
    settings: &HttpSettings,
    guard: Option<std::sync::Arc<crate::limits::Guard>>,
    security: Option<std::sync::Arc<crate::headers::SecurityHeaders>>,
) -> Router {
    let health = Router::new().route("/healthz", get(healthz));
    let timeout = Duration::from_secs(settings.request_timeout_secs);
    let mut routes = app_routes.merge(health);
    if let Some(guard) = guard {
        // Innermost, so the response of a refusal still gets the request id and the compression.
        routes = routes.layer(axum::middleware::from_fn_with_state(guard, crate::limits::layer));
    }
    if let Some(security) = security {
        // Outside the guard: a refusal (429) carries the headers too.
        routes = routes.layer(axum::middleware::from_fn_with_state(
            security,
            crate::headers::layer,
        ));
    }
    routes.layer(
        ServiceBuilder::new()
            .layer(SetRequestIdLayer::new(REQUEST_ID_HEADER, RandomRequestId))
            .layer(TraceLayer::new_for_http().make_span_with(|req: &Request<_>| {
                let id = req
                    .headers()
                    .get(&REQUEST_ID_HEADER)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("-");
                tracing::info_span!(
                    "request",
                    method = %req.method(),
                    path = %req.uri().path(),
                    request_id = %id,
                )
            }))
            .layer(PropagateRequestIdLayer::new(REQUEST_ID_HEADER))
            .layer(
                // Packs are compressed already; compressing a stream of them only costs time.
                CompressionLayer::new().compress_when(
                    DefaultPredicate::new().and(NotForContentType::const_new("application/x-git-")),
                ),
            )
            .layer(CatchPanicLayer::custom(
                |_panic: Box<dyn std::any::Any + Send>| {
                    tracing::error!("handler panicked");
                    let mut resp =
                        axum::response::Response::new(axum::body::Body::from("internal server error\n"));
                    *resp.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
                    resp.headers_mut().insert(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("text/plain; charset=utf-8"),
                    );
                    resp
                },
            ))
            .layer(axum::middleware::from_fn_with_state(timeout, request_timeout)),
    )
}

/// The request timeout: a request that has no answer after `timeout` gets 503. The upload of an LFS object
/// (`PUT .../info/lfs/objects/<oid>/<size>`) is a body that streams for as long as the transfer takes, so it
/// has no timeout (the client's and the proxy's limits apply).
async fn request_timeout(
    axum::extract::State(timeout): axum::extract::State<Duration>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if request.method() == axum::http::Method::PUT && request.uri().path().contains("/info/lfs/objects/") {
        return next.run(request).await;
    }
    match tokio::time::timeout(timeout, next.run(request)).await {
        Ok(response) => response,
        Err(_elapsed) => {
            let mut response = axum::response::Response::new(axum::body::Body::empty());
            *response.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
            response
        }
    }
}

pub(crate) async fn healthz() -> ([(HeaderName, &'static str); 2], &'static str) {
    (
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
        ],
        "ok\n",
    )
}

/// A bound listener that has not started serving yet.
#[derive(Debug)]
pub struct Server {
    listener: TcpListener,
    grace: Duration,
    tls: Option<std::sync::Arc<crate::tls::Certificates>>,
    tls_reload: Duration,
}

impl Server {
    /// Binds `settings.listen`. Port 0 picks a free port; see [`Server::local_addr`].
    #[allow(clippy::unused_async)]
    pub async fn bind(settings: &HttpSettings) -> io::Result<Self> {
        // Certificates first: a pair that does not load must not leave a listener behind.
        let tls = match (&settings.tls_cert_file, &settings.tls_key_file) {
            (Some(cert), Some(key)) => {
                Some(crate::tls::Certificates::load(cert, key).map_err(io::Error::other)?)
            }
            _ => None,
        };
        let listener = listen(settings.listen)?;
        Ok(Self {
            listener,
            grace: Duration::from_secs(settings.shutdown_grace_secs),
            tls,
            tls_reload: Duration::from_secs(settings.tls_reload_secs.max(1)),
        })
    }

    /// Whether this server speaks HTTPS.
    pub fn is_tls(&self) -> bool {
        self.tls.is_some()
    }

    /// The address actually bound.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Serves `router` (build it with [`router`]) until `shutdown` completes. Then it stops accepting,
    /// lets requests in flight finish for at most the grace period and closes what is left.
    pub async fn serve(
        self,
        router: Router,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> io::Result<()> {
        let Server {
            listener,
            grace,
            tls,
            tls_reload,
        } = self;
        let graceful = GracefulShutdown::new();
        let mut tasks: JoinSet<()> = JoinSet::new();
        let acceptor = tls.as_ref().map(crate::tls::Certificates::acceptor_of);
        // Renewal: look at the certificate files now and then (E14.6).
        let reloader = tls.map(|certs| {
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(tls_reload);
                tick.tick().await;
                loop {
                    tick.tick().await;
                    let certs = certs.clone();
                    match tokio::task::spawn_blocking(move || certs.reload_if_changed()).await {
                        Ok(Ok(true)) => tracing::info!("the TLS certificate was renewed and is in use"),
                        Ok(Ok(false)) => {}
                        Ok(Err(error)) => {
                            tracing::error!(%error, "the TLS certificate files changed but cannot be used; the old certificate stays");
                        }
                        Err(_) => {}
                    }
                }
            })
        });
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                () = &mut shutdown => break,
                accepted = listener.accept() => {
                    let (stream, peer) = match accepted {
                        Ok(a) => a,
                        Err(e) => {
                            tracing::warn!(error = %e, "accept failed");
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            continue;
                        }
                    };
                    let _ = stream.set_nodelay(true);
                    // Handlers see the client's address as `ConnectInfo` (the sign-in throttle).
                    let service = TowerToHyperService::new(router.clone().map_request(
                        move |mut request: Request<hyper::body::Incoming>| {
                            request.extensions_mut().insert(ConnectInfo(peer));
                            request
                        },
                    ));
                    let watcher = graceful.watcher();
                    let acceptor = acceptor.clone();
                    tasks.spawn(async move {
                        let builder = auto::Builder::new(TokioExecutor::new());
                        let result = match acceptor {
                            Some(acceptor) => {
                                // A client that does not finish the handshake must not hold a task.
                                let shaken = tokio::time::timeout(Duration::from_secs(10), acceptor.accept(stream)).await;
                                let tls = match shaken {
                                    Ok(Ok(tls)) => tls,
                                    Ok(Err(e)) => {
                                        tracing::debug!(%peer, error = %e, "TLS handshake failed");
                                        return;
                                    }
                                    Err(_) => {
                                        tracing::debug!(%peer, "TLS handshake timed out");
                                        return;
                                    }
                                };
                                let conn = builder.serve_connection_with_upgrades(TokioIo::new(tls), service);
                                watcher.watch(conn.into_owned()).await
                            }
                            None => {
                                let conn = builder.serve_connection_with_upgrades(TokioIo::new(stream), service);
                                watcher.watch(conn.into_owned()).await
                            }
                        };
                        if let Err(e) = result {
                            tracing::debug!(%peer, error = %e, "connection ended with error");
                        }
                    });
                }
                Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
            }
        }
        drop(listener);
        if let Some(reloader) = reloader {
            reloader.abort();
        }
        tracing::info!("shutting down, draining requests in flight");
        if tokio::time::timeout(grace, graceful.shutdown()).await.is_err() {
            tracing::warn!(?grace, "grace period over, closing remaining connections");
        }
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
        Ok(())
    }
}

/// Completes on Ctrl-C (SIGINT) or, on Unix, SIGTERM. The binary waits for it before a graceful shutdown.
///
/// On Unix the handlers are installed when this function is called, not when the future is first polled,
/// so a signal that arrives in between is not lost. Call it inside a tokio runtime.
pub fn shutdown_signal() -> impl Future<Output = ()> + Send + 'static {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let interrupt = signal(SignalKind::interrupt()).ok();
        let terminate = signal(SignalKind::terminate()).ok();
        async move {
            let wait = |s: Option<tokio::signal::unix::Signal>| async move {
                match s {
                    Some(mut s) => {
                        s.recv().await;
                    }
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                () = wait(interrupt) => {},
                () = wait(terminate) => {},
            }
        }
    }
    #[cfg(not(unix))]
    async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// The send segment size of accepted connections. On loopback the kernel's segment is up to 64 KiB; a client
/// whose receive window shrinks below it (the git client after a slow start) then only gets data when the
/// persist timer fires, about every 200 ms. A bound well under the smallest window keeps data flowing.
const MAX_SEGMENT: u32 = 16 * 1024;

fn listen(addr: std::net::SocketAddr) -> io::Result<TcpListener> {
    let socket = socket2::Socket::new(
        socket2::Domain::for_address(addr),
        socket2::Type::STREAM,
        Some(socket2::Protocol::TCP),
    )?;
    socket.set_reuse_address(true)?;
    if let Err(e) = socket.set_tcp_mss(MAX_SEGMENT) {
        tracing::debug!(error = %e, "cannot bound the TCP segment size");
    }
    socket.set_nonblocking(true)?;
    socket.bind(&addr.into())?;
    socket.listen(1024)?;
    TcpListener::from_std(socket.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn accepted_connections_send_segments_no_larger_than_the_bound() {
        let listener = listen("127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = listener.local_addr().unwrap();
        let client = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (accepted, _) = listener.accept().await.unwrap();
        let mss = socket2::SockRef::from(&accepted).tcp_mss().unwrap();
        assert!(mss <= MAX_SEGMENT, "segment size {mss}");
        drop(client);
    }
}
