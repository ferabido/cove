//! Integration tests of the HTTP server core (E01.9).

use axum::{Router, routing::get};
use ferabido_cove::{config::HttpSettings, http};
use std::{net::SocketAddr, time::Duration};
use tokio::{sync::oneshot, task::JoinHandle};

struct Running {
    addr: SocketAddr,
    stop: oneshot::Sender<()>,
    handle: JoinHandle<std::io::Result<()>>,
}

async fn start(app: Router, timeout: u64, grace: u64) -> Running {
    let settings = HttpSettings {
        listen: "127.0.0.1:0".parse().unwrap(),
        request_timeout_secs: timeout,
        shutdown_grace_secs: grace,
        ..HttpSettings::default()
    };
    let server = http::Server::bind(&settings).await.unwrap();
    let addr = server.local_addr().unwrap();
    let (stop, rx) = oneshot::channel::<()>();
    let router = http::router(app, &settings);
    let handle = tokio::spawn(server.serve(router, async {
        let _ = rx.await;
    }));
    Running { addr, stop, handle }
}

fn big() -> String {
    "compress me please ".repeat(500)
}

fn app() -> Router {
    Router::new()
        .route(
            "/slow",
            get(|| async {
                tokio::time::sleep(Duration::from_millis(1200)).await;
                "done"
            }),
        )
        .route(
            "/forever",
            get(|| async {
                tokio::time::sleep(Duration::from_secs(60)).await;
                "never"
            }),
        )
        .route(
            "/panic",
            get(|| async {
                if true {
                    panic!("secret detail");
                }
                "unreachable"
            }),
        )
        .route("/big", get(|| async { big() }))
}

fn url(r: &Running, path: &str) -> String {
    format!("http://{}{}", r.addr, path)
}

#[tokio::test]
async fn healthz_http1_and_http2() {
    let r = start(app(), 30, 5).await;
    let c1 = reqwest::Client::new();
    let resp = c1.get(url(&r, "/healthz")).send().await.unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.version(), reqwest::Version::HTTP_11);
    assert_eq!(resp.headers()["cache-control"], "no-store");
    assert_eq!(resp.text().await.unwrap(), "ok\n");

    let c2 = reqwest::Client::builder()
        .http2_prior_knowledge()
        .build()
        .unwrap();
    let resp = c2.get(url(&r, "/healthz")).send().await.unwrap();
    assert_eq!(resp.version(), reqwest::Version::HTTP_2);
    assert_eq!(resp.status(), 200);
    let _ = r.stop.send(());
    r.handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn shutdown_lets_in_flight_request_finish() {
    let r = start(app(), 30, 10).await;
    let client = reqwest::Client::new();
    let u = url(&r, "/slow");
    let req = tokio::spawn(async move { client.get(u).send().await.unwrap() });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let _ = r.stop.send(());
    tokio::time::sleep(Duration::from_millis(200)).await;
    // New connections are refused while the old request still runs.
    assert!(tokio::net::TcpStream::connect(r.addr).await.is_err());
    let resp = req.await.unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.text().await.unwrap(), "done");
    r.handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn grace_limit_ends_slow_request() {
    let r = start(app(), 60, 1).await;
    let client = reqwest::Client::new();
    let u = url(&r, "/forever");
    let req = tokio::spawn(async move { client.get(u).send().await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let t = std::time::Instant::now();
    let _ = r.stop.send(());
    tokio::time::timeout(Duration::from_secs(5), r.handle)
        .await
        .expect("server stops within the grace period")
        .unwrap()
        .unwrap();
    assert!(t.elapsed() < Duration::from_secs(4));
    assert!(req.await.unwrap().is_err());
}

#[tokio::test]
async fn panic_becomes_500_and_server_survives() {
    let r = start(app(), 30, 5).await;
    let c = reqwest::Client::new();
    let resp = c.get(url(&r, "/panic")).send().await.unwrap();
    assert_eq!(resp.status(), 500);
    let body = resp.text().await.unwrap();
    assert!(!body.contains("secret"));
    assert_eq!(c.get(url(&r, "/healthz")).send().await.unwrap().status(), 200);
    let _ = r.stop.send(());
    r.handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn request_id_generated_and_propagated() {
    let r = start(app(), 30, 5).await;
    let c = reqwest::Client::new();
    let resp = c.get(url(&r, "/healthz")).send().await.unwrap();
    let id = resp.headers()["x-request-id"].to_str().unwrap().to_owned();
    assert_eq!(id.len(), 32);
    let resp = c
        .get(url(&r, "/healthz"))
        .header("x-request-id", "abc-123")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.headers()["x-request-id"], "abc-123");
    let _ = r.stop.send(());
    r.handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn compression_is_negotiated() {
    let r = start(app(), 30, 5).await;
    let c = reqwest::Client::new();
    for enc in ["zstd", "br", "gzip"] {
        let resp = c
            .get(url(&r, "/big"))
            .header("accept-encoding", enc)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.headers()["content-encoding"], enc);
        assert!(resp.bytes().await.unwrap().len() < big().len());
    }
    let resp = c.get(url(&r, "/big")).send().await.unwrap();
    assert!(resp.headers().get("content-encoding").is_none());
    let _ = r.stop.send(());
    r.handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn request_timeout_answers_503() {
    let r = start(app(), 1, 5).await;
    let c = reqwest::Client::new();
    let resp = c.get(url(&r, "/forever")).send().await.unwrap();
    assert_eq!(resp.status(), 503);
    let _ = r.stop.send(());
    r.handle.await.unwrap().unwrap();
}

#[test]
fn logging_init_twice_does_not_panic() {
    let s = ferabido_cove::config::LogSettings::default();
    ferabido_cove::logging::init(&s).unwrap();
    ferabido_cove::logging::init(&s).unwrap();
    let bad = ferabido_cove::config::LogSettings {
        level: "info,[".into(),
        ..s
    };
    assert!(ferabido_cove::logging::init(&bad).is_err());
}
