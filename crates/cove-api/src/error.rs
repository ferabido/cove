//! Gitea's error format: `{"message": "...", "url": "<base>/api/swagger"}` with the status Gitea uses.
//!
//! | Service error | Status |
//! |---|---|
//! | `NotFound` | 404 |
//! | `Unauthenticated` | 401 |
//! | `Forbidden` | 403 |
//! | `Invalid` | 422 (`message` lists `field: code`) |
//! | `Conflict`: archived repository | 423 |
//! | `Conflict`: anything else | 409 |
//! | `RateLimited` | 429 with `Retry-After` |
//! | `DeadlineExceeded` | 503 |
//! | `Internal` | 500, no detail |
//!
//! A malformed request (bad JSON, bad path parameter) is 400. The body is finished by the layer of the
//! router, which knows the base URL: handlers only produce an [`ApiError`].

use std::fmt;
use std::time::Duration;

use axum::response::{IntoResponse, Response};
use cove_core::Error;
use cove_core::codes;
use http::{HeaderValue, StatusCode, header};

/// An error of a request, to be answered in Gitea's format.
#[derive(Debug, Clone)]
pub struct ApiError {
    status: StatusCode,
    message: String,
    retry_after: Option<Duration>,
}

/// What the router's layer turns into the JSON body (it adds the `url`).
#[derive(Clone, Debug)]
pub(crate) struct ErrorInfo {
    pub(crate) message: String,
}

impl ApiError {
    /// An error with a status and a message.
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            retry_after: None,
        }
    }

    /// 400: the request itself is malformed.
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    /// 404.
    pub fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "The target couldn't be found.")
    }

    /// 422 for one invalid field.
    pub fn invalid(field: &str, code: &str) -> Self {
        Self::new(StatusCode::UNPROCESSABLE_ENTITY, format!("{field}: {code}"))
    }

    /// The status.
    pub fn status(&self) -> StatusCode {
        self.status
    }

    /// The message.
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.status.as_u16(), self.message)
    }
}

impl From<Error> for ApiError {
    fn from(error: Error) -> Self {
        match error {
            Error::NotFound => Self::not_found(),
            Error::Unauthenticated => Self::new(StatusCode::UNAUTHORIZED, "authentication required"),
            Error::Forbidden => Self::new(StatusCode::FORBIDDEN, "forbidden"),
            Error::Invalid { fields } => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                fields
                    .iter()
                    .map(|f| format!("{}: {}", f.field, f.code))
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            Error::Conflict {
                code: codes::REPOSITORY_ARCHIVED,
            } => Self::new(StatusCode::LOCKED, "the repository is archived"),
            Error::Conflict {
                code: codes::REPOSITORY_IS_MIRROR,
            } => Self::new(StatusCode::LOCKED, "the repository is a mirror"),
            // A remote that cannot be reached, refuses the login or is no repository: Gitea answers 422.
            Error::Conflict { code } if code.starts_with("remote_") => {
                Self::new(StatusCode::UNPROCESSABLE_ENTITY, code)
            }
            Error::Conflict { code } => Self::new(StatusCode::CONFLICT, code),
            Error::DeadlineExceeded => Self::new(StatusCode::SERVICE_UNAVAILABLE, "busy, try again"),
            Error::RateLimited { retry_after } => Self {
                status: StatusCode::TOO_MANY_REQUESTS,
                message: "too many requests".to_owned(),
                retry_after: Some(retry_after),
            },
            // `Error` is non-exhaustive: whatever else is a fault of the server (logged where it happened).
            _ => Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error"),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut response = Response::new(axum::body::Body::empty());
        *response.status_mut() = self.status;
        if let Some(wait) = self.retry_after
            && let Ok(value) = HeaderValue::from_str(&wait.as_secs().max(1).to_string())
        {
            response.headers_mut().insert(header::RETRY_AFTER, value);
        }
        response.extensions_mut().insert(ErrorInfo {
            message: self.message,
        });
        response
    }
}

/// The result type of handlers.
pub type ApiResult<T = Response> = Result<T, ApiError>;

/// Turns an [`ErrorInfo`] in the response's extensions into Gitea's JSON body, and answers a bare `404`
/// or `405` of the router in the same form.
pub(crate) fn finish(api: &crate::Api, mut response: Response) -> Response {
    let message = match response.extensions_mut().remove::<ErrorInfo>() {
        Some(info) => info.message,
        None => match response.status() {
            StatusCode::METHOD_NOT_ALLOWED => "method not allowed".to_owned(),
            _ => return response,
        },
    };
    let body = serde_json::json!({
        "message": message,
        "url": format!("{}/api/swagger", api.base()),
    });
    let (mut parts, _) = response.into_parts();
    parts.headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json;charset=utf-8"),
    );
    parts.headers.remove(header::CONTENT_LENGTH);
    Response::from_parts(parts, axum::body::Body::from(body.to_string()))
}
