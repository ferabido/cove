//! The preferences of the signed-in user (E04.7): their language setting comes before the cookie and
//! `Accept-Language`, and their theme sets `data-theme` on the root element. The layer runs behind the
//! session layer (it needs the viewer) and costs one query for a signed-in user, none for anonymous ones.

use axum::extract::{FromRequestParts, Request, State};
use axum::http::{HeaderValue, header};
use axum::middleware::Next;
use axum::response::Response;
use cove_auth_web::Viewer;
use cove_core::Ctx;
use cove_core::users::{self, Theme, UserRef};

use crate::i18n::{self, Locale};

tokio::task_local! {
    static THEME: Theme;
}

/// The attribute for the `<html>` element: ` data-theme="dark"`, ` data-theme="light"`, or nothing (the
/// theme follows the system).
pub fn theme_attribute() -> &'static str {
    match THEME.try_with(|t| *t).unwrap_or_default() {
        Theme::System => "",
        Theme::Light => " data-theme=\"light\"",
        Theme::Dark => " data-theme=\"dark\"",
    }
}

/// Middleware: applies the user's preferences to the rest of the request.
pub(crate) async fn layer(State(ctx): State<Ctx>, request: Request, next: Next) -> Response {
    let (mut parts, body) = request.into_parts();
    let preferences = match Viewer::from_request_parts(&mut parts, &()).await {
        Ok(viewer) => match viewer.user_id() {
            Some(id) => users::get_preferences(&ctx, viewer.actor(), UserRef::Id(id))
                .await
                .ok(),
            None => None,
        },
        Err(_) => None,
    };
    let request = Request::from_parts(parts, body);
    let Some(preferences) = preferences else {
        return next.run(request).await;
    };
    let locale = preferences.language.as_deref().and_then(Locale::from_tag);
    let run = THEME.scope(preferences.theme, next.run(request));
    let mut response = match locale {
        Some(locale) => i18n::with_locale(locale, run).await,
        None => run.await,
    };
    if let Some(locale) = locale {
        response
            .headers_mut()
            .insert(header::CONTENT_LANGUAGE, HeaderValue::from_static(locale.code()));
    }
    response
}
