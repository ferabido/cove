//! Repositories: create, get, edit, delete and list.

use axum::extract::{Path, State};
use cove_core::code_write::{InitializeRepository, initialize_repository};
use cove_core::orgs;
use cove_core::repos::{
    self, CreateRepository, ObjectFormat, RepoRef, Repository, RepositoryQuery, UpdateRepository, Visibility,
};
use cove_core::users::{self, UserRef};
use cove_core::{Actor, Error};
use serde::Deserialize;
use serde_json::json;

use super::{created, json, json_status, no_content};
use crate::Api;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};
use crate::model::{Urls, repository};
use crate::paging::PageCx;
use crate::params::{Params, json_body};
use crate::registry::Routes;
use crate::routes::users::signed_in;

pub(crate) fn register(routes: &mut Routes) {
    routes.post("/user/repos", create_own);
    routes.get("/user/repos", list_own);
    routes.get("/repos/search", search);
    routes.get("/repos/{owner}/{repo}", get_one);
    routes.get("/repositories/{id}", get_by_id);
    routes.patch("/repos/{owner}/{repo}", edit);
    routes.delete("/repos/{owner}/{repo}", delete_one);
    routes.get("/repos/{owner}/{repo}/topics", topics);
    routes.get("/repos/{owner}/{repo}/forks", list_forks);
    routes.post("/repos/{owner}/{repo}/forks", create_fork);
    routes.get("/users/{username}/repos", list_of);
    routes.get("/orgs/{org}/repos", list_of_org);
    routes.post("/orgs/{org}/repos", create_in_org);
}

/// The repository of the path.
pub(crate) fn repo_ref(owner: String, repo: String) -> RepoRef {
    RepoRef::name(owner, repo)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CreateRepoOption {
    name: String,
    description: String,
    /// Absent: private (the instance default). Gitea would make it public; a client that wants a public
    /// repository says `"private": false`, as every client of Gitea does.
    private: Option<bool>,
    auto_init: bool,
    default_branch: String,
    gitignores: String,
    license: String,
    object_format_name: String,
}

async fn create(api: &Api, actor: &Actor, owner: Option<UserRef>, body: &[u8]) -> ApiResult {
    let input: CreateRepoOption = json_body(body)?;
    let object_format = match input.object_format_name.as_str() {
        "" | "sha1" => ObjectFormat::Sha1,
        "sha256" => ObjectFormat::Sha256,
        _ => return Err(ApiError::invalid("object_format_name", "invalid")),
    };
    let visibility = match input.private {
        Some(false) => Visibility::Public,
        _ => Visibility::Private,
    };
    let made = repos::create_repository(
        &api.ctx,
        actor,
        CreateRepository {
            owner,
            name: input.name,
            description: Some(input.description).filter(|d| !d.is_empty()),
            visibility,
            object_format,
            default_branch: Some(input.default_branch).filter(|b| !b.is_empty()),
        },
    )
    .await?;
    let mut result = made;
    if input.auto_init {
        let init = InitializeRepository {
            repo: RepoRef::Id(result.id),
            readme: true,
            gitignore: input
                .gitignores
                .split(',')
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .collect(),
            license: Some(input.license).filter(|l| !l.is_empty()),
            copyright_holder: None,
            default_branch: None,
            message: None,
        };
        if let Err(error) = initialize_repository(&api.ctx, actor, init).await {
            // Gitea leaves nothing behind when the initial commit fails: the new (still empty) repository
            // goes to the trash again.
            if let Err(cleanup) = repos::delete_repository(&api.ctx, actor, RepoRef::Id(result.id)).await {
                tracing::warn!(%cleanup, repo = %result.id, "cannot remove the repository whose initial commit failed");
            }
            return Err(error.into());
        }
        result = repos::get_repository(&api.ctx, actor, RepoRef::Id(result.id)).await?;
    }
    Ok(created(&repository(&Urls::new(api), &result)))
}

/// `POST /user/repos`.
async fn create_own(State(api): State<Api>, Caller(actor): Caller, body: bytes::Bytes) -> ApiResult {
    signed_in(&actor)?;
    create(&api, &actor, None, &body).await
}

/// `POST /orgs/{org}/repos`.
async fn create_in_org(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(org): Path<String>,
    body: bytes::Bytes,
) -> ApiResult {
    signed_in(&actor)?;
    create(&api, &actor, Some(UserRef::Name(org)), &body).await
}

async fn list(api: &Api, actor: &Actor, cx: &PageCx, query: RepositoryQuery) -> ApiResult {
    let urls = Urls::new(api);
    let listed = cx
        .collect(|page| repos::list_repositories(&api.ctx, actor, query.clone(), page))
        .await?;
    cx.respond(listed.map(|repo| repository(&urls, &repo)))
}

/// `GET /user/repos`: the repositories the user owns.
async fn list_own(State(api): State<Api>, Caller(actor): Caller, cx: PageCx) -> ApiResult {
    let me = signed_in(&actor)?;
    let account = users::get_user(&api.ctx, &actor, UserRef::Id(me)).await?;
    let query = RepositoryQuery {
        owner: Some(account.name),
        ..RepositoryQuery::default()
    };
    list(&api, &actor, &cx, query).await
}

async fn list_owned_by(api: &Api, actor: &Actor, cx: &PageCx, name: String, org: bool) -> ApiResult {
    // 404 for a name nobody has, like Gitea; the repositories the actor may not see are not listed.
    if org {
        orgs::get_organization(&api.ctx, actor, orgs::OrgRef::Name(name.clone())).await?;
    } else {
        users::get_user(&api.ctx, actor, UserRef::Name(name.clone())).await?;
    }
    let query = RepositoryQuery {
        owner: Some(name),
        ..RepositoryQuery::default()
    };
    list(api, actor, cx, query).await
}

/// `GET /users/{username}/repos`.
async fn list_of(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(username): Path<String>,
    cx: PageCx,
) -> ApiResult {
    list_owned_by(&api, &actor, &cx, username, false).await
}

/// `GET /orgs/{org}/repos`.
async fn list_of_org(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(org): Path<String>,
    cx: PageCx,
) -> ApiResult {
    list_owned_by(&api, &actor, &cx, org, true).await
}

/// `GET /repos/search`: `q` matches the start of the name (Gitea matches anywhere); `private` and
/// `is_private` select the visibility; `uid` selects the owner. The other filters of Gitea (topics,
/// templates, archived, teams, stars) are not applied.
async fn search(State(api): State<Api>, Caller(actor): Caller, cx: PageCx, params: Params) -> ApiResult {
    let mut query = RepositoryQuery {
        name_prefix: params.get("q").map(str::to_owned),
        ..RepositoryQuery::default()
    };
    if let Some(uid) = params.number("uid")? {
        let owner = users::get_user(&api.ctx, &actor, UserRef::Id(cove_core::UserId::new(uid))).await;
        match owner {
            Ok(owner) => query.owner = Some(owner.name),
            Err(Error::NotFound) => {
                return Ok(json(
                    &json!({"ok": true, "data": Vec::<serde_json::Value>::new()}),
                ));
            }
            Err(other) => return Err(other.into()),
        }
    }
    match params.flag("is_private")? {
        Some(true) => query.visibility = Some(Visibility::Private),
        Some(false) => query.visibility = Some(Visibility::Public),
        None => {}
    }
    let urls = Urls::new(&api);
    let listed = cx
        .collect(|page| repos::list_repositories(&api.ctx, &actor, query.clone(), page))
        .await?;
    cx.respond_with(
        listed.map(|repo| repository(&urls, &repo)),
        |data| json!({"ok": true, "data": data}),
    )
}

/// `GET /repos/{owner}/{repo}`.
async fn get_one(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
) -> ApiResult {
    let found = repos::get_repository(&api.ctx, &actor, repo_ref(owner, repo)).await?;
    let urls = Urls::new(&api);
    let mut out = repository(&urls, &found);
    // A fork shows its parent, and every repository its number of forks.
    let info = repos::get_fork_info(&api.ctx, &actor, RepoRef::Id(found.id)).await?;
    out["forks_count"] = json!(info.fork_count);
    if let Some(parent) = &info.parent {
        out["parent"] = repository(&urls, parent);
    }
    Ok(json(&out))
}

/// `GET /repositories/{id}`: a repository by its number (CI servers keep the id, not the name).
async fn get_by_id(State(api): State<Api>, Caller(actor): Caller, Path(id): Path<i64>) -> ApiResult {
    let found = repos::get_repository(&api.ctx, &actor, RepoRef::Id(cove_core::RepoId::new(id))).await?;
    Ok(json(&repository(&Urls::new(&api), &found)))
}

/// `GET /repos/{owner}/{repo}/forks`.
async fn list_forks(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    cx: PageCx,
) -> ApiResult {
    let urls = Urls::new(&api);
    let target = repo_ref(owner, repo);
    let listed = cx
        .collect(|page| repos::list_forks(&api.ctx, &actor, target.clone(), page))
        .await?;
    cx.respond(listed.map(|repo| repository(&urls, &repo)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CreateForkOption {
    organization: Option<String>,
    name: Option<String>,
}

/// `POST /repos/{owner}/{repo}/forks`: forks into the user's account or the named organization. Answers
/// `202` with the new repository, which is complete when the answer is written (there is no queue).
async fn create_fork(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    signed_in(&actor)?;
    let input: CreateForkOption = json_body(&body)?;
    let made = repos::fork_repository(
        &api.ctx,
        &actor,
        repos::ForkRepository {
            repo: repo_ref(owner, repo),
            owner: input.organization.filter(|o| !o.is_empty()).map(UserRef::Name),
            name: input.name.filter(|n| !n.is_empty()),
        },
    )
    .await?;
    Ok(json_status(
        http::StatusCode::ACCEPTED,
        &repository(&Urls::new(&api), &made),
    ))
}

/// `GET /repos/{owner}/{repo}/topics`: repositories have no topics yet, so the list is empty. `tea repos
/// create` reads it after creating a repository.
async fn topics(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
) -> ApiResult {
    repos::get_repository(&api.ctx, &actor, repo_ref(owner, repo)).await?;
    Ok(json(&json!({ "topics": [] })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct EditRepoOption {
    name: Option<String>,
    description: Option<String>,
    website: Option<String>,
    default_branch: Option<String>,
    private: Option<bool>,
    archived: Option<bool>,
}

/// `PATCH /repos/{owner}/{repo}`: name, description, website, default branch, visibility and the archive.
/// The other settings of Gitea's options (merge styles, units, mirrors, templates) are not applied.
async fn edit(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: EditRepoOption = json_body(&body)?;
    let ctx = &api.ctx;
    let mut current: Repository = repos::get_repository(ctx, &actor, repo_ref(owner, repo)).await?;
    let by_id = RepoRef::Id(current.id);

    if input.name.is_some()
        || input.description.is_some()
        || input.website.is_some()
        || input.default_branch.is_some()
    {
        let mut change = UpdateRepository::of(by_id.clone());
        change.name = input.name;
        change.description = input.description;
        change.website = input.website;
        change.default_branch = input.default_branch;
        current = repos::update_repository(ctx, &actor, change).await?;
    }
    if let Some(private) = input.private {
        // `private: true` makes it private; `private: false` makes a private repository public. An internal
        // repository stays internal on `false`.
        let to = match (private, current.visibility) {
            (true, Visibility::Private) | (false, Visibility::Public | Visibility::Internal) => None,
            (true, _) => Some(Visibility::Private),
            (false, Visibility::Private) => Some(Visibility::Public),
        };
        if let Some(to) = to {
            // Gitea's API has no confirmation step: the request is the confirmation of its sender, so the
            // preview's value is handed straight to the change (the service still checks it).
            let preview = repos::preview_visibility_change(ctx, &actor, by_id.clone(), to).await?;
            current = repos::change_visibility(
                ctx,
                &actor,
                repos::ChangeVisibility {
                    repo: by_id.clone(),
                    visibility: to,
                    confirm: preview.confirm,
                },
            )
            .await?;
        }
    }
    match input.archived {
        Some(true) => current = repos::archive_repository(ctx, &actor, by_id).await?,
        Some(false) => current = repos::unarchive_repository(ctx, &actor, by_id).await?,
        None => {}
    }
    Ok(json(&repository(&Urls::new(&api), &current)))
}

/// `DELETE /repos/{owner}/{repo}`: the repository goes to the trash (see the repository service).
async fn delete_one(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
) -> ApiResult {
    repos::delete_repository(&api.ctx, &actor, repo_ref(owner, repo)).await?;
    Ok(no_content())
}
