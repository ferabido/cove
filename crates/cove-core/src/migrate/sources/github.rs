//! GitHub through the REST API v3 (E18.7): github.com (`api.github.com`) and GitHub Enterprise Server
//! (`<host>/api/v3`). Pull requests, comments and releases come from the same list endpoints; the
//! `/issues` list also holds pull requests, which are skipped there. GraphQL is not used: everything copied
//! here is in the REST API.

use serde_json::Value;

use crate::auth_sources::BoxFuture;
use crate::migrate::api::{ApiClient, TokenStyle};
use crate::migrate::model::*;
use crate::migrate::source::*;

/// A GitHub source.
pub(crate) struct GithubSource {
    client: ApiClient,
    /// `https://api.github.com/repos/owner/name`.
    repo: String,
    page_size: usize,
}

/// The API root for a web address: `api.github.com` for github.com, else `<origin>/api/v3`.
pub(crate) fn api_root(base: &str) -> String {
    let base = base.trim_end_matches('/');
    match url::Url::parse(base)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
    {
        Some(host) if host == "github.com" || host == "www.github.com" => "https://api.github.com".to_owned(),
        _ => format!("{base}/api/v3"),
    }
}

impl GithubSource {
    pub(crate) fn new(client: ApiClient, base: &str, path: &str, page_size: usize) -> Self {
        Self {
            client,
            repo: format!("{}/repos/{}", api_root(base), path.trim_matches('/')),
            page_size,
        }
    }

    async fn list(&self, what: &str, query: &str, page: u32) -> Result<Vec<Value>, SrcError> {
        let query = if query.is_empty() {
            String::new()
        } else {
            format!("{query}&")
        };
        let url = format!(
            "{}/{what}?{query}per_page={}&page={page}",
            self.repo, self.page_size
        );
        Ok(array(&self.client.json(&url).await?))
    }
}

fn item(v: &Value) -> SrcItem {
    SrcItem {
        number: int(v, "number"),
        title: text(v, "title"),
        body: text(v, "body"),
        author: user(v.get("user"), "login", "name"),
        closed: text(v, "state") == "closed",
        created_at: time(v, "created_at"),
        updated_at: time(v, "updated_at"),
        closed_at: time(v, "closed_at"),
        labels: array(v.get("labels").unwrap_or(&Value::Null))
            .iter()
            .map(|l| text(l, "name"))
            .filter(|n| !n.is_empty())
            .collect(),
        milestone: v
            .get("milestone")
            .filter(|m| !m.is_null())
            .map(|m| text(m, "title"))
            .filter(|t| !t.is_empty()),
        assignees: users(v.get("assignees"), "login", "name"),
    }
}

impl Source for GithubSource {
    fn page_size(&self) -> usize {
        self.page_size
    }

    fn repository(&self) -> BoxFuture<'_, Result<SrcRepo, SrcError>> {
        Box::pin(async move {
            let v = self.client.json(&self.repo).await?;
            Ok(SrcRepo {
                description: text(&v, "description"),
                default_branch: text(&v, "default_branch"),
                clone_url: text(&v, "clone_url"),
                private: flag(&v, "private"),
            })
        })
    }

    fn labels(&self, page: u32) -> BoxFuture<'_, Result<Vec<SrcLabel>, SrcError>> {
        Box::pin(async move {
            Ok(self
                .list("labels", "", page)
                .await?
                .iter()
                .map(|l| SrcLabel {
                    name: text(l, "name"),
                    color: text(l, "color"),
                    description: text(l, "description"),
                    exclusive: false,
                })
                .collect())
        })
    }

    fn milestones(&self, page: u32) -> BoxFuture<'_, Result<Vec<SrcMilestone>, SrcError>> {
        Box::pin(async move {
            Ok(self
                .list("milestones", "state=all&sort=due_on&direction=asc", page)
                .await?
                .iter()
                .map(|m| SrcMilestone {
                    title: text(m, "title"),
                    description: text(m, "description"),
                    closed: text(m, "state") == "closed",
                    due: time(m, "due_on"),
                    created_at: time(m, "created_at"),
                    closed_at: time(m, "closed_at"),
                })
                .collect())
        })
    }

    fn issues(&self, page: u32) -> BoxFuture<'_, Result<Vec<SrcItem>, SrcError>> {
        Box::pin(async move {
            // The page is as long as the source's, pull requests included: the runner needs the length of
            // the page, not of what is left after the filter, so a skipped entry is kept as an empty
            // placeholder (number 0) and dropped by the runner.
            Ok(self
                .list("issues", "state=all&sort=created&direction=asc", page)
                .await?
                .iter()
                .map(|v| {
                    if v.get("pull_request").is_some() {
                        SrcItem::default()
                    } else {
                        item(v)
                    }
                })
                .collect())
        })
    }

    fn pulls(&self, page: u32) -> BoxFuture<'_, Result<Vec<SrcPull>, SrcError>> {
        Box::pin(async move {
            Ok(self
                .list("pulls", "state=all&sort=created&direction=asc", page)
                .await?
                .iter()
                .map(|v| {
                    let head = v.get("head").cloned().unwrap_or(Value::Null);
                    let base = v.get("base").cloned().unwrap_or(Value::Null);
                    let merged_at = time(v, "merged_at");
                    let mut shared = item(v);
                    if merged_at.is_some() {
                        shared.closed = true;
                    }
                    SrcPull {
                        merged: merged_at.is_some(),
                        merged_at,
                        merged_by: user(v.get("merged_by"), "login", "name"),
                        merge_commit: Some(text(v, "merge_commit_sha")).filter(|s| !s.is_empty()),
                        head_branch: text(&head, "ref"),
                        head_sha: text(&head, "sha"),
                        base_branch: text(&base, "ref"),
                        base_sha: text(&base, "sha"),
                        draft: flag(v, "draft"),
                        item: shared,
                    }
                })
                .collect())
        })
    }

    fn comments(
        &self,
        _kind: ItemKind,
        number: i64,
        page: u32,
    ) -> BoxFuture<'_, Result<Vec<SrcComment>, SrcError>> {
        Box::pin(async move {
            Ok(self
                .list(&format!("issues/{number}/comments"), "", page)
                .await?
                .iter()
                .map(|c| SrcComment {
                    id: id_text(c, "id"),
                    author: user(c.get("user"), "login", "name"),
                    body: text(c, "body"),
                    created_at: time(c, "created_at"),
                    updated_at: time(c, "updated_at"),
                })
                .collect())
        })
    }

    fn releases(&self, page: u32) -> BoxFuture<'_, Result<Vec<SrcRelease>, SrcError>> {
        Box::pin(async move {
            Ok(self
                .list("releases", "", page)
                .await?
                .iter()
                .map(|r| SrcRelease {
                    id: id_text(r, "id"),
                    tag: text(r, "tag_name"),
                    target: text(r, "target_commitish"),
                    title: text(r, "name"),
                    body: text(r, "body"),
                    draft: flag(r, "draft"),
                    prerelease: flag(r, "prerelease"),
                    author: user(r.get("author"), "login", "name"),
                    created_at: time(r, "created_at"),
                    published_at: time(r, "published_at"),
                    assets: array(r.get("assets").unwrap_or(&Value::Null))
                        .iter()
                        .map(|a| SrcAsset {
                            id: id_text(a, "id"),
                            name: text(a, "name"),
                            content_type: text(a, "content_type"),
                            size: u64::try_from(int(a, "size")).unwrap_or(0),
                            // The API URL works for private repositories; it answers a redirect to the file.
                            url: text(a, "url"),
                            api_download: true,
                        })
                        .collect(),
                })
                .collect())
        })
    }

    fn asset(&self, asset: &SrcAsset, max_bytes: usize) -> BoxFuture<'_, Result<Vec<u8>, SrcError>> {
        let url = asset.url.clone();
        let api = asset.api_download;
        Box::pin(async move { self.client.download(&url, api, max_bytes).await })
    }
}

pub(crate) fn client(ctx: &crate::ctx::Ctx, base: &str, token: String) -> Result<ApiClient, SrcError> {
    ApiClient::new(
        ctx,
        &api_root(base),
        token,
        TokenStyle::Bearer,
        "application/vnd.github+json",
    )
}

#[cfg(test)]
mod tests {
    use super::api_root;

    #[test]
    fn github_com_has_its_own_api_host_and_enterprise_a_path() {
        assert_eq!(api_root("https://github.com"), "https://api.github.com");
        assert_eq!(api_root("https://github.com/"), "https://api.github.com");
        assert_eq!(
            api_root("https://ghe.example.org"),
            "https://ghe.example.org/api/v3"
        );
        assert_eq!(api_root("http://127.0.0.1:8080"), "http://127.0.0.1:8080/api/v3");
    }
}
