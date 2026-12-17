//! Gitea, Forgejo and Gogs through their REST API `/api/v1` (E18.6). Forgejo and Gogs speak the same
//! dialect for what is copied here; Gogs has no pull request API.

use serde_json::Value;

use crate::auth_sources::BoxFuture;
use crate::migrate::api::{ApiClient, TokenStyle};
use crate::migrate::model::*;
use crate::migrate::source::*;

/// `https://host/api/v1/repos/owner/name`.
fn repo_url(base: &str, path: &str) -> String {
    format!(
        "{}/api/v1/repos/{}",
        base.trim_end_matches('/'),
        path.trim_matches('/')
    )
}

/// A Gitea-like source.
pub(crate) struct GiteaSource {
    client: ApiClient,
    /// `https://host/api/v1/repos/owner/name`.
    repo: String,
    page_size: usize,
    pulls: bool,
}

impl GiteaSource {
    pub(crate) fn new(client: ApiClient, base: &str, path: &str, page_size: usize, pulls: bool) -> Self {
        Self {
            client,
            repo: format!(
                "{}/api/v1/repos/{}",
                base.trim_end_matches('/'),
                path.trim_matches('/')
            ),
            page_size,
            pulls,
        }
    }

    async fn list(&self, what: &str, query: &str, page: u32) -> Result<Vec<Value>, SrcError> {
        let query = if query.is_empty() {
            String::new()
        } else {
            format!("{query}&")
        };
        let url = format!("{}/{what}?{query}page={page}&limit={}", self.repo, self.page_size);
        Ok(array(&self.client.json(&url).await?))
    }
}

fn item(v: &Value) -> SrcItem {
    SrcItem {
        number: int(v, "number"),
        title: text(v, "title"),
        body: text(v, "body"),
        author: user(v.get("user"), "login", "full_name"),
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
        assignees: users(v.get("assignees"), "login", "full_name"),
    }
}

impl Source for GiteaSource {
    fn page_size(&self) -> usize {
        self.page_size
    }

    fn has_pulls(&self) -> bool {
        self.pulls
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
                    exclusive: flag(l, "exclusive"),
                })
                .collect())
        })
    }

    fn milestones(&self, page: u32) -> BoxFuture<'_, Result<Vec<SrcMilestone>, SrcError>> {
        Box::pin(async move {
            Ok(self
                .list("milestones", "state=all", page)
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
            Ok(self
                .list("issues", "type=issues&state=all&sort=oldest", page)
                .await?
                .iter()
                .map(item)
                .collect())
        })
    }

    fn pulls(&self, page: u32) -> BoxFuture<'_, Result<Vec<SrcPull>, SrcError>> {
        Box::pin(async move {
            if !self.pulls {
                return Ok(Vec::new());
            }
            Ok(self
                .list("pulls", "state=all&sort=oldest", page)
                .await?
                .iter()
                .map(|v| {
                    let head = v.get("head").cloned().unwrap_or(Value::Null);
                    let base = v.get("base").cloned().unwrap_or(Value::Null);
                    let mut shared = item(v);
                    let merged = flag(v, "merged");
                    if merged {
                        shared.closed = true;
                    }
                    SrcPull {
                        merged,
                        merged_at: time(v, "merged_at"),
                        merged_by: user(v.get("merged_by"), "login", "full_name"),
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
                    author: user(c.get("user"), "login", "full_name"),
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
                    author: user(r.get("author"), "login", "full_name"),
                    created_at: time(r, "created_at"),
                    published_at: time(r, "published_at"),
                    assets: array(r.get("assets").unwrap_or(&Value::Null))
                        .iter()
                        .map(|a| SrcAsset {
                            id: id_text(a, "id"),
                            name: text(a, "name"),
                            content_type: String::new(),
                            size: u64::try_from(int(a, "size")).unwrap_or(0),
                            url: text(a, "browser_download_url"),
                            api_download: false,
                        })
                        .collect(),
                })
                .collect())
        })
    }

    fn asset(&self, asset: &SrcAsset, max_bytes: usize) -> BoxFuture<'_, Result<Vec<u8>, SrcError>> {
        let url = asset.url.clone();
        Box::pin(async move { self.client.download(&url, false, max_bytes).await })
    }
}

pub(crate) fn client(ctx: &crate::ctx::Ctx, base: &str, token: String) -> Result<ApiClient, SrcError> {
    ApiClient::new(ctx, base, token, TokenStyle::Bearer, "application/json")
}

#[cfg(test)]
mod tests {
    use super::repo_url;

    #[test]
    fn the_repository_address_is_below_api_v1() {
        assert_eq!(
            repo_url("https://git.example.org/", "/o/r/"),
            "https://git.example.org/api/v1/repos/o/r"
        );
    }
}
