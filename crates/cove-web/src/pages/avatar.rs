//! Avatars `/-/avatar/{name}`: the uploaded picture (re-encoded PNG) or, by default, an identicon: a
//! symmetric 5x5 pattern drawn from a hash of the user name, as an SVG. Public like profiles; served
//! outside the session layer so that avatars never set cookies.

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use cove_core::users::{self, UserRef};
use cove_core::{Actor, Ctx, Error};

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/-/avatar/{name}", get(serve))
        .route("/-/repo-avatar/{owner}/{name}", get(serve_repository))
        // Gitea's shapes (E18.10): by name and size, and by a hash that the migrated pictures do not
        // carry, which gets the identicon of that hash.
        .route("/user/avatar/{name}/{size}", get(gitea_by_name))
        .route("/avatar/{hash}", get(gitea_by_hash))
        .route("/avatars/{hash}", get(gitea_by_hash))
}

/// The URL of a user's avatar; `version` (the upload time) changes it when the picture changes.
pub(crate) fn url(name: &str, version: Option<i64>) -> String {
    match version {
        Some(version) => format!("/-/avatar/{name}?v={version}"),
        None => format!("/-/avatar/{name}"),
    }
}

async fn gitea_by_name(Path((name, _size)): Path<(String, String)>) -> Response {
    axum::response::Redirect::temporary(&url(&name, None)).into_response()
}

async fn gitea_by_hash(Path(hash): Path<String>) -> Response {
    let hash: String = hash
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(64)
        .collect();
    (
        [
            (header::CONTENT_TYPE, "image/svg+xml"),
            (header::CACHE_CONTROL, "public, max-age=300"),
        ],
        identicon(&hash.to_lowercase()),
    )
        .into_response()
}

async fn serve(State(ctx): State<Ctx>, Path(name): Path<String>) -> Response {
    let cache = (header::CACHE_CONTROL, "public, max-age=300");
    match users::avatar(&ctx, &Actor::Anonymous, UserRef::Name(name.clone())).await {
        Ok(Some(avatar)) => (
            [
                (header::CONTENT_TYPE, avatar.content_type),
                (cache.0, cache.1.to_owned()),
            ],
            avatar.data,
        )
            .into_response(),
        Ok(None) => (
            [(header::CONTENT_TYPE, "image/svg+xml"), cache],
            identicon(&name.to_lowercase()),
        )
            .into_response(),
        Err(Error::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => {
            tracing::error!(%error, "cannot read an avatar");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// The picture of a repository (`POST /repos/{owner}/{repo}/avatar`); `404` for a repository without one
/// or one the public may not see.
async fn serve_repository(State(ctx): State<Ctx>, Path((owner, name)): Path<(String, String)>) -> Response {
    let target = cove_core::repos::RepoRef::name(owner, name);
    match cove_core::repos::repository_avatar(&ctx, &Actor::Anonymous, target).await {
        Ok(Some(avatar)) => (
            [
                (header::CONTENT_TYPE, avatar.content_type),
                (header::CACHE_CONTROL, "public, max-age=300".to_owned()),
            ],
            avatar.data,
        )
            .into_response(),
        Ok(None) | Err(Error::NotFound | Error::Unauthenticated | Error::Forbidden) => {
            StatusCode::NOT_FOUND.into_response()
        }
        Err(error) => {
            tracing::error!(%error, "cannot read a repository avatar");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// 16 bytes derived from `seed`: FNV-1a, then a splitmix64 sequence. Stable across versions, which a
/// std hasher is not; nothing here is secret.
fn pseudo_random_bytes(seed: &str) -> [u8; 16] {
    let mut state = seed.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    let mut out = [0u8; 16];
    for chunk in out.chunks_mut(8) {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        chunk.copy_from_slice(&(z ^ (z >> 31)).to_le_bytes());
    }
    out
}

/// The identicon of `seed`: the same seed always gives the same picture.
pub(crate) fn identicon(seed: &str) -> String {
    let hash = pseudo_random_bytes(seed);
    let hue = (u32::from(hash[0]) * 360 / 256) % 360;
    let mut svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 5 5\" shape-rendering=\"crispEdges\">\
         <rect width=\"5\" height=\"5\" fill=\"hsl({hue} 25% 94%)\"/>\
         <g fill=\"hsl({hue} 55% 45%)\">"
    );
    // Three columns decide, the other two mirror them.
    for y in 0..5usize {
        for x in 0..3usize {
            if hash[1 + y * 3 + x].is_multiple_of(2) {
                svg.push_str(&format!("<rect x=\"{x}\" y=\"{y}\" width=\"1\" height=\"1\"/>"));
                if x < 2 {
                    svg.push_str(&format!(
                        "<rect x=\"{}\" y=\"{y}\" width=\"1\" height=\"1\"/>",
                        4 - x
                    ));
                }
            }
        }
    }
    svg.push_str("</g></svg>");
    svg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_identicon_is_stable_and_differs_between_names() {
        assert_eq!(identicon("alice"), identicon("alice"));
        assert_ne!(identicon("alice"), identicon("bob"));
        assert!(identicon("alice").starts_with("<svg"));
    }
}
