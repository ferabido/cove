//! The registry of implemented operations: one place that lists what the API serves, builds the router from
//! it and feeds the generated description ([`crate::openapi`]).
//!
//! Every operation is registered with Gitea's path (`/repos/{owner}/{repo}`) and a method, and must exist in
//! the vendored description of Gitea ([`crate::gitea`]): an operation Gitea does not have cannot be
//! registered (the unit test of this module fails), so the API stays a subset of Gitea's.

use std::collections::BTreeMap;

use axum::Router;
use axum::handler::Handler;
use axum::routing::{MethodRouter, any, delete, get, patch, post, put};

use crate::error::ApiError;
use crate::{API_PREFIX, Api, auth, gitea, openapi, routes};

/// Path parameters that take the rest of the path, slashes included (Gitea's `*` routes).
const WILDCARDS: &[&str] = &["filepath", "branch", "ref", "head", "basehead"];

/// One implemented operation.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Operation {
    /// `get`, `post`, `put`, `patch` or `delete`.
    pub method: &'static str,
    /// The path as in Gitea's description, without `/api/v1` (`/repos/{owner}/{repo}`).
    pub path: &'static str,
    /// Gitea's operation id (`repoGet`).
    pub operation_id: String,
}

/// Collects routes; handlers register through it.
#[derive(Default)]
pub(crate) struct Routes {
    operations: Vec<(&'static str, &'static str)>,
    by_path: BTreeMap<String, MethodRouter<Api>>,
}

impl Routes {
    fn add(&mut self, method: &'static str, path: &'static str, route: MethodRouter<Api>) {
        self.operations.push((method, path));
        // The router names a parameter once per position: `/pulls/{base}/{head}` shares its first
        // parameter with `/pulls/{index}/commits`.
        let mut axum_path = format!(
            "{API_PREFIX}{}",
            path.replace("/pulls/{base}/", "/pulls/{index}/").replace(
                "/repos/{template_owner}/{template_repo}/",
                "/repos/{owner}/{repo}/"
            )
        );
        // A wildcard takes the rest of the path, so only a last segment can be one (a revision before
        // `/status` is a single segment: a branch with a slash must be percent-encoded there).
        for name in WILDCARDS {
            if let Some(head) = axum_path.strip_suffix(&format!("/{{{name}}}")) {
                axum_path = format!("{head}/{{*{name}}}");
            }
        }
        let merged = match self.by_path.remove(&axum_path) {
            Some(existing) => existing.merge(route),
            None => route,
        };
        self.by_path.insert(axum_path, merged);
    }

    /// Lists an operation that another route serves: `/pulls/{index}.{diffType}` is answered by the handler
    /// of `/pulls/{index}`, which looks at the suffix (the router cannot name two parameters in a segment).
    pub(crate) fn alias(&mut self, method: &'static str, path: &'static str) {
        self.operations.push((method, path));
    }

    pub(crate) fn get<H, T>(&mut self, path: &'static str, handler: H)
    where
        H: Handler<T, Api>,
        T: 'static,
    {
        self.add("get", path, get(handler));
    }

    pub(crate) fn post<H, T>(&mut self, path: &'static str, handler: H)
    where
        H: Handler<T, Api>,
        T: 'static,
    {
        self.add("post", path, post(handler));
    }

    pub(crate) fn put<H, T>(&mut self, path: &'static str, handler: H)
    where
        H: Handler<T, Api>,
        T: 'static,
    {
        self.add("put", path, put(handler));
    }

    pub(crate) fn patch<H, T>(&mut self, path: &'static str, handler: H)
    where
        H: Handler<T, Api>,
        T: 'static,
    {
        self.add("patch", path, patch(handler));
    }

    pub(crate) fn delete<H, T>(&mut self, path: &'static str, handler: H)
    where
        H: Handler<T, Api>,
        T: 'static,
    {
        self.add("delete", path, delete(handler));
    }
}

fn collect() -> Routes {
    let mut routes = Routes::default();
    routes::register(&mut routes);
    routes
}

/// The implemented operations, sorted by path and method.
pub(crate) fn operations() -> Vec<Operation> {
    let mut list: Vec<Operation> = collect()
        .operations
        .into_iter()
        .map(|(method, path)| Operation {
            method,
            path,
            operation_id: gitea::operation(method, path)
                .and_then(|op| op.get("operationId"))
                .and_then(|id| id.as_str())
                .map_or_else(
                    || format!("{method} {path} is not in Gitea's description"),
                    str::to_owned,
                ),
        })
        .collect();
    list.sort_by(|a, b| (a.path, a.method).cmp(&(b.path, b.method)));
    list
}

/// The router: the operations, the description and its viewer, a JSON `404` for the rest of `/api/v1`, all
/// behind the authentication layer.
pub(crate) fn build(api: Api) -> Router {
    let mut router: Router<Api> = Router::new();
    for (path, route) in collect().by_path {
        router = router.route(&path, route);
    }
    let router = router
        .route("/api/swagger", get(openapi::viewer))
        .route("/swagger.v1.json", get(openapi::document))
        .route(&format!("{API_PREFIX}/swagger.json"), get(openapi::document))
        .route(&format!("{API_PREFIX}/{{*rest}}"), any(not_found));
    router
        .layer(axum::middleware::from_fn_with_state(api.clone(), auth::layer))
        .with_state(api)
}

async fn not_found() -> ApiError {
    ApiError::not_found()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_operation_is_in_gitea_s_description() {
        let all = operations();
        assert!(!all.is_empty());
        for op in &all {
            assert!(
                gitea::operation(op.method, op.path).is_some(),
                "{} {} is not in Gitea's description",
                op.method,
                op.path
            );
        }
        let mut seen = std::collections::BTreeSet::new();
        for op in &all {
            assert!(
                seen.insert((op.method, op.path)),
                "{} {} registered twice",
                op.method,
                op.path
            );
        }
    }

    #[test]
    fn the_generated_description_covers_the_operations() {
        let doc = openapi::document_value("http://forge.test");
        for op in operations() {
            assert!(
                doc["paths"][op.path][op.method].is_object(),
                "{} {}",
                op.method,
                op.path
            );
        }
    }
}
