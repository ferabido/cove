//! GitLab through the REST API v4 (E18.8): projects by their path (`group/sub/name`, URL-encoded), issues,
//! merge requests, notes, labels, milestones and releases. Issues and merge requests have separate numbers
//! (`iid`) at GitLab; the runner gives a merge request a new number when its own is in use.

use serde_json::Value;

use crate::auth_sources::BoxFuture;
use crate::migrate::api::{ApiClient, TokenStyle};
use crate::migrate::model::*;
use crate::migrate::source::*;

/// `https://host/api/v4/projects/<path as one URL-encoded segment>`.
fn project_url(base: &str, path: &str) -> String {
    let encoded: String = url::form_urlencoded::byte_serialize(path.trim_matches('/').as_bytes()).collect();
    format!(
        "{}/api/v4/projects/{}",
        base.trim_end_matches('/'),
        encoded.replace('+', "%20")
    )
}

/// A GitLab source.
pub(crate) struct GitlabSource {
    client: ApiClient,
    /// `https://host/api/v4/projects/<encoded path>`.
    project: String,
    page_size: usize,
}

impl GitlabSource {
    pub(crate) fn new(client: ApiClient, base: &str, path: &str, page_size: usize) -> Self {
        let encoded: String =
            url::form_urlencoded::byte_serialize(path.trim_matches('/').as_bytes()).collect();
        Self {
            client,
            project: format!(
                "{}/api/v4/projects/{}",
                base.trim_end_matches('/'),
                encoded.replace('+', "%20")
            ),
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
            self.project, self.page_size
        );
        Ok(array(&self.client.json(&url).await?))
    }
}

fn item(v: &Value) -> SrcItem {
    SrcItem {
        number: int(v, "iid"),
        title: text(v, "title"),
        body: text(v, "description"),
        author: user(v.get("author"), "username", "name"),
        closed: matches!(text(v, "state").as_str(), "closed" | "merged" | "locked"),
        created_at: time(v, "created_at"),
        updated_at: time(v, "updated_at"),
        closed_at: time(v, "closed_at"),
        labels: array(v.get("labels").unwrap_or(&Value::Null))
            .iter()
            .filter_map(|l| l.as_str().map(str::to_owned))
            .collect(),
        milestone: v
            .get("milestone")
            .filter(|m| !m.is_null())
            .map(|m| text(m, "title"))
            .filter(|t| !t.is_empty()),
        assignees: users(v.get("assignees"), "username", "name"),
    }
}

impl Source for GitlabSource {
    fn page_size(&self) -> usize {
        self.page_size
    }

    fn repository(&self) -> BoxFuture<'_, Result<SrcRepo, SrcError>> {
        Box::pin(async move {
            let v = self.client.json(&self.project).await?;
            Ok(SrcRepo {
                description: text(&v, "description"),
                default_branch: text(&v, "default_branch"),
                clone_url: text(&v, "http_url_to_repo"),
                private: text(&v, "visibility") != "public",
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
                .list("milestones", "state=all", page)
                .await?
                .iter()
                .map(|m| SrcMilestone {
                    title: text(m, "title"),
                    description: text(m, "description"),
                    closed: text(m, "state") == "closed",
                    due: time(m, "due_date"),
                    created_at: time(m, "created_at"),
                    closed_at: None,
                })
                .collect())
        })
    }

    fn issues(&self, page: u32) -> BoxFuture<'_, Result<Vec<SrcItem>, SrcError>> {
        Box::pin(async move {
            Ok(self
                .list("issues", "scope=all&state=all&order_by=created_at&sort=asc", page)
                .await?
                .iter()
                .map(item)
                .collect())
        })
    }

    fn pulls(&self, page: u32) -> BoxFuture<'_, Result<Vec<SrcPull>, SrcError>> {
        Box::pin(async move {
            Ok(self
                .list(
                    "merge_requests",
                    "scope=all&state=all&order_by=created_at&sort=asc",
                    page,
                )
                .await?
                .iter()
                .map(|v| {
                    let refs = v.get("diff_refs").cloned().unwrap_or(Value::Null);
                    let merged = text(v, "state") == "merged";
                    let mut shared = item(v);
                    if merged {
                        shared.closed_at = time(v, "merged_at").or(shared.closed_at);
                    }
                    SrcPull {
                        merged,
                        merged_at: time(v, "merged_at"),
                        merged_by: user(v.get("merged_by"), "username", "name"),
                        merge_commit: Some(text(v, "merge_commit_sha"))
                            .filter(|s| !s.is_empty())
                            .or_else(|| Some(text(v, "squash_commit_sha")).filter(|s| !s.is_empty())),
                        head_branch: text(v, "source_branch"),
                        head_sha: Some(text(&refs, "head_sha"))
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| text(v, "sha")),
                        base_branch: text(v, "target_branch"),
                        base_sha: text(&refs, "base_sha"),
                        draft: flag(v, "draft") || flag(v, "work_in_progress"),
                        item: shared,
                    }
                })
                .collect())
        })
    }

    fn comments(
        &self,
        kind: ItemKind,
        number: i64,
        page: u32,
    ) -> BoxFuture<'_, Result<Vec<SrcComment>, SrcError>> {
        Box::pin(async move {
            let what = match kind {
                ItemKind::Issue => format!("issues/{number}/notes"),
                ItemKind::Pull => format!("merge_requests/{number}/notes"),
            };
            // `system` notes are GitLab's own events ("changed the description"); they are not comments.
            // The page is as long as the source's; a skipped note stays as an empty placeholder (no id).
            Ok(self
                .list(&what, "sort=asc&order_by=created_at", page)
                .await?
                .iter()
                .map(|c| {
                    if flag(c, "system") {
                        return SrcComment::default();
                    }
                    SrcComment {
                        id: id_text(c, "id"),
                        author: user(c.get("author"), "username", "name"),
                        body: text(c, "body"),
                        created_at: time(c, "created_at"),
                        updated_at: time(c, "updated_at"),
                    }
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
                .map(|r| {
                    let tag = text(r, "tag_name");
                    SrcRelease {
                        id: tag.clone(),
                        tag,
                        target: String::new(),
                        title: text(r, "name"),
                        body: text(r, "description"),
                        draft: false,
                        prerelease: flag(r, "upcoming_release"),
                        author: user(r.get("author"), "username", "name"),
                        created_at: time(r, "created_at"),
                        published_at: time(r, "released_at"),
                        // The links a release lists; the archives GitLab makes (`assets.sources`) are not files.
                        assets: array(
                            r.get("assets")
                                .and_then(|a| a.get("links"))
                                .unwrap_or(&Value::Null),
                        )
                        .iter()
                        .map(|a| SrcAsset {
                            id: id_text(a, "id"),
                            name: text(a, "name"),
                            content_type: String::new(),
                            size: 0,
                            url: Some(text(a, "direct_asset_url"))
                                .filter(|u| !u.is_empty())
                                .unwrap_or_else(|| text(a, "url")),
                            api_download: false,
                        })
                        .collect(),
                    }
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
    ApiClient::new(ctx, base, token, TokenStyle::PrivateToken, "application/json")
}

#[cfg(test)]
mod tests {
    use super::project_url;

    #[test]
    fn the_project_path_is_one_encoded_segment_also_with_groups() {
        assert_eq!(
            project_url("https://gitlab.example.org/", "group/sub group/proj"),
            "https://gitlab.example.org/api/v4/projects/group%2Fsub%20group%2Fproj"
        );
    }
}
