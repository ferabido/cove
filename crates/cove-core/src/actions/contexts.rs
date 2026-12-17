//! The contexts a workflow reads (`github`, `gitea`, `vars`, `secrets` ...), built from a run (E22.2, E22.6).
//!
//! `gitea` is the same object as `github`. The `github` context carries the event, the commit and the
//! reference; the job token is `github.token` and `gitea.token` only in the context a task gets.

use serde_json::{Map, Value, json};

use crate::ctx::Ctx;

/// The repository a run belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoFacts {
    /// The owner's name.
    pub owner: String,
    /// The repository's name.
    pub name: String,
    /// The default branch.
    pub default_branch: String,
    /// Whether it is private.
    pub private: bool,
}

impl RepoFacts {
    /// `owner/name`.
    pub fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }
}

/// What triggered a run.
#[derive(Clone, Debug, PartialEq)]
pub struct EventFacts {
    /// `push` or `pull_request`.
    pub name: String,
    /// The reference (`refs/heads/main`, `refs/tags/v1`, `refs/pull/3/head`).
    pub git_ref: String,
    /// The commit the run is for.
    pub sha: String,
    /// The commit before (a push), when there was one.
    pub before: Option<String>,
    /// The branch a pull request merges into.
    pub base_ref: String,
    /// The branch a pull request comes from.
    pub head_ref: String,
    /// The activity of a pull request (`opened`, `synchronize`).
    pub action: Option<String>,
    /// The number of the pull request.
    pub pull_number: Option<i64>,
    /// The title of the pull request.
    pub pull_title: String,
    /// The name of who caused it.
    pub actor: String,
    /// The message of the commit.
    pub commit_message: String,
    /// More of `github.event` (an object): the issue, comment, release, ... of the other events.
    pub extra: Value,
    /// The inputs of a `workflow_dispatch` (an object), else `null`.
    pub inputs: Value,
}

/// Which run and job a context is for.
#[derive(Clone, Copy, Debug, Default)]
pub struct RunFacts<'a> {
    /// The id of the run.
    pub run_id: i64,
    /// The number of the run inside the repository.
    pub run_number: i64,
    /// The attempt.
    pub attempt: i64,
    /// The name of the workflow.
    pub workflow: &'a str,
    /// The key of the job.
    pub job: &'a str,
}

/// The `github` context.
pub fn github_context(
    ctx: &Ctx,
    repo: &RepoFacts,
    event: &EventFacts,
    run: RunFacts<'_>,
    token: Option<&str>,
) -> Value {
    let base = ctx.base_url();
    let (ref_type, ref_name) = if let Some(tag) = event.git_ref.strip_prefix("refs/tags/") {
        ("tag", tag.to_owned())
    } else if let Some(branch) = event.git_ref.strip_prefix("refs/heads/") {
        ("branch", branch.to_owned())
    } else if let Some(pull) = event.git_ref.strip_prefix("refs/pull/") {
        ("branch", pull.to_owned())
    } else {
        ("branch", event.git_ref.clone())
    };
    let full = repo.full_name();
    let mut github = Map::new();
    github.insert("event".into(), event_payload(ctx, repo, event));
    github.insert("event_name".into(), json!(event.name));
    github.insert("workflow".into(), json!(run.workflow));
    github.insert("job".into(), json!(run.job));
    github.insert("run_id".into(), json!(run.run_id.to_string()));
    github.insert("run_number".into(), json!(run.run_number.to_string()));
    github.insert("run_attempt".into(), json!(run.attempt.to_string()));
    github.insert("actor".into(), json!(event.actor));
    github.insert("triggering_actor".into(), json!(event.actor));
    github.insert("repository".into(), json!(full));
    github.insert("repository_owner".into(), json!(repo.owner));
    github.insert("repositoryUrl".into(), json!(format!("{base}/{full}.git")));
    github.insert("ref".into(), json!(event.git_ref));
    github.insert("ref_name".into(), json!(ref_name));
    github.insert("ref_type".into(), json!(ref_type));
    github.insert("sha".into(), json!(event.sha));
    github.insert(
        "head_ref".into(),
        json!(if event.name == "pull_request" {
            event.head_ref.as_str()
        } else {
            ""
        }),
    );
    github.insert(
        "base_ref".into(),
        json!(if event.name == "pull_request" {
            event.base_ref.as_str()
        } else {
            ""
        }),
    );
    github.insert("server_url".into(), json!(base));
    github.insert("api_url".into(), json!(format!("{base}/api/v1")));
    github.insert("graphql_url".into(), json!(""));
    github.insert("retention_days".into(), json!("90"));
    if let Some(token) = token {
        github.insert("token".into(), json!(token));
    }
    Value::Object(github)
}

/// The `github.event` of a run: the facts of the push or pull request in the shape of the webhook payload.
fn event_payload(ctx: &Ctx, repo: &RepoFacts, event: &EventFacts) -> Value {
    let base = ctx.base_url();
    let full = repo.full_name();
    let repository = json!({
        "full_name": full,
        "name": repo.name,
        "owner": {"login": repo.owner, "username": repo.owner},
        "default_branch": repo.default_branch,
        "private": repo.private,
        "html_url": format!("{base}/{full}"),
        "clone_url": format!("{base}/{full}.git"),
    });
    let sender = json!({"login": event.actor, "username": event.actor});
    if event.name == "pull_request" {
        let number = event.pull_number.unwrap_or(0);
        json!({
            "action": event.action.clone().unwrap_or_default(),
            "number": number,
            "pull_request": {
                "number": number,
                "title": event.pull_title,
                "state": "open",
                "head": {"ref": event.head_ref, "sha": event.sha, "label": event.head_ref},
                "base": {"ref": event.base_ref, "label": event.base_ref},
                "user": sender,
                "html_url": format!("{base}/{full}/pulls/{number}"),
            },
            "repository": repository,
            "sender": sender,
        })
    } else if !matches!(event.name.as_str(), "push" | "create" | "delete") {
        let mut payload = Map::new();
        if let Some(action) = &event.action {
            payload.insert("action".into(), json!(action));
        }
        if event.name == "workflow_dispatch" {
            payload.insert("inputs".into(), event.inputs.clone());
            payload.insert("ref".into(), json!(event.git_ref));
        }
        if let Value::Object(extra) = &event.extra {
            for (key, value) in extra {
                payload.insert(key.clone(), value.clone());
            }
        }
        payload.insert("repository".into(), repository);
        payload.insert("sender".into(), sender);
        Value::Object(payload)
    } else {
        let mut payload = json!({
            "ref": event.git_ref,
            "before": event.before.clone().unwrap_or_else(|| "0".repeat(40)),
            "after": event.sha,
            "head_commit": {"id": event.sha, "message": event.commit_message},
            "commits": [{"id": event.sha, "message": event.commit_message}],
            "repository": repository,
            "pusher": sender,
            "sender": sender,
        });
        if let (Value::Object(extra), Some(map)) = (&event.extra, payload.as_object_mut()) {
            for (key, value) in extra {
                map.insert(key.clone(), value.clone());
            }
        }
        payload
    }
}
