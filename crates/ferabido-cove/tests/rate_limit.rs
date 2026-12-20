//! E20.1: rate limiting through a real server of the harness (which switches the limits off by default;
//! these tests switch them on with small quotas).

use cove_core::users::{self, CreateUser};
use cove_core::{Actor, Ctx};
use cove_test::{TestResponse, TestServer};
use ferabido_cove::config::{LoadInput, RateLimitSettings, Settings};

const PASSWORD: &str = "Tr0ub4dor&3";

async fn server(change: impl FnOnce(&mut Settings)) -> TestServer {
    TestServer::builder()
        .settings(|s| {
            s.rate_limit = RateLimitSettings {
                enabled: true,
                ..RateLimitSettings::default()
            };
            change(s);
        })
        .start()
        .await
}

async fn user(ctx: &Ctx, name: &str) {
    let input = CreateUser {
        name: name.to_owned(),
        email: format!("{name}@example.com"),
        password: Some(PASSWORD.into()),
        ..Default::default()
    };
    users::create_user(ctx, &Actor::System, input).await.unwrap();
}

async fn post_mcp(server: &TestServer, headers: &[(&str, &str)]) -> TestResponse {
    let client = server.client();
    let mut request = client.reqwest().post(client.url("/mcp")).body("{}");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    client.send(request).await
}

fn header_number(response: &TestResponse, name: &str) -> u64 {
    response
        .header(name)
        .unwrap_or_else(|| panic!("header {name}"))
        .parse()
        .unwrap()
}

#[tokio::test]
async fn the_mcp_endpoint_is_limited_per_address_with_headers() {
    let server = server(|s| {
        s.rate_limit.mcp_per_minute = 6;
        s.rate_limit.mcp_burst = 3;
    })
    .await;
    for left in [2, 1, 0] {
        let r = post_mcp(&server, &[]).await;
        assert_ne!(r.status(), 429);
        assert_eq!(header_number(&r, "ratelimit-limit"), 3);
        assert_eq!(header_number(&r, "ratelimit-remaining"), left);
    }
    let r = post_mcp(&server, &[]).await;
    assert_eq!(r.status(), 429);
    let wait = header_number(&r, "retry-after");
    assert!((1..=10).contains(&wait), "{wait}");
    assert_eq!(header_number(&r, "ratelimit-remaining"), 0);
    assert!(r.header("x-request-id").is_some(), "the refusal is traced");
    // Pages that are not limited stay reachable.
    server.client().get("/healthz").await.assert_status(200);
    server.shutdown().await;
}

#[tokio::test]
async fn sign_in_and_the_other_auth_pages_are_limited_per_address() {
    let server = server(|s| {
        s.rate_limit.auth_per_minute = 6;
        s.rate_limit.auth_burst = 2;
    })
    .await;
    let client = server.client();
    client.get("/user/login").await.assert_status(200);
    client.get("/user/login").await.assert_status(200);
    let limited = client.get("/user/login").await;
    limited.assert_status(429);
    assert!(limited.header("retry-after").is_some());
    server.shutdown().await;
}

#[tokio::test]
async fn the_oauth_endpoints_are_limited() {
    let server = server(|s| {
        s.rate_limit.oauth_per_minute = 6;
        s.rate_limit.oauth_burst = 2;
    })
    .await;
    let client = server.client();
    for _ in 0..2 {
        let r = client
            .post_json("/login/oauth/register", &serde_json::json!({}))
            .await;
        assert_ne!(r.status(), 429);
    }
    let r = client.post_form("/login/oauth/access_token", &[]).await;
    assert_eq!(r.status(), 429, "token and registration share the class");
    server.shutdown().await;
}

#[tokio::test]
async fn a_token_is_limited_across_addresses_and_tokens_are_separate() {
    // The address limit is generous, the token limit small; the proxy setting makes the two requests
    // below come from different addresses.
    let server = server(|s| {
        s.http.trusted_proxies = vec!["127.0.0.0/8".into()];
        s.rate_limit.token_per_minute = 6;
        s.rate_limit.token_burst = 2;
    })
    .await;
    let a = [
        ("authorization", "Bearer cove_aaaa"),
        ("x-forwarded-for", "203.0.113.1"),
    ];
    let a_elsewhere = [
        ("authorization", "Bearer cove_aaaa"),
        ("x-forwarded-for", "203.0.113.2"),
    ];
    let b = [
        ("authorization", "Bearer cove_bbbb"),
        ("x-forwarded-for", "203.0.113.1"),
    ];
    assert_ne!(post_mcp(&server, &a).await.status(), 429);
    assert_ne!(post_mcp(&server, &a_elsewhere).await.status(), 429);
    assert_eq!(post_mcp(&server, &a).await.status(), 429);
    assert_ne!(post_mcp(&server, &b).await.status(), 429);
    server.shutdown().await;
}

#[tokio::test]
async fn forwarded_headers_count_only_behind_a_trusted_proxy() {
    let limited = |s: &mut Settings| {
        s.rate_limit.mcp_per_minute = 6;
        s.rate_limit.mcp_burst = 2;
    };
    // Not trusted: every request is from the socket address, whatever the headers say.
    let server = server(limited).await;
    for ip in ["203.0.113.1", "203.0.113.2"] {
        assert_ne!(post_mcp(&server, &[("x-forwarded-for", ip)]).await.status(), 429);
    }
    assert_eq!(
        post_mcp(&server, &[("x-forwarded-for", "203.0.113.3")])
            .await
            .status(),
        429
    );
    server.shutdown().await;

    // Trusted: each forwarded client has its own bucket; `Forwarded` works like `X-Forwarded-For`; IPv6
    // clients count by /64.
    let server = server_with_proxy(limited).await;
    for _ in 0..2 {
        assert_ne!(
            post_mcp(&server, &[("x-forwarded-for", "203.0.113.1")])
                .await
                .status(),
            429
        );
    }
    assert_eq!(
        post_mcp(&server, &[("x-forwarded-for", "203.0.113.1")])
            .await
            .status(),
        429
    );
    assert_ne!(
        post_mcp(&server, &[("x-forwarded-for", "203.0.113.2")])
            .await
            .status(),
        429
    );
    for _ in 0..2 {
        assert_ne!(
            post_mcp(&server, &[("forwarded", "for=192.0.2.60")])
                .await
                .status(),
            429
        );
    }
    assert_eq!(
        post_mcp(&server, &[("forwarded", "for=192.0.2.60")])
            .await
            .status(),
        429
    );
    for host in ["2001:db8:1:2::1", "2001:db8:1:2::2"] {
        let status = post_mcp(&server, &[("x-forwarded-for", host)]).await.status();
        if host.ends_with("::2") {
            assert_ne!(status, 429, "the first request of the /64 was the one before");
        }
    }
    assert_eq!(
        post_mcp(&server, &[("x-forwarded-for", "2001:db8:1:2::3")])
            .await
            .status(),
        429,
        "the whole /64 shares a bucket"
    );
    server.shutdown().await;
}

async fn server_with_proxy(change: impl FnOnce(&mut Settings)) -> TestServer {
    server(|s| {
        s.http.trusted_proxies = vec!["127.0.0.1".into(), "::1".into()];
        change(s);
    })
    .await
}

#[tokio::test]
async fn failed_sign_ins_back_off_per_account_and_the_client_is_the_forwarded_one() {
    let server = server_with_proxy(|s| {
        s.rate_limit.sign_in_account_free_attempts = 2;
        s.rate_limit.sign_in_base_delay_secs = 30;
    })
    .await;
    user(server.services(), "alice").await;
    let client = server.client();
    let attempt = |ip: &'static str| {
        let client = client.clone();
        async move {
            let token = client.csrf_token("/user/login").await;
            let request = client
                .reqwest()
                .post(client.url("/user/login"))
                .header("x-csrf-token", &token)
                .header("x-forwarded-for", ip)
                .form(&[
                    ("login", "alice"),
                    ("password", "wrong"),
                    ("_csrf", token.as_str()),
                ]);
            client.send(request).await
        }
    };
    assert_eq!(attempt("203.0.113.1").await.status(), 401);
    assert_eq!(attempt("203.0.113.2").await.status(), 401);
    // The third failure is allowed through and blocks the account, from any address.
    assert_eq!(attempt("203.0.113.3").await.status(), 401);
    let blocked = attempt("203.0.113.4").await;
    assert_eq!(blocked.status(), 429);
    assert!(header_number(&blocked, "retry-after") > 1);
    server.shutdown().await;
}

#[test]
fn trusted_proxies_are_validated_at_load() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config.toml");
    std::fs::write(
        &file,
        "[http]\ntrusted_proxies = [\"10.0.0.0/8\", \"not-an-address\"]\n",
    )
    .unwrap();
    let input = LoadInput {
        config_file: Some(file.clone()),
        ..LoadInput::default()
    };
    let error = Settings::load(&input).unwrap_err().to_string();
    assert!(
        error.contains("trusted_proxies") && error.contains("not-an-address"),
        "{error}"
    );
    std::fs::write(
        &file,
        "[http]\ntrusted_proxies = [\"10.0.0.0/8\", \"fd00::/8\"]\n",
    )
    .unwrap();
    assert!(Settings::load(&input).is_ok());
}
