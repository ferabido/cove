//! HTTP of the package formats of E23.5 to E23.13 (npm, Cargo, PyPI, Maven, NuGet, Go, Composer, Helm,
//! Debian, Alpine, RPM, Conan, Conda, CRAN, Chef, RubyGems, Arch, Pub, Swift, Vagrant): the URLs of Gitea's
//! registries under `/api/packages/{owner}/{format}/...`.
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
//! | Conan | `GET /conan/v1/ping`, `/conan/v2/users/{authenticate,check_credentials}`, `/conan/v2/conans/search`, `/conan/v2/conans/{name}/{version}/{user}/{channel}/{latest,revisions[/{rrev}[/files[/{path}]\|/search\|/packages/...]]}` |
//! | Conda | `PUT /conda/[{channel}/]{file}`, `GET /conda/[{channel}/]{subdir}/{repodata.json,current_repodata.json,{file}}` |
//! | CRAN | `PUT /cran/src`, `PUT /cran/bin?platform=&rversion=`, `GET /cran/src/contrib/{PACKAGES[.gz],file}`, `/cran/bin/{platform}/contrib/{rversion}/...` |
//! | Chef | `/chef/api/v1/{universe,cookbooks,search}`, `POST /chef/api/v1/cookbooks`, `.../cookbooks/{name}[/versions/{version}[/download]]` |
//! | RubyGems | `POST /rubygems/api/v1/gems`, `DELETE .../gems/yank`, `GET /rubygems/{specs,latest_specs,prerelease_specs}.4.8.gz`, `/quick/Marshal.4.8/{gem}.gemspec.rz`, `/gems/{gem}.gem` |
//! | Arch | `PUT /arch/{repo}`, `GET /arch/{repo}/{arch}/{name}.db\|.files\|{package}`, `DELETE /arch/{repo}/{name}/{version}/{arch}` |
//! | Pub | `GET /pub/api/packages/{name}[/{version}]`, `/pub/api/packages/versions/{new,newUpload,newUploadFinish}`, `/pub/api/archives/{file}` |
//! | Swift | `/swift/{scope}/{name}[/{version}[.zip\|/Package.swift]]`, `PUT` publish, `/swift/identifiers`, `POST /swift/login` |
//! | Vagrant | `GET\|HEAD /vagrant/{name}`, `PUT\|GET\|DELETE /vagrant/{name}/{version}/{provider}[.box]` |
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
    self, alpine, arch, cargo, chef, composer, conan, conda, cran, debian, go, helm, maven, npm, nuget,
    pub_dart, pypi, rpm, rubygems, swift, vagrant,
};
use cove_core::packages::{self};
use cove_core::users::Password;
use cove_core::{Actor, Ctx, Error, codes};
use serde_json::{Value, json};

use crate::auth;

/// The formats this module serves.
const FORMATS: [&str; 20] = [
    "npm", "cargo", "pypi", "maven", "nuget", "go", "composer", "helm", "debian", "alpine", "rpm", "conan",
    "conda", "cran", "chef", "rubygems", "arch", "pub", "swift", "vagrant",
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
        "pub" => reply(
            status,
            "application/vnd.pub.v2+json",
            json!({"error": {"code": status.as_u16().to_string(), "message": text}}).to_string(),
        ),
        "swift" => reply(
            status,
            "application/problem+json",
            json!({"detail": text}).to_string(),
        ),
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
    credentials: GitCredentials,
    peer: std::net::IpAddr,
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
    let body = if matches!(method, Method::PUT | Method::POST | Method::DELETE) {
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
        credentials: credentials(&headers),
        peer: peer.ip(),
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
        "conan" => conan_route(&req).await,
        "conda" => conda_route(&req).await,
        "cran" => cran_route(&req).await,
        "chef" => chef_route(&req).await,
        "rubygems" => rubygems_route(&req).await,
        "arch" => arch_route(&req).await,
        "pub" => pub_route(&req).await,
        "swift" => swift_route(&req).await,
        "vagrant" => vagrant_route(&req).await,
        _ => Ok(not_found(&format)),
    };
    let mut response = answer(&ctx, &format, result);
    if format == "swift" {
        response
            .headers_mut()
            .insert("content-version", HeaderValue::from_static("1"));
    }
    response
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

// ---------------------------------------------------------------------------------------------------
// Conan

fn conan_revision_list(value: Result<Value, Error>) -> Result<Response, Error> {
    ok_json(value)
}

async fn conan_route(r: &Req<'_>) -> Result<Response, Error> {
    let (ctx, actor, owner) = (r.ctx, r.actor, r.owner);
    let get = r.is(Method::GET);
    let segs = r.segs.as_slice();
    match segs {
        ["v1" | "v2", "ping"] if get => {
            let mut response = StatusCode::OK.into_response();
            response.headers_mut().insert(
                "x-conan-server-capabilities",
                HeaderValue::from_static(conan::CAPABILITIES),
            );
            return Ok(response);
        }
        ["v2", "users", "authenticate"] if get => {
            let token = conan::authenticate(ctx, &r.credentials, Some(r.peer)).await?;
            return Ok(text_reply(StatusCode::OK, "text/plain; charset=utf-8", token));
        }
        ["v2", "users", "check_credentials"] if get => {
            conan::check_credentials(actor)?;
            return Ok(text_reply(
                StatusCode::OK,
                "text/plain; charset=utf-8",
                "ok".into(),
            ));
        }
        ["v2", "conans", "search"] if get => {
            let q = r.query.get("q").map_or("", String::as_str);
            let ignore_case = r
                .query
                .get("ignorecase")
                .is_none_or(|v| !v.eq_ignore_ascii_case("false"));
            return ok_json(conan::search(ctx, actor, owner, q, ignore_case).await);
        }
        ["v2", "conans", name, version, user, channel, tail @ ..] => {
            let reference = conan::Reference::parse(name, version, user, channel)?;
            return conan_ref_route(r, &reference, tail).await;
        }
        _ => {}
    }
    Ok(not_found("conan"))
}

async fn conan_ref_route(
    r: &Req<'_>,
    reference: &conan::Reference,
    tail: &[&str],
) -> Result<Response, Error> {
    let (ctx, actor, owner) = (r.ctx, r.actor, r.owner);
    let get = r.is(Method::GET);
    let method = r.method.clone();
    match (tail, method) {
        (["latest"], _) if get => ok_json(conan::latest_recipe(ctx, actor, owner, reference).await),
        (["revisions"], _) if get => ok_json(conan::recipe_revisions(ctx, actor, owner, reference).await),
        (["search"], _) if get => {
            let list_only = r
                .query
                .get("list_only")
                .is_some_and(|v| v.eq_ignore_ascii_case("true"));
            ok_json(conan::search_packages(ctx, actor, owner, reference, None, list_only).await)
        }
        ([], Method::DELETE) => {
            conan::delete_recipe(ctx, actor, owner, reference).await?;
            Ok(StatusCode::OK.into_response())
        }
        (["revisions", rrev], Method::DELETE) => {
            conan::delete_recipe_revision(ctx, actor, owner, reference, rrev).await?;
            Ok(StatusCode::OK.into_response())
        }
        (["revisions", rrev, "files"], _) if get => {
            ok_json(conan::files(ctx, actor, owner, reference, rrev, None).await)
        }
        (["revisions", rrev, "files", path @ ..], _) if !path.is_empty() => {
            let path = path.join("/");
            match r.method.clone() {
                Method::PUT => {
                    conan::upload(ctx, actor, owner, reference, rrev, None, &path, &r.body).await?;
                    Ok(created())
                }
                _ if get => file(conan::download(ctx, actor, owner, reference, rrev, None, &path).await),
                _ => Ok(not_found("conan")),
            }
        }
        (["revisions", rrev, "search"], _) if get => {
            let list_only = r
                .query
                .get("list_only")
                .is_some_and(|v| v.eq_ignore_ascii_case("true"));
            ok_json(conan::search_packages(ctx, actor, owner, reference, Some(rrev), list_only).await)
        }
        (["revisions", rrev, "packages"], Method::DELETE) => {
            conan::delete_packages(ctx, actor, owner, reference, rrev, None, None).await?;
            Ok(StatusCode::OK.into_response())
        }
        (["revisions", rrev, "packages", id], Method::DELETE) => {
            conan::delete_packages(ctx, actor, owner, reference, rrev, Some(id), None).await?;
            Ok(StatusCode::OK.into_response())
        }
        (["revisions", rrev, "packages", id, "latest"], _) if get => {
            conan_revision_list(conan::latest_package(ctx, actor, owner, reference, rrev, id).await)
        }
        (["revisions", rrev, "packages", id, "revisions"], _) if get => {
            ok_json(conan::package_revisions(ctx, actor, owner, reference, rrev, id).await)
        }
        (["revisions", rrev, "packages", id, "revisions", prev], Method::DELETE) => {
            conan::delete_packages(ctx, actor, owner, reference, rrev, Some(id), Some(prev)).await?;
            Ok(StatusCode::OK.into_response())
        }
        (["revisions", rrev, "packages", id, "revisions", prev, "files"], _) if get => {
            let package = conan::PackageRef { id, revision: prev };
            ok_json(conan::files(ctx, actor, owner, reference, rrev, Some(package)).await)
        }
        (
            [
                "revisions",
                rrev,
                "packages",
                id,
                "revisions",
                prev,
                "files",
                path @ ..,
            ],
            _,
        ) if !path.is_empty() => {
            let package = conan::PackageRef { id, revision: prev };
            let path = path.join("/");
            match r.method.clone() {
                Method::PUT => {
                    conan::upload(ctx, actor, owner, reference, rrev, Some(package), &path, &r.body).await?;
                    Ok(created())
                }
                _ if get => {
                    file(conan::download(ctx, actor, owner, reference, rrev, Some(package), &path).await)
                }
                _ => Ok(not_found("conan")),
            }
        }
        _ => Ok(not_found("conan")),
    }
}

// ---------------------------------------------------------------------------------------------------
// Conda

async fn conda_route(r: &Req<'_>) -> Result<Response, Error> {
    let (ctx, actor, owner) = (r.ctx, r.actor, r.owner);
    let method = r.method.clone();
    // `[file]` and `[channel, file]` upload; `[subdir, file]` and `[channel, subdir, file]` read.
    match (r.segs.as_slice(), method) {
        ([filename], Method::PUT) => {
            conda::upload(ctx, actor, owner, "", filename, &r.body).await?;
            Ok(created())
        }
        ([channel, filename], Method::PUT) => {
            conda::upload(ctx, actor, owner, channel, filename, &r.body).await?;
            Ok(created())
        }
        ([subdir, name], _) => conda_read(r, "", subdir, name).await,
        ([channel, subdir, name], _) => conda_read(r, channel, subdir, name).await,
        _ => Ok(not_found("conda")),
    }
}

async fn conda_read(r: &Req<'_>, channel: &str, subdir: &str, name: &str) -> Result<Response, Error> {
    let (ctx, actor, owner) = (r.ctx, r.actor, r.owner);
    if matches!(name, "repodata.json" | "current_repodata.json") && r.is(Method::GET) {
        return ok_json(conda::repodata(ctx, actor, owner, channel, subdir).await);
    }
    match r.method.clone() {
        Method::GET | Method::HEAD => file(conda::download(ctx, actor, owner, channel, subdir, name).await),
        Method::DELETE => {
            conda::delete(ctx, actor, owner, channel, subdir, name).await?;
            Ok(no_content())
        }
        _ => Ok(not_found("conda")),
    }
}

// ---------------------------------------------------------------------------------------------------
// CRAN

async fn cran_route(r: &Req<'_>) -> Result<Response, Error> {
    let (ctx, actor, owner) = (r.ctx, r.actor, r.owner);
    let method = r.method.clone();
    match (r.segs.as_slice(), method) {
        (["src"], Method::PUT) => {
            cran::upload(ctx, actor, owner, cran::Kind::Source, &r.body).await?;
            Ok(created())
        }
        (["bin"], Method::PUT) => {
            let kind = cran::Kind::Binary {
                platform: r.query.get("platform").map_or("", String::as_str),
                rversion: r.query.get("rversion").map_or("", String::as_str),
            };
            cran::upload(ctx, actor, owner, kind, &r.body).await?;
            Ok(created())
        }
        (["src", "contrib", name], _) => cran_read(r, cran::Kind::Source, name).await,
        (["bin", platform, "contrib", rversion, name], _) => {
            cran_read(r, cran::Kind::Binary { platform, rversion }, name).await
        }
        _ => Ok(not_found("cran")),
    }
}

async fn cran_read(r: &Req<'_>, kind: cran::Kind<'_>, name: &str) -> Result<Response, Error> {
    let (ctx, actor, owner) = (r.ctx, r.actor, r.owner);
    match (name, r.method.clone()) {
        ("PACKAGES", Method::GET | Method::HEAD) => Ok(text_reply(
            StatusCode::OK,
            "text/plain; charset=utf-8",
            cran::packages_index(ctx, actor, owner, kind).await?,
        )),
        ("PACKAGES.gz", Method::GET | Method::HEAD) => Ok(reply(
            StatusCode::OK,
            "application/gzip",
            cran::packages_index_gz(ctx, actor, owner, kind).await?,
        )),
        (_, Method::GET | Method::HEAD) => file(cran::download(ctx, actor, owner, kind, name).await),
        (_, Method::DELETE) => {
            cran::delete(ctx, actor, owner, kind, name).await?;
            Ok(no_content())
        }
        _ => Ok(not_found("cran")),
    }
}

// ---------------------------------------------------------------------------------------------------
// RubyGems

/// The value of a field of a form body (`a=b&c=d`) or of the query.
fn form_field(r: &Req<'_>, name: &str) -> Option<String> {
    if let Some(v) = r.query.get(name) {
        return Some(v.clone());
    }
    let body = std::str::from_utf8(&r.body).ok()?;
    body.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (decode(&k.replace('+', " "))? == name).then(|| decode(&v.replace('+', " ")))?
    })
}

async fn rubygems_route(r: &Req<'_>) -> Result<Response, Error> {
    let (ctx, actor, owner) = (r.ctx, r.actor, r.owner);
    let get = r.is(Method::GET);
    match (r.segs.as_slice(), r.method.clone()) {
        (["api", "v1", "gems"], Method::POST | Method::PUT) => {
            rubygems::upload(ctx, actor, owner, &r.body).await?;
            Ok(text_reply(
                StatusCode::OK,
                "text/plain; charset=utf-8",
                "Successfully registered gem\n".into(),
            ))
        }
        (["api", "v1", "gems", "yank"], Method::DELETE) => {
            let name = form_field(r, "gem_name").ok_or_else(|| Error::invalid("gem_name", codes::INVALID))?;
            let version =
                form_field(r, "version").ok_or_else(|| Error::invalid("version", codes::INVALID))?;
            let platform = form_field(r, "platform");
            rubygems::yank(ctx, actor, owner, &name, &version, platform.as_deref()).await?;
            Ok(text_reply(
                StatusCode::OK,
                "text/plain; charset=utf-8",
                "Successfully yanked\n".into(),
            ))
        }
        ([file], _)
            if get
                && matches!(
                    *file,
                    "specs.4.8.gz" | "latest_specs.4.8.gz" | "prerelease_specs.4.8.gz"
                ) =>
        {
            let which = match *file {
                "specs.4.8.gz" => rubygems::Specs::All,
                "latest_specs.4.8.gz" => rubygems::Specs::Latest,
                _ => rubygems::Specs::Prerelease,
            };
            Ok(reply(
                StatusCode::OK,
                "application/octet-stream",
                rubygems::specs(ctx, actor, owner, which).await?,
            ))
        }
        (["quick", "Marshal.4.8", file], _) if get => Ok(reply(
            StatusCode::OK,
            "application/octet-stream",
            rubygems::gemspec(ctx, actor, owner, file).await?,
        )),
        (["gems", gem], _) if get => file(rubygems::download(ctx, actor, owner, gem).await),
        _ => Ok(not_found("rubygems")),
    }
}

// ---------------------------------------------------------------------------------------------------
// Chef

async fn chef_route(r: &Req<'_>) -> Result<Response, Error> {
    let (ctx, actor, owner) = (r.ctx, r.actor, r.owner);
    let method = r.method.clone();
    let page = |key: &str, default: usize| r.query.get(key).and_then(|s| s.parse().ok()).unwrap_or(default);
    match (r.segs.as_slice(), method) {
        (["universe"] | ["api", "v1", "universe"], Method::GET | Method::HEAD) => {
            ok_json(chef::universe(ctx, actor, owner).await)
        }
        (["api", "v1", "search" | "cookbooks"], Method::GET | Method::HEAD) => {
            let q = r.query.get("q").map_or("", String::as_str);
            ok_json(chef::search(ctx, actor, owner, q, page("start", 0), page("items", 10)).await)
        }
        (["api", "v1", "cookbooks"], Method::POST) => {
            let uri = chef::publish(ctx, actor, owner, r.header(header::CONTENT_TYPE), &r.body).await?;
            Ok(json_reply(StatusCode::CREATED, &uri))
        }
        (["api", "v1", "cookbooks", name], Method::GET | Method::HEAD) => {
            ok_json(chef::cookbook(ctx, actor, owner, name).await)
        }
        (["api", "v1", "cookbooks", name], Method::DELETE) => {
            chef::delete(ctx, actor, owner, name, None).await?;
            Ok(StatusCode::OK.into_response())
        }
        (["api", "v1", "cookbooks", name, "versions", version], Method::GET | Method::HEAD) => {
            ok_json(chef::version_info(ctx, actor, owner, name, version).await)
        }
        (["api", "v1", "cookbooks", name, "versions", version], Method::DELETE) => {
            chef::delete(ctx, actor, owner, name, Some(version)).await?;
            Ok(StatusCode::OK.into_response())
        }
        (["api", "v1", "cookbooks", name, "versions", version, "download"], Method::GET | Method::HEAD) => {
            file(chef::download(ctx, actor, owner, name, version).await)
        }
        _ => Ok(not_found("chef")),
    }
}

// ---------------------------------------------------------------------------------------------------
// Arch

async fn arch_route(r: &Req<'_>) -> Result<Response, Error> {
    let (ctx, actor, owner) = (r.ctx, r.actor, r.owner);
    match (r.segs.as_slice(), r.method.clone()) {
        ([repository], Method::PUT) => {
            arch::upload(ctx, actor, owner, repository, &r.body).await?;
            Ok(created())
        }
        ([repository, arch_name, filename], Method::GET | Method::HEAD) => {
            match arch::database_kind(filename) {
                Some(with_files) => {
                    let bytes = arch::database(ctx, actor, owner, repository, arch_name, with_files).await?;
                    Ok(reply(StatusCode::OK, "application/gzip", bytes))
                }
                None if filename.ends_with(".sig") => Ok(not_found("arch")),
                None => file(arch::download(ctx, actor, owner, repository, arch_name, filename).await),
            }
        }
        ([repository, name, version, arch_name], Method::DELETE) => {
            arch::delete(ctx, actor, owner, repository, name, version, arch_name).await?;
            Ok(no_content())
        }
        _ => Ok(not_found("arch")),
    }
}

// ---------------------------------------------------------------------------------------------------
// Pub

async fn pub_route(r: &Req<'_>) -> Result<Response, Error> {
    let (ctx, actor, owner) = (r.ctx, r.actor, r.owner);
    let pub_json = |value: Value| reply(StatusCode::OK, "application/vnd.pub.v2+json", value.to_string());
    match (r.segs.as_slice(), r.method.clone()) {
        (["api", "packages", "versions", "new"], Method::GET | Method::HEAD) => {
            Ok(pub_json(pub_dart::new_upload(ctx, actor, owner).await?))
        }
        (["api", "packages", "versions", "newUpload"], Method::POST) => {
            pub_dart::upload(ctx, actor, owner, r.header(header::CONTENT_TYPE), &r.body).await?;
            let mut response = StatusCode::NO_CONTENT.into_response();
            if let Ok(value) = HeaderValue::from_str(&pub_dart::finish_url(ctx, owner)) {
                response.headers_mut().insert(header::LOCATION, value);
            }
            Ok(response)
        }
        (["api", "packages", "versions", "newUploadFinish"], Method::GET | Method::HEAD) => {
            Ok(pub_json(pub_dart::finish()))
        }
        (["api", "packages", name], Method::GET | Method::HEAD) => {
            Ok(pub_json(pub_dart::package(ctx, actor, owner, name).await?))
        }
        (["api", "packages", name, version], Method::GET | Method::HEAD) => Ok(pub_json(
            pub_dart::version(ctx, actor, owner, name, version).await?,
        )),
        (["api", "archives", archive], Method::GET | Method::HEAD) => {
            file(pub_dart::download(ctx, actor, owner, archive).await)
        }
        _ => Ok(not_found("pub")),
    }
}

// ---------------------------------------------------------------------------------------------------
// Swift

fn hex_to_base64(hex: &str) -> Option<String> {
    use base64ct::{Base64, Encoding};
    let bytes: Option<Vec<u8>> = (0..hex.len() / 2)
        .map(|i| u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok())
        .collect();
    Some(Base64::encode_string(&bytes?))
}

async fn swift_route(r: &Req<'_>) -> Result<Response, Error> {
    let (ctx, actor, owner) = (r.ctx, r.actor, r.owner);
    let json_ok = |value: Value| reply(StatusCode::OK, "application/json", value.to_string());
    match (r.segs.as_slice(), r.method.clone()) {
        (["login"], Method::POST) => {
            swift::login(ctx, actor, owner).await?;
            Ok(StatusCode::OK.into_response())
        }
        (["identifiers"], Method::GET | Method::HEAD) => {
            let url = r
                .query
                .get("url")
                .ok_or_else(|| Error::invalid("url", codes::INVALID))?;
            Ok(json_ok(swift::identifiers(ctx, actor, owner, url).await?))
        }
        ([scope, name], Method::GET | Method::HEAD) => {
            Ok(json_ok(swift::releases(ctx, actor, owner, scope, name).await?))
        }
        ([scope, name, version], Method::GET | Method::HEAD) => {
            if let Some(version) = version.strip_suffix(".zip") {
                let download = swift::archive(ctx, actor, owner, scope, name, version).await?;
                let digest = hex_to_base64(&download.file.sha256);
                let mut response = packages_file(download);
                if let Some(value) = digest.and_then(|d| HeaderValue::from_str(&format!("sha-256={d}")).ok())
                {
                    response.headers_mut().insert("digest", value);
                }
                return Ok(response);
            }
            Ok(json_ok(
                swift::release(ctx, actor, owner, scope, name, version).await?,
            ))
        }
        ([scope, name, version], Method::PUT) => {
            swift::publish(
                ctx,
                actor,
                owner,
                scope,
                name,
                version,
                r.header(header::CONTENT_TYPE),
                &r.body,
            )
            .await?;
            let mut response = StatusCode::CREATED.into_response();
            if let Ok(value) = HeaderValue::from_str(&swift::release_url(ctx, owner, scope, name, version)) {
                response.headers_mut().insert(header::LOCATION, value);
            }
            Ok(response)
        }
        ([scope, name, version], Method::DELETE) => {
            swift::delete(ctx, actor, owner, scope, name, version).await?;
            Ok(no_content())
        }
        ([scope, name, version, "Package.swift"], Method::GET | Method::HEAD) => {
            let wanted = r.query.get("swift-version").map(String::as_str);
            let manifest = swift::manifest(ctx, actor, owner, scope, name, version, wanted).await?;
            let mut response = reply(StatusCode::OK, "text/x-swift", manifest.text);
            let base = format!(
                "{}/{scope}/{name}/{version}/Package.swift",
                formats::registry_url(ctx, owner, "swift")
            );
            for (file, swift_version, tools) in &manifest.alternates {
                let mut link =
                    format!("<{base}?swift-version={swift_version}>; rel=\"alternate\"; filename=\"{file}\"");
                if let Some(tools) = tools {
                    link.push_str(&format!("; swift-tools-version=\"{tools}\""));
                }
                if let Ok(value) = HeaderValue::from_str(&link) {
                    response.headers_mut().append(header::LINK, value);
                }
            }
            Ok(response)
        }
        _ => Ok(not_found("swift")),
    }
}

fn packages_file(download: packages::FileDownload) -> Response {
    crate::packages::file_response(download)
}

// ---------------------------------------------------------------------------------------------------
// Vagrant

async fn vagrant_route(r: &Req<'_>) -> Result<Response, Error> {
    let (ctx, actor, owner) = (r.ctx, r.actor, r.owner);
    match (r.segs.as_slice(), r.method.clone()) {
        ([name], Method::GET | Method::HEAD) => ok_json(vagrant::metadata(ctx, actor, owner, name).await),
        ([name, version, provider], Method::PUT) => {
            vagrant::upload(ctx, actor, owner, name, version, provider, &r.body).await?;
            Ok(created())
        }
        ([name, version, filename], Method::GET | Method::HEAD) => {
            file(vagrant::download(ctx, actor, owner, name, version, filename).await)
        }
        ([name, version, provider], Method::DELETE) => {
            vagrant::delete(ctx, actor, owner, name, version, provider).await?;
            Ok(no_content())
        }
        _ => Ok(not_found("vagrant")),
    }
}
