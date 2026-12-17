//! HTTP of the package formats of E23.5 to E23.12 (npm, Cargo, PyPI, Maven, NuGet, Go, Composer, Helm,
//! Debian, Alpine, RPM): the URLs of Gitea's registries under `/api/packages/{owner}/{format}/...`.
//!
//! This module only reads the request (path segments, query, body) and calls the functions of
//! `cove_core::packages::formats`; it decides nothing. Bodies of `PUT` and `POST` are read into memory up to
//! the upload limit of the instance (`413` beyond it). Credentials are read as for the other registries
//! (Basic with a password or access token, Bearer); three conveniences of the clients are understood: a
//! bare token in `Authorization` (Cargo), the `X-NuGet-ApiKey` header (NuGet) and a token as the password
//! of Basic (npm, pip, Maven, Composer, Helm, apt).
//!
//! | Format | Routes (below `/api/packages/{owner}`) |
//! |---|---|
//! | npm | `PUT/GET /npm/{name}`, `GET /npm/{name}/-/{version}/{file}`, `DELETE ...-rev...`, `/npm/-/package/{name}/dist-tags[/{tag}]`, `/npm/-/v1/search`, `/npm/-/ping` |
//! | Cargo | `/cargo/config.json`, sparse index `/cargo/{1,2,3/x,ab/cd}/{name}`, `PUT /cargo/api/v1/crates/new`, `DELETE\|PUT .../{name}/{version}/{yank,unyank}`, `GET .../{name}/{version}/download`, `GET /cargo/api/v1/crates?q=` |
//! | PyPI | `POST /pypi` (twine), `GET /pypi/simple[/{name}]`, `GET /pypi/files/{name}/{version}/{file}` |
//! | Maven | `GET\|PUT\|DELETE /maven/{group path}/{artifact}/{version}/{file}`, `maven-metadata.xml` and checksums |
//! | NuGet | `GET /nuget/index.json`, `PUT /nuget`, `DELETE /nuget/{id}/{version}`, `/nuget/query`, `/nuget/registration/...`, `/nuget/package/...` |
//! | Go | `PUT /go/upload`, `GET /go/{module}/@v/{list,{v}.info,{v}.mod,{v}.zip}`, `/go/{module}/@latest` |
//! | Composer | `GET /composer/packages.json`, `/composer/p2/{vendor}/{name}.json`, `/composer/list.json`, `/composer/search.json`, `PUT /composer?version=`, `GET /composer/files/{vendor}/{name}/{version}/{file}`, `DELETE /composer/{vendor}/{name}[/{version}]` |
//! | Helm | `GET /helm/index.yaml`, `GET /helm/{chart}.tgz`, `POST /helm/api/charts`, `DELETE /helm/api/charts/{name}/{version}` |

use std::collections::HashMap;
use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use cove_core::git_auth::GitCredentials;
use cove_core::packages::formats::{
    self, alpine, cargo, composer, debian, go, helm, maven, npm, nuget, pypi, rpm,
};
use cove_core::packages::{self};
use cove_core::users::Password;
use cove_core::{Actor, Ctx, Error, codes};
use serde_json::{Value, json};

use crate::auth;

/// The formats this module serves.
const FORMATS: [&str; 11] = [
    "npm", "cargo", "pypi", "maven", "nuget", "go", "composer", "helm", "debian", "alpine", "rpm",
];

/// The routes of all formats, merged into the router of the package registry.
pub(crate) fn router(ctx: Ctx) -> Router {
    let mut router = Router::new();
    for format in FORMATS {
        router = router
            .route(&format!("/api/packages/{{owner}}/{format}"), any(dispatch))
            .route(&format!("/api/packages/{{owner}}/{format}/"), any(dispatch))
            .route(
                &format!("/api/packages/{{owner}}/{format}/{{*rest}}"),
                any(dispatch),
            );
    }
    router
        .route("/api/packages/{owner}/rpm.repo", any(dispatch))
        .with_state(ctx)
}

fn credentials(headers: &HeaderMap) -> GitCredentials {
    if let Some(value) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        // Cargo sends the token as it is.
        if !value.is_empty() && !value.contains(' ') {
            return GitCredentials::Bearer(Password::new(value));
        }
        return auth::credentials(headers);
    }
    match headers.get("x-nuget-apikey").and_then(|v| v.to_str().ok()) {
        Some(key) if !key.is_empty() => GitCredentials::Bearer(Password::new(key)),
        _ => GitCredentials::None,
    }
}

fn decode(segment: &str) -> Option<String> {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = segment.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

// ---------------------------------------------------------------------------------------------------
// Responses

fn reply(status: StatusCode, content_type: &'static str, body: impl Into<Body>) -> Response {
    let mut response = Response::new(body.into());
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    response
}

fn json_reply(status: StatusCode, value: &Value) -> Response {
    reply(status, "application/json", value.to_string())
}

fn text_reply(status: StatusCode, content_type: &'static str, text: String) -> Response {
    reply(status, content_type, text)
}

fn message(format: &str, status: StatusCode, text: &str) -> Response {
    match format {
        "npm" => json_reply(status, &json!({"error": text})),
        "cargo" => json_reply(status, &json!({"errors": [{"detail": text}]})),
        _ => text_reply(status, "text/plain; charset=utf-8", format!("{text}\n")),
    }
}

fn fail(ctx: &Ctx, format: &str, error: &Error) -> Response {
    match error {
        Error::Unauthenticated => auth::challenge(&ctx.instance_name()),
        Error::NotFound => message(format, StatusCode::NOT_FOUND, "not found"),
        Error::Forbidden => message(format, StatusCode::FORBIDDEN, "forbidden"),
        Error::Conflict { code } if *code == codes::QUOTA_EXCEEDED => message(
            format,
            StatusCode::PAYLOAD_TOO_LARGE,
            "package storage quota exceeded",
        ),
        Error::Conflict { .. } => message(format, StatusCode::CONFLICT, "the version or file exists already"),
        Error::Invalid { fields } if fields.iter().any(|f| f.code == codes::TOO_LARGE) => {
            message(format, StatusCode::PAYLOAD_TOO_LARGE, "file too large")
        }
        Error::Invalid { fields } => {
            let what = fields.first().map_or("input", |f| &*f.field);
            message(format, StatusCode::BAD_REQUEST, &format!("invalid {what}"))
        }
        other => auth::error_response(ctx, other),
    }
}

fn answer(ctx: &Ctx, format: &str, result: Result<Response, Error>) -> Response {
    result.unwrap_or_else(|error| fail(ctx, format, &error))
}

fn ok_json(value: Result<Value, Error>) -> Result<Response, Error> {
    value.map(|v| json_reply(StatusCode::OK, &v))
}

fn file(download: Result<packages::FileDownload, Error>) -> Result<Response, Error> {
    download.map(crate::packages::file_response)
}

fn created() -> Response {
    StatusCode::CREATED.into_response()
}

fn no_content() -> Response {
    StatusCode::NO_CONTENT.into_response()
}

fn not_found(format: &str) -> Response {
    message(format, StatusCode::NOT_FOUND, "not found")
}

// ---------------------------------------------------------------------------------------------------
// Dispatch

/// What a handler reads of a request.
struct Req<'a> {
    ctx: &'a Ctx,
    actor: &'a Actor,
    owner: &'a str,
    method: &'a Method,
    /// The path segments below the format, decoded; no empty ones.
    segs: Vec<&'a str>,
    query: &'a HashMap<String, String>,
    headers: &'a HeaderMap,
    body: Vec<u8>,
}

impl Req<'_> {
    fn header(&self, name: header::HeaderName) -> &str {
        self.headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("")
    }

    fn is(&self, method: Method) -> bool {
        *self.method == method || (method == Method::GET && *self.method == Method::HEAD)
    }
}

#[allow(clippy::too_many_arguments)]
async fn dispatch(
    State(ctx): State<Ctx>,
    Path(params): Path<HashMap<String, String>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(query): Query<HashMap<String, String>>,
    method: Method,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let owner = params.get("owner").cloned().unwrap_or_default();
    let prefix = format!("/api/packages/{}/", uri.path().split('/').nth(3).unwrap_or(""));
    let after = uri.path().strip_prefix(&prefix).unwrap_or("");
    let (format, rest) = after.split_once('/').unwrap_or((after, ""));
    // `rpm.repo` is the client file of the default group, next to the `rpm` registry.
    let (format, rest) = if format == "rpm.repo" {
        ("rpm", "rpm.repo")
    } else {
        (format, rest)
    };
    let format = format.to_owned();
    // The segments of the path, decoded one by one (an encoded slash stays inside its segment).
    let mut decoded = Vec::new();
    for raw in rest.split('/').filter(|s| !s.is_empty()) {
        match decode(raw) {
            Some(seg) => decoded.push(seg),
            None => return message(&format, StatusCode::BAD_REQUEST, "invalid path"),
        }
    }
    let actor = match packages::authenticate_registry(&ctx, &credentials(&headers), Some(peer.ip())).await {
        Ok(actor) => actor,
        Err(error) => return fail(&ctx, &format, &error),
    };
    let body = if matches!(method, Method::PUT | Method::POST) {
        let limit = formats::body_limit(&ctx);
        match axum::body::to_bytes(body, limit).await {
            Ok(bytes) => bytes.to_vec(),
            Err(_) => return message(&format, StatusCode::PAYLOAD_TOO_LARGE, "file too large"),
        }
    } else {
        Vec::new()
    };
    let req = Req {
        ctx: &ctx,
        actor: &actor,
        owner: &owner,
        method: &method,
        segs: decoded.iter().map(String::as_str).collect(),
        query: &query,
        headers: &headers,
        body,
    };
    let result = match format.as_str() {
        "npm" => npm_route(&req).await,
        "cargo" => cargo_route(&req).await,
        "pypi" => pypi_route(&req).await,
        "maven" => maven_route(&req, rest).await,
        "nuget" => nuget_route(&req).await,
        "go" => go_route(&req).await,
        "composer" => composer_route(&req).await,
        "helm" => helm_route(&req).await,
        "debian" => debian_route(&req).await,
        "alpine" => alpine_route(&req).await,
        "rpm" => rpm_route(&req).await,
        _ => Ok(not_found(&format)),
    };
    answer(&ctx, &format, result)
}

// ---------------------------------------------------------------------------------------------------
// npm

/// Takes the package name off the front of the segments: `name`, `@scope/name` or `@scope%2fname`.
fn npm_name<'a>(segs: &'a [&'a str]) -> Option<(String, &'a [&'a str])> {
    let first = *segs.first()?;
    if first.starts_with('@') && !first.contains('/') {
        let second = segs.get(1)?;
        Some((format!("{first}/{second}"), &segs[2..]))
    } else {
        Some((first.to_owned(), &segs[1..]))
    }
}

async fn npm_route(r: &Req<'_>) -> Result<Response, Error> {
    let (ctx, actor, owner) = (r.ctx, r.actor, r.owner);
    let segs = r.segs.as_slice();
    match segs {
        ["-", "ping"] => return Ok(json_reply(StatusCode::OK, &json!({}))),
        ["-", "v1", "search"] if r.is(Method::GET) => {
            let size = r.query.get("size").and_then(|s| s.parse().ok()).unwrap_or(20);
            let from = r.query.get("from").and_then(|s| s.parse().ok()).unwrap_or(0);
            let text = r.query.get("text").map_or("", String::as_str);
            return ok_json(npm::search(ctx, actor, owner, text, size, from).await);
        }
        ["-", "package", rest @ ..] => {
            let (name, tail) = npm_name(rest).ok_or(Error::NotFound)?;
            return match (tail, r.method.clone()) {
                (["dist-tags"], Method::GET | Method::HEAD) => {
                    ok_json(npm::list_tags(ctx, actor, owner, &name).await)
                }
                (["dist-tags", tag], Method::PUT) => {
                    let version: String = serde_json::from_slice(&r.body)
                        .map_err(|_| Error::invalid("body", codes::INVALID))?;
                    npm::set_tag(ctx, actor, owner, &name, tag, &version).await?;
                    Ok(json_reply(StatusCode::OK, &json!({"ok": true})))
                }
                (["dist-tags", tag], Method::DELETE) => {
                    npm::delete_tag(ctx, actor, owner, &name, tag).await?;
                    Ok(json_reply(StatusCode::OK, &json!({"ok": true})))
                }
                _ => Ok(not_found("npm")),
            };
        }
        ["-", ..] => return Ok(not_found("npm")),
        _ => {}
    }
    let Some((name, tail)) = npm_name(segs) else {
        return Ok(not_found("npm"));
    };
    match (tail, r.method.clone()) {
        ([], Method::PUT) => {
            npm::publish(ctx, actor, owner, &name, &r.body).await?;
            Ok(json_reply(
                StatusCode::CREATED,
                &json!({"ok": "created new package"}),
            ))
        }
        ([], Method::GET | Method::HEAD) => ok_json(npm::packument(ctx, actor, owner, &name).await),
        (["-", version, filename], Method::GET | Method::HEAD) => {
            file(npm::download(ctx, actor, owner, &name, Some(version), filename).await)
        }
        (["-", filename], Method::GET | Method::HEAD) => {
            file(npm::download(ctx, actor, owner, &name, None, filename).await)
        }
        (["-rev", _], Method::DELETE) => {
            npm::unpublish(ctx, actor, owner, &name, None).await?;
            Ok(json_reply(StatusCode::OK, &json!({"ok": true})))
        }
        (["-", version, _filename, "-rev", _], Method::DELETE) => {
            npm::unpublish(ctx, actor, owner, &name, Some(version)).await?;
            Ok(json_reply(StatusCode::OK, &json!({"ok": true})))
        }
        (["-", filename, "-rev", _], Method::DELETE) => {
            let base = name.rsplit('/').next().unwrap_or(&name);
            let version = filename
                .strip_prefix(&format!("{base}-"))
                .and_then(|r| r.strip_suffix(".tgz"))
                .ok_or(Error::NotFound)?;
            npm::unpublish(ctx, actor, owner, &name, Some(version)).await?;
            Ok(json_reply(StatusCode::OK, &json!({"ok": true})))
        }
        _ => Ok(not_found("npm")),
    }
}

// ---------------------------------------------------------------------------------------------------
// Cargo

async fn cargo_route(r: &Req<'_>) -> Result<Response, Error> {
    let (ctx, actor, owner) = (r.ctx, r.actor, r.owner);
    let get = r.is(Method::GET);
    match (r.segs.as_slice(), r.method.clone()) {
        (["config.json"], _) if get => ok_json(cargo::config(ctx, actor, owner).await),
        (["api", "v1", "crates", "new"], Method::PUT) => {
            ok_json(cargo::publish(ctx, actor, owner, &r.body).await)
        }
        (["api", "v1", "crates"], _) if get => {
            let per_page = r.query.get("per_page").and_then(|s| s.parse().ok()).unwrap_or(10);
            let q = r.query.get("q").map_or("", String::as_str);
            ok_json(cargo::search(ctx, actor, owner, q, per_page).await)
        }
        (["api", "v1", "crates", name, version, "download"], _) if get => {
            file(cargo::download(ctx, actor, owner, name, version).await)
        }
        (["api", "v1", "crates", name, version, "yank"], Method::DELETE) => {
            cargo::set_yanked(ctx, actor, owner, name, version, true).await?;
            Ok(json_reply(StatusCode::OK, &json!({"ok": true})))
        }
        (["api", "v1", "crates", name, version, "unyank"], Method::PUT) => {
            cargo::set_yanked(ctx, actor, owner, name, version, false).await?;
            Ok(json_reply(StatusCode::OK, &json!({"ok": true})))
        }
        (["1" | "2", name], _) | (["3", _, name], _) if get => cargo_index(r, name).await,
        ([a, b, name], _) if get && a.len() == 2 && b.len() == 2 => cargo_index(r, name).await,
        _ => Ok(not_found("cargo")),
    }
}

async fn cargo_index(r: &Req<'_>, name: &str) -> Result<Response, Error> {
    let lines = cargo::index(r.ctx, r.actor, r.owner, name).await?;
    Ok(text_reply(StatusCode::OK, "text/plain; charset=utf-8", lines))
}

// ---------------------------------------------------------------------------------------------------
// PyPI

async fn pypi_route(r: &Req<'_>) -> Result<Response, Error> {
    let (ctx, actor, owner) = (r.ctx, r.actor, r.owner);
    match (r.segs.as_slice(), r.method.clone()) {
        ([], Method::POST) => {
            pypi::upload(ctx, actor, owner, r.header(header::CONTENT_TYPE), &r.body).await?;
            Ok(StatusCode::OK.into_response())
        }
        (["simple"], Method::GET | Method::HEAD) => Ok(html(pypi::simple_root(ctx, actor, owner).await?)),
        (["simple", name], Method::GET | Method::HEAD) => {
            Ok(html(pypi::simple_project(ctx, actor, owner, name).await?))
        }
        (["files", name, version, filename], Method::GET | Method::HEAD) => {
            file(pypi::download(ctx, actor, owner, name, version, filename).await)
        }
        _ => Ok(not_found("pypi")),
    }
}

fn html(text: String) -> Response {
    text_reply(StatusCode::OK, "text/html; charset=utf-8", text)
}

// ---------------------------------------------------------------------------------------------------
// Maven

async fn maven_route(r: &Req<'_>, raw_rest: &str) -> Result<Response, Error> {
    let (ctx, actor, owner) = (r.ctx, r.actor, r.owner);
    let path = raw_rest.trim_matches('/');
    let path = decode(path).ok_or(Error::NotFound)?;
    match r.method.clone() {
        Method::GET | Method::HEAD => match maven::get(ctx, actor, owner, &path).await? {
            maven::Served::File(download) => Ok(crate::packages::file_response(download)),
            maven::Served::Text(bytes, content_type) => Ok(reply(StatusCode::OK, content_type, bytes)),
        },
        Method::PUT => {
            let content_type = r.header(header::CONTENT_TYPE);
            let content_type = Some(content_type).filter(|c| !c.is_empty());
            maven::put(ctx, actor, owner, &path, content_type, &r.body).await?;
            Ok(created())
        }
        Method::DELETE => {
            maven::delete(ctx, actor, owner, &path).await?;
            Ok(no_content())
        }
        _ => Ok(not_found("maven")),
    }
}

// ---------------------------------------------------------------------------------------------------
// NuGet

async fn nuget_route(r: &Req<'_>) -> Result<Response, Error> {
    let (ctx, actor, owner) = (r.ctx, r.actor, r.owner);
    let get = r.is(Method::GET);
    match (r.segs.as_slice(), r.method.clone()) {
        (["index.json"], _) if get => ok_json(nuget::service_index(ctx, actor, owner).await),
        ([], Method::PUT) | (["api", "v2", "package"], Method::PUT) => {
            nuget::push(ctx, actor, owner, r.header(header::CONTENT_TYPE), &r.body).await?;
            Ok(created())
        }
        (["query"], _) if get => {
            let skip = r.query.get("skip").and_then(|s| s.parse().ok()).unwrap_or(0);
            let take = r.query.get("take").and_then(|s| s.parse().ok()).unwrap_or(20);
            let prerelease = r
                .query
                .get("prerelease")
                .is_some_and(|p| p.eq_ignore_ascii_case("true"));
            let q = r.query.get("q").map_or("", String::as_str);
            ok_json(nuget::search(ctx, actor, owner, q, skip, take, prerelease).await)
        }
        (["registration", id, "index.json"], _) if get => {
            ok_json(nuget::registration_index(ctx, actor, owner, id).await)
        }
        (["registration", id, leaf], _) if get => {
            let version = leaf.strip_suffix(".json").ok_or(Error::NotFound)?;
            ok_json(nuget::registration_leaf(ctx, actor, owner, id, version).await)
        }
        (["package", id, "index.json"], _) if get => ok_json(nuget::versions(ctx, actor, owner, id).await),
        (["package", id, version, filename], _) if get => {
            file(nuget::download(ctx, actor, owner, id, version, filename).await)
        }
        ([id, version], Method::DELETE) => {
            nuget::delete(ctx, actor, owner, id, version).await?;
            Ok(no_content())
        }
        _ => Ok(not_found("nuget")),
    }
}

// ---------------------------------------------------------------------------------------------------
// Go

async fn go_route(r: &Req<'_>) -> Result<Response, Error> {
    let (ctx, actor, owner) = (r.ctx, r.actor, r.owner);
    if r.segs == ["upload"] && *r.method == Method::PUT {
        go::upload(ctx, actor, owner, &r.body).await?;
        return Ok(created());
    }
    if !r.is(Method::GET) {
        return Ok(not_found("go"));
    }
    let path = r.segs.join("/");
    if let Some(module) = path.strip_suffix("/@latest") {
        let module = go::unescape(module).ok_or(Error::NotFound)?;
        return ok_json(go::info(ctx, actor, owner, &module, None).await);
    }
    let (module, tail) = path.split_once("/@v/").ok_or(Error::NotFound)?;
    let module = go::unescape(module).ok_or(Error::NotFound)?;
    if tail == "list" {
        let lines = go::list(ctx, actor, owner, &module).await?;
        return Ok(text_reply(StatusCode::OK, "text/plain; charset=utf-8", lines));
    }
    let (version, extension) = tail.rsplit_once('.').ok_or(Error::NotFound)?;
    let version = go::unescape(version).ok_or(Error::NotFound)?;
    match extension {
        "info" => ok_json(go::info(ctx, actor, owner, &module, Some(&version)).await),
        "mod" | "zip" => file(go::file(ctx, actor, owner, &module, &version, extension).await),
        _ => Ok(not_found("go")),
    }
}

// ---------------------------------------------------------------------------------------------------
// Composer

async fn composer_route(r: &Req<'_>) -> Result<Response, Error> {
    let (ctx, actor, owner) = (r.ctx, r.actor, r.owner);
    let get = r.is(Method::GET);
    match (r.segs.as_slice(), r.method.clone()) {
        (["packages.json"], _) if get => ok_json(composer::root(ctx, actor, owner).await),
        (["list.json"], _) if get => ok_json(composer::list(ctx, actor, owner).await),
        (["search.json"], _) if get => {
            ok_json(composer::search(ctx, actor, owner, r.query.get("q").map_or("", String::as_str)).await)
        }
        (["p2", vendor, name], _) if get => {
            let Some(name) = name.strip_suffix(".json").filter(|n| !n.ends_with("~dev")) else {
                return Ok(not_found("composer"));
            };
            ok_json(composer::metadata(ctx, actor, owner, &format!("{vendor}/{name}")).await)
        }
        (["files", vendor, name, version, filename], _) if get => {
            file(composer::download(ctx, actor, owner, &format!("{vendor}/{name}"), version, filename).await)
        }
        ([], Method::PUT) => {
            let version = r.query.get("version").map(String::as_str);
            composer::upload(ctx, actor, owner, version, &r.body).await?;
            Ok(created())
        }
        ([vendor, name], Method::DELETE) => {
            composer::delete(ctx, actor, owner, &format!("{vendor}/{name}"), None).await?;
            Ok(no_content())
        }
        ([vendor, name, version], Method::DELETE) => {
            composer::delete(ctx, actor, owner, &format!("{vendor}/{name}"), Some(version)).await?;
            Ok(no_content())
        }
        _ => Ok(not_found("composer")),
    }
}

// ---------------------------------------------------------------------------------------------------
// Helm

async fn helm_route(r: &Req<'_>) -> Result<Response, Error> {
    let (ctx, actor, owner) = (r.ctx, r.actor, r.owner);
    match (r.segs.as_slice(), r.method.clone()) {
        (["index.yaml"], Method::GET | Method::HEAD) => Ok(text_reply(
            StatusCode::OK,
            "application/x-yaml",
            helm::index_yaml(ctx, actor, owner).await?,
        )),
        (["api", "charts"], Method::POST) => {
            helm::push(ctx, actor, owner, r.header(header::CONTENT_TYPE), &r.body).await?;
            Ok(json_reply(StatusCode::CREATED, &json!({"saved": true})))
        }
        (["api", "charts", name, version], Method::DELETE) => {
            helm::delete(ctx, actor, owner, name, version).await?;
            Ok(json_reply(StatusCode::OK, &json!({"deleted": true})))
        }
        ([filename], Method::GET | Method::HEAD) => file(helm::download(ctx, actor, owner, filename).await),
        _ => Ok(not_found("helm")),
    }
}

// ---------------------------------------------------------------------------------------------------
// Debian, Alpine, RPM

async fn debian_route(r: &Req<'_>) -> Result<Response, Error> {
    let (ctx, actor, owner) = (r.ctx, r.actor, r.owner);
    match (r.segs.as_slice(), r.method.clone()) {
        (["pool", dist, comp, "upload"], Method::PUT) => {
            debian::upload(ctx, actor, owner, dist, comp, &r.body).await?;
            Ok(created())
        }
        (["pool", dist, comp, filename], Method::GET | Method::HEAD) => {
            file(debian::download(ctx, actor, owner, dist, comp, filename).await)
        }
        (["pool", dist, comp, name, version, arch], Method::DELETE) => {
            debian::delete(ctx, actor, owner, dist, comp, name, version, arch).await?;
            Ok(no_content())
        }
        (["dists", dist, "Release"], Method::GET | Method::HEAD) => Ok(text_reply(
            StatusCode::OK,
            "text/plain; charset=utf-8",
            debian::release(ctx, actor, owner, dist).await?,
        )),
        (["dists", dist, comp, binary, index], Method::GET | Method::HEAD) => {
            let arch = binary.strip_prefix("binary-").ok_or(Error::NotFound)?;
            let gz = match *index {
                "Packages" => false,
                "Packages.gz" => true,
                _ => return Ok(not_found("debian")),
            };
            let bytes = debian::packages(ctx, actor, owner, dist, comp, arch, gz).await?;
            Ok(reply(
                StatusCode::OK,
                if gz {
                    "application/gzip"
                } else {
                    "text/plain; charset=utf-8"
                },
                bytes,
            ))
        }
        _ => Ok(not_found("debian")),
    }
}

async fn alpine_route(r: &Req<'_>) -> Result<Response, Error> {
    let (ctx, actor, owner) = (r.ctx, r.actor, r.owner);
    match (r.segs.as_slice(), r.method.clone()) {
        ([branch, repository], Method::PUT) => {
            alpine::upload(ctx, actor, owner, branch, repository, &r.body).await?;
            Ok(created())
        }
        ([branch, repository, arch, "APKINDEX.tar.gz"], Method::GET | Method::HEAD) => {
            let bytes = alpine::index(ctx, actor, owner, branch, repository, arch).await?;
            Ok(reply(StatusCode::OK, "application/gzip", bytes))
        }
        ([branch, repository, arch, filename], Method::GET | Method::HEAD) => {
            file(alpine::download(ctx, actor, owner, branch, repository, arch, filename).await)
        }
        ([branch, repository, arch, filename], Method::DELETE) => {
            alpine::delete(ctx, actor, owner, branch, repository, arch, filename).await?;
            Ok(no_content())
        }
        _ => Ok(not_found("alpine")),
    }
}

async fn rpm_route(r: &Req<'_>) -> Result<Response, Error> {
    let (ctx, actor, owner) = (r.ctx, r.actor, r.owner);
    // `rpm.repo` and `{group}.repo`, otherwise the group is the first segment unless it is a fixed word.
    if let [file] = r.segs.as_slice()
        && let Some(group) = file.strip_suffix(".repo")
        && r.is(Method::GET)
    {
        let group = if group == "rpm" { "" } else { group };
        return Ok(text_reply(
            StatusCode::OK,
            "text/plain; charset=utf-8",
            rpm::repo_file(ctx, actor, owner, group).await?,
        ));
    }
    let (group, tail) = match r.segs.as_slice() {
        [first, rest @ ..] if !matches!(*first, "upload" | "repodata" | "package") => (*first, rest),
        all => ("", all),
    };
    match (tail, r.method.clone()) {
        (["upload"], Method::PUT) => {
            rpm::upload(ctx, actor, owner, group, &r.body).await?;
            Ok(created())
        }
        (["repodata", "repomd.xml"], Method::GET | Method::HEAD) => Ok(text_reply(
            StatusCode::OK,
            "application/xml",
            rpm::repomd(ctx, actor, owner, group).await?,
        )),
        (["repodata", filename], Method::GET | Method::HEAD) => {
            let bytes = rpm::repodata_file(ctx, actor, owner, group, filename).await?;
            Ok(reply(StatusCode::OK, "application/gzip", bytes))
        }
        (["package", name, version, arch], Method::GET | Method::HEAD) => {
            file(rpm::download(ctx, actor, owner, group, name, version, arch).await)
        }
        (["package", name, version, arch], Method::DELETE) => {
            rpm::delete(ctx, actor, owner, group, name, version, arch).await?;
            Ok(no_content())
        }
        _ => Ok(not_found("rpm")),
    }
}
