//! Pagination the Gitea way (`page`, `limit`, `Link`, `X-Total-Count`) over the cursor lists of the
//! services.
//!
//! The services paginate by cursor and never count an unbounded set. For `page=N` the adapter walks the
//! cursors of pages 1 to N (at most [`MAX_PAGE`] pages, each a bounded service call), and learns the total
//! by looking at most [`LOOKAHEAD_PAGES`] pages beyond the requested one. When the end is not reached
//! within that budget `X-Total-Count` and the `last` link are left out; `next` is always right.
//!
//! `limit` is at most [`MAX_RESPONSE_ITEMS`] (Gitea's `max_response_items`) and defaults to
//! [`DEFAULT_PAGING_NUM`]; the descriptions of `/settings/api` say the same.

use std::future::Future;

use axum::extract::{FromRequestParts, OriginalUri};
use cove_core::{Error, Page, PageRequest};
use http::request::Parts;
use http::{HeaderValue, header};
use serde::Serialize;

use crate::Api;
use crate::error::{ApiError, ApiResult};
use crate::params::Params;

/// The page size when none is asked for.
pub const DEFAULT_PAGING_NUM: u32 = 30;
/// The largest page size.
pub const MAX_RESPONSE_ITEMS: u32 = 50;
/// The deepest page a request may ask for.
pub const MAX_PAGE: u32 = 200;
/// How many pages beyond the requested one are looked at to learn the total.
pub const LOOKAHEAD_PAGES: u32 = 10;

/// The page a request asked for, with what is needed to write the headers.
#[derive(Clone, Debug)]
pub(crate) struct PageCx {
    pub(crate) page: u32,
    pub(crate) limit: u32,
    base: String,
    path: String,
    query: Vec<(String, String)>,
}

impl FromRequestParts<Api> for PageCx {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, api: &Api) -> Result<Self, Self::Rejection> {
        let params = Params::from_request_parts(parts, api).await?;
        let page = params.number("page")?.unwrap_or(1).max(1);
        let limit = params
            .number("limit")?
            .filter(|limit| *limit > 0)
            .map_or(DEFAULT_PAGING_NUM, |limit| {
                u32::try_from(limit)
                    .unwrap_or(MAX_RESPONSE_ITEMS)
                    .min(MAX_RESPONSE_ITEMS)
            });
        let page = u32::try_from(page).unwrap_or(u32::MAX);
        if page > MAX_PAGE {
            return Err(ApiError::invalid("page", "out_of_range"));
        }
        let original = parts
            .extensions
            .get::<OriginalUri>()
            .map(|OriginalUri(uri)| uri.path().to_owned())
            .unwrap_or_else(|| parts.uri.path().to_owned());
        Ok(PageCx {
            page,
            limit,
            base: api.base(),
            path: original,
            query: params.0,
        })
    }
}

/// A page of a list with what is known about the whole list.
#[derive(Debug)]
pub(crate) struct Listed<T> {
    pub(crate) items: Vec<T>,
    /// The number of items of the whole list, when the end was reached.
    pub(crate) total: Option<u64>,
    pub(crate) has_more: bool,
}

impl<T> Listed<T> {
    /// Changes the items, keeping the counts.
    pub(crate) fn map<U>(self, change: impl FnMut(T) -> U) -> Listed<U> {
        Listed {
            items: self.items.into_iter().map(change).collect(),
            total: self.total,
            has_more: self.has_more,
        }
    }
}

impl PageCx {
    /// Fetches the requested page of a cursor list: `fetch` is called with the page request of each page
    /// in turn.
    pub(crate) async fn collect<T, F, Fut>(&self, mut fetch: F) -> Result<Listed<T>, Error>
    where
        F: FnMut(PageRequest) -> Fut,
        Fut: Future<Output = Result<Page<T>, Error>>,
    {
        let mut cursor = None;
        let mut before: u64 = 0;
        for _ in 1..self.page {
            let request = PageRequest {
                cursor: cursor.take(),
                limit: Some(self.limit),
            };
            let page = fetch(request).await?;
            before += page.items.len() as u64;
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => {
                    return Ok(Listed {
                        items: Vec::new(),
                        total: Some(before),
                        has_more: false,
                    });
                }
            }
        }
        let page = fetch(PageRequest {
            cursor: cursor.take(),
            limit: Some(self.limit),
        })
        .await?;
        let shown = page.items.len() as u64;
        let has_more = page.next_cursor.is_some();
        let mut total = None;
        match page.next_cursor {
            None => total = Some(before + shown),
            Some(mut next) => {
                let mut counted = before + shown;
                for _ in 0..LOOKAHEAD_PAGES {
                    let ahead = fetch(PageRequest {
                        cursor: Some(next),
                        limit: Some(MAX_RESPONSE_ITEMS),
                    })
                    .await?;
                    counted += ahead.items.len() as u64;
                    match ahead.next_cursor {
                        Some(more) => next = more,
                        None => {
                            total = Some(counted);
                            break;
                        }
                    }
                }
            }
        }
        Ok(Listed {
            items: page.items,
            total,
            has_more,
        })
    }

    fn link(&self, page: u32) -> String {
        let mut pairs: Vec<(&str, String)> = self
            .query
            .iter()
            .filter(|(key, _)| key != "page" && key != "access_token" && key != "token")
            .map(|(key, value)| (key.as_str(), value.clone()))
            .collect();
        pairs.push(("page", page.to_string()));
        let query = serde_urlencoded::to_string(&pairs).unwrap_or_default();
        format!("{}{}?{query}", self.base, self.path)
    }

    /// The JSON response of a list with its pagination headers.
    pub(crate) fn respond<T: Serialize>(&self, listed: Listed<T>) -> ApiResult {
        self.respond_with(listed, |items| items)
    }

    /// The same for a list that Gitea wraps in an object (`{"ok": true, "data": [...]}`): `wrap` builds the
    /// body from the items.
    pub(crate) fn respond_with<T, V: Serialize>(
        &self,
        listed: Listed<T>,
        wrap: impl FnOnce(Vec<T>) -> V,
    ) -> ApiResult {
        let mut links = Vec::new();
        if listed.has_more {
            links.push(format!("<{}>; rel=\"next\"", self.link(self.page + 1)));
        }
        if let Some(total) = listed.total {
            let last = u32::try_from(total.div_ceil(u64::from(self.limit)).max(1)).unwrap_or(u32::MAX);
            if listed.has_more {
                links.push(format!("<{}>; rel=\"last\"", self.link(last)));
            }
            if self.page > 1 {
                links.push(format!("<{}>; rel=\"first\"", self.link(1)));
                links.push(format!("<{}>; rel=\"prev\"", self.link(self.page - 1)));
            }
        } else if self.page > 1 {
            links.push(format!("<{}>; rel=\"first\"", self.link(1)));
            links.push(format!("<{}>; rel=\"prev\"", self.link(self.page - 1)));
        }
        let mut response = crate::routes::json(&wrap(listed.items));
        let headers = response.headers_mut();
        let mut exposed = vec!["Link"];
        if !links.is_empty()
            && let Ok(value) = HeaderValue::from_str(&links.join(", "))
        {
            headers.insert(header::LINK, value);
        }
        if let Some(total) = listed.total {
            headers.insert("x-total-count", HeaderValue::from(total));
            exposed.push("X-Total-Count");
        }
        if let Ok(value) = HeaderValue::from_str(&exposed.join(", ")) {
            headers.insert(header::ACCESS_CONTROL_EXPOSE_HEADERS, value);
        }
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cove_core::Cursor;

    fn cx(page: u32, limit: u32) -> PageCx {
        PageCx {
            page,
            limit,
            base: "http://forge.test".to_owned(),
            path: "/api/v1/user/repos".to_owned(),
            query: vec![
                ("limit".to_owned(), limit.to_string()),
                ("q".to_owned(), "a b".to_owned()),
            ],
        }
    }

    /// A list of `n` numbers served the way a service does: cursors are positions.
    fn serve(n: u32) -> impl FnMut(PageRequest) -> std::future::Ready<Result<Page<u32>, Error>> {
        move |request: PageRequest| {
            let start: u32 = request
                .cursor
                .as_ref()
                .map(|c| c.as_str().parse().unwrap_or(0))
                .unwrap_or(0);
            let limit = request.limit();
            let end = (start + limit).min(n);
            let next = (end < n).then(|| Cursor::from(end.to_string()));
            std::future::ready(Ok(Page {
                items: (start..end).collect(),
                next_cursor: next,
            }))
        }
    }

    #[tokio::test]
    async fn pages_are_cut_and_counted() {
        let listed = cx(2, 10).collect(serve(25)).await.unwrap();
        assert_eq!(listed.items, (10..20).collect::<Vec<_>>());
        assert_eq!(listed.total, Some(25));
        assert!(listed.has_more);

        let last = cx(3, 10).collect(serve(25)).await.unwrap();
        assert_eq!(last.items, (20..25).collect::<Vec<_>>());
        assert_eq!(last.total, Some(25));
        assert!(!last.has_more);

        let beyond = cx(9, 10).collect(serve(25)).await.unwrap();
        assert!(beyond.items.is_empty());
        assert_eq!(beyond.total, Some(25));
    }

    #[tokio::test]
    async fn a_total_beyond_the_lookahead_is_left_out() {
        let listed = cx(1, 1).collect(serve(2000)).await.unwrap();
        assert_eq!(listed.items, [0]);
        assert_eq!(listed.total, None);
        assert!(listed.has_more);
    }

    #[tokio::test]
    async fn the_headers_follow_gitea() {
        let listed = cx(2, 10).collect(serve(25)).await.unwrap();
        let response = cx(2, 10).respond(listed).unwrap();
        assert_eq!(response.headers()["x-total-count"], "25");
        let link = response.headers()[header::LINK].to_str().unwrap();
        assert!(link.contains("page=3>; rel=\"next\""), "{link}");
        assert!(link.contains("page=3>; rel=\"last\""), "{link}");
        assert!(link.contains("page=1>; rel=\"first\""), "{link}");
        assert!(link.contains("page=1>; rel=\"prev\""), "{link}");
        assert!(link.contains("q=a+b"), "{link}");
    }
}
