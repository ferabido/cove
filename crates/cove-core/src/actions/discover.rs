//! Finding and planning the workflows of a commit for an event (E22.2).
//!
//! The workflow files are read from the commit the event is about, from the first existing directory of
//! [`WORKFLOW_DIRS`]. Reading is the service's own business: it reads as
//! `System` and applies no permission (the callers are the push and pull request handling).

use cove_store::ids::RepoId;
use serde_json::Value;

use super::contexts::{EventFacts, RepoFacts, RunFacts, github_context};
use super::workflow::trigger::{PullRequestEvent, PushEvent};
use super::workflow::{Plan, PlanContext, WORKFLOW_DIRS, Workflow, is_workflow_file, node::FILE_MAX_BYTES};
use crate::actor::Actor;
use crate::code::{self, ListDirectory, ReadFile};
use crate::ctx::Ctx;
use crate::error::Error;
use crate::page::PageRequest;
use crate::repos::RepoRef;

/// The most workflow files read from a commit.
pub const WORKFLOW_FILES_MAX: usize = 100;

/// A file of the workflow directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowFile {
    /// The path from the root of the repository.
    pub path: String,
    /// The text.
    pub content: String,
}

/// A workflow that cannot be used, with the reason (user content).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowProblem {
    /// The path.
    pub path: String,
    /// What is wrong.
    pub message: String,
}

/// A workflow that the event starts, planned.
#[derive(Clone, Debug)]
pub struct PlannedRun {
    /// The path of the file.
    pub file: String,
    /// The name of the workflow.
    pub name: String,
    /// The plan.
    pub plan: Plan,
}

/// What an event makes of a commit's workflows.
#[derive(Clone, Debug, Default)]
pub struct EventPlan {
    /// The workflows the event starts.
    pub runs: Vec<PlannedRun>,
    /// The workflows that could not be read or planned.
    pub problems: Vec<WorkflowProblem>,
}

/// Reads the workflow files of `commit`; an empty list when the commit has none.
pub async fn read_workflow_files(ctx: &Ctx, repo: RepoId, commit: &str) -> Result<Vec<WorkflowFile>, Error> {
    for dir in WORKFLOW_DIRS {
        let listing = code::list_directory(
            ctx,
            &Actor::System,
            ListDirectory {
                repo: RepoRef::Id(repo),
                rev: Some(commit.to_owned()),
                path: dir.to_owned(),
                last_commits: false,
                page: PageRequest::first().with_limit(PageRequest::MAX_LIMIT),
            },
        )
        .await;
        let listing = match listing {
            Ok(listing) => listing,
            Err(Error::NotFound | Error::Invalid { .. }) => continue,
            Err(other) => return Err(other),
        };
        let mut files = Vec::new();
        for entry in listing.entries.items {
            if entry.kind != code::EntryKind::File || !is_workflow_file(&entry.name) {
                continue;
            }
            if files.len() >= WORKFLOW_FILES_MAX {
                break;
            }
            let content = code::read_file(
                ctx,
                &Actor::System,
                ReadFile {
                    repo: RepoRef::Id(repo),
                    rev: Some(commit.to_owned()),
                    path: entry.path.clone(),
                    lines: None,
                    max_bytes: Some(FILE_MAX_BYTES as u64),
                },
            )
            .await?;
            files.push(WorkflowFile {
                path: entry.path,
                content: content.text.unwrap_or_default(),
            });
        }
        return Ok(files);
    }
    Ok(Vec::new())
}

/// The files an event changes, or `None` when that cannot be told (a path filter then lets it through).
pub async fn changed_paths(
    ctx: &Ctx,
    repo: RepoId,
    base: Option<&str>,
    head: &str,
    three_dot: bool,
) -> Option<Vec<String>> {
    let view = code::DiffView {
        renames: false,
        totals: false,
        files: Some(300),
        ..Default::default()
    };
    let diff = match base {
        Some(base) => {
            code::compare(
                ctx,
                &Actor::System,
                code::Compare {
                    repo: RepoRef::Id(repo),
                    base: base.to_owned(),
                    head: Some(head.to_owned()),
                    mode: if three_dot {
                        code::CompareMode::ThreeDot
                    } else {
                        code::CompareMode::TwoDot
                    },
                    view,
                    commits: Some(1),
                    with_counts: false,
                },
            )
            .await
            .ok()?
            .diff
        }
        None => code::get_diff(
            ctx,
            &Actor::System,
            code::GetDiff {
                repo: RepoRef::Id(repo),
                rev: Some(head.to_owned()),
                parent: None,
                view,
            },
        )
        .await
        .ok()?,
    };
    if diff.files.next_cursor.is_some() {
        return None;
    }
    Some(diff.files.items.into_iter().map(|f| f.path).collect())
}

/// Plans the workflows of the commit the event is about. `files` are the workflow files (from
/// [`read_workflow_files`]), `changed` the files the event changes (for the path filters).
pub fn plan_event(
    ctx: &Ctx,
    repo: &RepoFacts,
    event: &EventFacts,
    files: &[WorkflowFile],
    changed: Option<&[String]>,
    vars: &std::collections::BTreeMap<String, String>,
) -> EventPlan {
    plan_event_filtered(ctx, repo, event, files, changed, vars, None, &[])
}

/// [`plan_event`] for some of the files only: `only` plans one file (a dispatch or a schedule), the paths in
/// `skip` are not planned (switched off). All of `files` stay the library the reusable workflows are read from,
/// so a workflow that is called is found though it is not planned itself.
#[allow(clippy::too_many_arguments)]
pub fn plan_event_filtered(
    ctx: &Ctx,
    repo: &RepoFacts,
    event: &EventFacts,
    files: &[WorkflowFile],
    changed: Option<&[String]>,
    vars: &std::collections::BTreeMap<String, String>,
    only: Option<&str>,
    skip: &[String],
) -> EventPlan {
    let mut out = EventPlan::default();
    let github: Value = github_context(ctx, repo, event, RunFacts::default(), None);
    let library: Vec<(&str, &str)> = files
        .iter()
        .map(|f| (f.path.as_str(), f.content.as_str()))
        .collect();
    for file in files {
        if only.is_some_and(|only| only != file.path) || skip.contains(&file.path) {
            continue;
        }
        let workflow = match Workflow::parse(&file.path, &file.content) {
            Ok(workflow) => workflow,
            Err(error) => {
                out.problems.push(WorkflowProblem {
                    path: file.path.clone(),
                    message: error.to_string(),
                });
                continue;
            }
        };
        let triggered = match event.name.as_str() {
            "push" => workflow.is_triggered_by_push(PushEvent {
                git_ref: &event.git_ref,
                changed,
            }),
            "pull_request" => workflow.is_triggered_by_pull_request(PullRequestEvent {
                action: event.action.as_deref().unwrap_or(""),
                base_branch: &event.base_ref,
                changed,
            }),
            "schedule" => event
                .action
                .as_deref()
                .is_some_and(|cron| workflow.cron_entries().iter().any(|c| c == cron)),
            "workflow_dispatch" => workflow.dispatch_trigger().is_some(),
            other => workflow.is_triggered_by_activity(other, event.action.as_deref().unwrap_or("")),
        };
        if !triggered {
            continue;
        }
        let context = PlanContext {
            github: github.clone(),
            vars: vars.clone(),
            inputs: event.inputs.clone(),
        };
        match workflow.plan_with(&context, &library) {
            Ok(plan) => out.runs.push(PlannedRun {
                file: file.path.clone(),
                name: workflow.name.clone(),
                plan,
            }),
            Err(error) => out.problems.push(WorkflowProblem {
                path: file.path.clone(),
                message: error.to_string(),
            }),
        }
    }
    out
}

/// The commit message markers that switch the workflows off for a commit (Gitea's).
pub fn skips_workflows(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    [
        "[skip ci]",
        "[ci skip]",
        "[no ci]",
        "[skip actions]",
        "[actions skip]",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}
