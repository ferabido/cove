//! The template and asset pipeline (E08.2) against a real server of the harness: a page through the
//! template chain, hashed and precompressed assets, the security headers, pages without JavaScript, the
//! script budget and `interfaces.web = false`.

use std::io::Read;

use base64ct::{Base64, Encoding};
use cove_test::{TestClient, TestResponse, TestServer};
use sha2::{Digest, Sha256};

/// Script budget of docs/concept/05-web-ui.md: all modules together, compressed.
const SCRIPT_BUDGET_BYTES: usize = 20 * 1024;

async fn get_with(client: &TestClient, path: &str, accept_encoding: Option<&str>) -> TestResponse {
    let mut request = client.reqwest().get(client.url(path));
    if let Some(enc) = accept_encoding {
        request = request.header("accept-encoding", enc);
    }
    client.send(request).await
}

/// The values of `attr="..."` in an HTML source, in order.
fn attr_values(source: &str, attr: &str) -> Vec<String> {
    let needle = format!(" {attr}=\"");
    source
        .match_indices(&needle)
        .map(|(at, _)| {
            let rest = &source[at + needle.len()..];
            rest[..rest.find('"').unwrap()].to_owned()
        })
        .collect()
}

/// The text of the inline import map.
fn import_map(source: &str) -> &str {
    let start = source.find("<script type=\"importmap\">").expect("an import map") + 25;
    let end = start + source[start..].find("</script>").unwrap();
    &source[start..end]
}

fn assert_security_headers(response: &TestResponse) {
    let csp = response.header("content-security-policy").expect("a CSP");
    for part in [
        "default-src 'none'",
        "script-src 'self' 'sha256-",
        "style-src 'self'",
        "frame-ancestors 'none'",
        "base-uri 'none'",
        "object-src 'none'",
    ] {
        assert!(csp.contains(part), "{part} in {csp}");
    }
    assert!(
        !csp.contains("unsafe-inline") && !csp.contains("unsafe-eval"),
        "{csp}"
    );
    assert_eq!(response.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(response.header("referrer-policy"), Some("same-origin"));
    assert_eq!(response.header("x-frame-options"), Some("DENY"));
}

#[tokio::test]
async fn a_page_renders_through_the_template_chain_with_its_assets() {
    let server = TestServer::start().await;
    let client = server.client();

    let response = client.get("/-/sample").await;
    response.assert_status(200);
    assert_eq!(response.header("content-type"), Some("text/html; charset=utf-8"));
    assert_security_headers(&response);
    let source = response.text();
    let page = response.page();
    // The child template filled the blocks of the base layout.
    page.assert_text("title", "Sample · rgit-cove")
        .assert_text("main h1", "Template chain")
        .assert_exists("a.skip-link[href='#main']")
        .assert_exists("html[lang=en]")
        .assert_exists("form[method=get][action='/-/sample'] input[name=name]");

    // No inline script other than the import map, and the policy allows the import map by its hash.
    assert_eq!(source.matches("<script").count(), 2, "{source}");
    let map = import_map(&source);
    let hash = format!(
        "'sha256-{}'",
        Base64::encode_string(&Sha256::digest(map.as_bytes()))
    );
    let csp = response.header("content-security-policy").unwrap();
    assert!(csp.contains(&hash), "{hash} in {csp}");
    assert!(!source.contains(" style="), "no inline styles");

    // Every asset the page links is hashed, served and immutable.
    let mut urls: Vec<String> = attr_values(&source, "href")
        .into_iter()
        .chain(attr_values(&source, "src"))
        .filter(|u| u.starts_with("/assets/"))
        .map(|u| u.split('#').next().unwrap().to_owned())
        .collect();
    urls.extend(
        map.split('"')
            .filter(|s| s.starts_with("/assets/"))
            .map(str::to_owned),
    );
    assert!(urls.iter().any(|u| u.ends_with(".css")), "{urls:?}");
    assert!(urls.iter().any(|u| u.ends_with(".svg")), "{urls:?}");
    assert!(
        urls.iter().filter(|u| u.ends_with(".js")).count() >= 4,
        "{urls:?}"
    );
    for url in &urls {
        let asset = cove_web::assets::all()
            .iter()
            .find(|a| format!("/assets/{}", a.hashed) == *url)
            .unwrap_or_else(|| panic!("{url} is a hashed asset"));
        let response = client.get(url).await;
        response.assert_status(200);
        assert_eq!(
            response.header("cache-control"),
            Some("public, max-age=31536000, immutable"),
            "{url}"
        );
        assert_eq!(response.header("content-type"), Some(asset.content_type));
        assert_eq!(response.body(), asset.raw, "{url} without Accept-Encoding");
        assert_eq!(response.header("content-encoding"), None);
        assert_security_headers(&response);
    }
    server.shutdown().await;
}

#[tokio::test]
async fn assets_are_served_precompressed_and_revalidated() {
    let server = TestServer::start().await;
    let client = server.client();
    let asset = cove_web::assets::get("js/swap.js").expect("the runtime");
    let url = cove_web::assets::url("js/swap.js");
    assert!(asset.br.is_some() && asset.gzip.is_some());

    let br = get_with(&client, &url, Some("gzip, deflate, br, zstd")).await;
    br.assert_status(200);
    assert_eq!(br.header("content-encoding"), Some("br"));
    assert_eq!(br.header("vary"), Some("accept-encoding"));
    let mut plain = Vec::new();
    brotli::Decompressor::new(br.body(), 4096)
        .read_to_end(&mut plain)
        .unwrap();
    assert_eq!(plain, asset.raw);
    assert!(br.body().len() < asset.raw.len());

    let gz = get_with(&client, &url, Some("gzip;q=1, br;q=0")).await;
    assert_eq!(gz.header("content-encoding"), Some("gzip"));
    let mut plain = Vec::new();
    flate2::read::GzDecoder::new(gz.body())
        .read_to_end(&mut plain)
        .unwrap();
    assert_eq!(plain, asset.raw);

    // Revalidation by entity tag.
    let etag = gz.header("etag").unwrap().to_owned();
    let request = client
        .reqwest()
        .get(client.url(&url))
        .header("if-none-match", &etag);
    client.send(request).await.assert_status(304);

    // The logical name is served for relative references, but not cached as immutable.
    let logical = client.get("/assets/js/swap.js").await;
    logical.assert_status(200);
    assert_eq!(logical.header("cache-control"), Some("no-cache"));
    assert_eq!(logical.body(), asset.raw);

    client
        .get("/assets/js/swap.0000000000.js")
        .await
        .assert_status(404);
    client.get("/assets/nothing.css").await.assert_status(404);
    server.shutdown().await;
}

#[tokio::test]
async fn pages_work_without_javascript() {
    let server = TestServer::start().await;
    let client = server.client();

    // The swap form is a plain GET form: submitting it renders the result into the same page.
    let page = client.get_page("/-/sample?name=Ada").await;
    page.assert_text("output#greeting", "Hello, Ada!");
    assert_eq!(page.attr("input[name=name]", "value").as_deref(), Some("Ada"));

    // User input is escaped by the templates.
    let response = client.get("/-/sample?name=%3Cb%3Ex%3C%2Fb%3E").await;
    assert!(
        response.text().contains("Hello, &#60;b&#62;x&#60;/b&#62;!"),
        "{}",
        response.text()
    );
    response.page().assert_missing("output#greeting b");

    // The deferred part is a link to a page that contains it.
    let page = client.get_page("/-/sample").await;
    assert_eq!(
        page.attr("#later[data-defer] a", "href").as_deref(),
        Some("/-/sample/later")
    );
    client
        .get_page("/-/sample/later")
        .await
        .assert_text("#later p", "Loaded later.");
    server.shutdown().await;
}

#[test]
fn the_scripts_stay_within_the_budget() {
    let scripts: Vec<_> = cove_web::assets::all()
        .iter()
        .filter(|a| a.path.starts_with("js/"))
        .collect();
    assert!(scripts.len() >= 4);
    let compressed: usize = scripts
        .iter()
        .map(|a| a.br.or(a.gzip).unwrap_or(a.raw).len())
        .sum();
    assert!(
        compressed < SCRIPT_BUDGET_BYTES,
        "scripts take {compressed} bytes compressed"
    );
}

#[tokio::test]
async fn interfaces_web_false_switches_the_web_ui_off() {
    let server = TestServer::builder()
        .settings(|s| s.interfaces.web = false)
        .start()
        .await;
    let client = server.client();
    client.get("/-/sample").await.assert_status(404);
    client
        .get(&cove_web::assets::url("js/cove.js"))
        .await
        .assert_status(404);
    client.get("/healthz").await.assert_status(200);
    server.shutdown().await;
}
