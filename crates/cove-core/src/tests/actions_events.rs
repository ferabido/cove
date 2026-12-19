//! The further triggers (E22.10): dispatch with inputs, schedules and the activities of issues, comments,
//! releases, branches and forks.

use std::collections::BTreeMap;

use super::actions_runs::{Setup, setup};
use super::repos::{invalid, user};
use crate::Actor;
use crate::actions::events::{self, DispatchWorkflow};
use crate::actor::ActorRef;
use crate::events::{Event, IssueChange, PushedRef, RepositoryPushed};
use crate::issues::{self, CreateIssue};
use crate::repos::RepoRef;

const DISPATCH: &str = "name: Manual
on:
  workflow_dispatch:
    inputs:
      target:
        description: Where to
        required: true
        type: choice
        options: [staging, production]
      dry:
        type: boolean
        default: false
      note:
        default: none
jobs:
  go:
    name: go-${{ inputs.target }}-${{ inputs.dry }}-${{ inputs.note }}
    runs-on: linux
    steps: [{run: ./deploy}]
";

fn inputs(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

async fn dispatch(
    s: &Setup,
    who: &Actor,
    workflow: &str,
    pairs: &[(&str, &str)],
) -> Result<i64, crate::Error> {
    events::dispatch_workflow(
        s.f.ctx(),
        who,
        RepoRef::Id(s.repo),
        DispatchWorkflow {
            workflow: workflow.to_owned(),
            git_ref: None,
            inputs: inputs(pairs),
        },
    )
    .await
}

#[tokio::test]
async fn a_dispatch_checks_and_types_its_inputs() {
    let s = setup(DISPATCH).await;
    let alice = user(s.f.alice, false);
    let number = dispatch(&s, &alice, "ci.yml", &[("target", "staging")])
        .await
        .unwrap();
    let run = s.run(number).await;
    assert_eq!(run.event, "workflow_dispatch");
    assert_eq!(run.git_ref, "refs/heads/main");
    assert_eq!(run.jobs[0].name, "go-staging-false-none");
    let run = s
        .run(
            dispatch(
                &s,
                &alice,
                ".gitea/workflows/ci.yml",
                &[("target", "production"), ("dry", "true"), ("note", "x")],
            )
            .await
            .unwrap(),
        )
        .await;
    assert_eq!(run.jobs[0].name, "go-production-true-x");

    assert_eq!(
        dispatch(&s, &alice, "ci.yml", &[]).await.unwrap_err(),
        invalid(&[("inputs.target", "required")])
    );
    assert_eq!(
        dispatch(&s, &alice, "ci.yml", &[("target", "moon")])
            .await
            .unwrap_err(),
        invalid(&[("inputs.target", "invalid_choice")])
    );
    assert_eq!(
        dispatch(&s, &alice, "ci.yml", &[("target", "staging"), ("dry", "maybe")])
            .await
            .unwrap_err(),
        invalid(&[("inputs.dry", "invalid")])
    );
    assert_eq!(
        dispatch(&s, &alice, "ci.yml", &[("target", "staging"), ("zzz", "1")])
            .await
            .unwrap_err(),
        invalid(&[("inputs.zzz", "unknown")])
    );
    assert_eq!(
        dispatch(&s, &alice, "other.yml", &[]).await.unwrap_err(),
        invalid(&[("workflow", "not_found")])
    );
    // Reading is not enough.
    assert!(matches!(
        dispatch(&s, &user(s.f.bob, false), "ci.yml", &[("target", "staging")]).await,
        Err(crate::Error::Forbidden)
    ));
}

#[tokio::test]
async fn a_workflow_without_the_trigger_cannot_be_dispatched() {
    let s = setup("on: push\njobs:\n  a:\n    runs-on: linux\n    steps: [{run: x}]\n").await;
    assert_eq!(
        dispatch(&s, &user(s.f.alice, false), "ci.yml", &[])
            .await
            .unwrap_err(),
        invalid(&[("workflow", "not_dispatchable")])
    );
}

const ACTIVITIES: &str = "name: Triage
on:
  issues:
    types: [opened]
  issue_comment:
  create:
  delete:
  fork:
jobs:
  a:
    name: ${{ github.event_name }}-${{ github.event.action }}-${{ github.event.issue.title }}
    runs-on: linux
    steps: [{run: x}]
";

#[tokio::test]
async fn issues_comments_and_branches_start_the_workflows_that_ask_for_them() {
    let s = setup(ACTIVITIES).await;
    let ctx = s.f.ctx();
    let alice = user(s.f.alice, false);
    let by = ActorRef::User { user: s.f.alice };
    let issue = issues::create_issue(
        ctx,
        &alice,
        CreateIssue {
            repo: RepoRef::Id(s.repo),
            title: "It broke".to_owned(),
            body: String::new(),
        },
    )
    .await
    .unwrap();
    let change = IssueChange::new(s.repo, issue.id, issue.number);
    events::on_event(ctx, &Event::IssueOpened(change.clone()), by)
        .await
        .unwrap();
    // Closing is not among its types.
    events::on_event(ctx, &Event::IssueReopened(change), by)
        .await
        .unwrap();
    let runs = s.runs().await;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].event, "issues");
    assert_eq!(s.run(runs[0].number).await.jobs[0].name, "issues-opened-It broke");
    assert_eq!(runs[0].git_ref, "refs/heads/main");

    // A new branch is a `create`, its deletion a `delete`.
    let pushed = |old: Option<&str>, new: Option<&str>| {
        RepositoryPushed::new(
            s.repo,
            s.f.alice,
            "demo",
            vec![PushedRef::new(
                "refs/heads/topic",
                old.map(str::to_owned),
                new.map(str::to_owned),
            )],
            None,
            Vec::new(),
        )
    };
    events::on_event(ctx, &Event::RepositoryPushed(pushed(None, Some(&s.head))), by)
        .await
        .unwrap();
    events::on_event(ctx, &Event::RepositoryPushed(pushed(Some(&s.head), None)), by)
        .await
        .unwrap();
    // A plain push of an existing branch starts neither.
    events::on_event(
        ctx,
        &Event::RepositoryPushed(pushed(Some(&s.head), Some(&s.head))),
        by,
    )
    .await
    .unwrap();
    let names: Vec<String> = s.runs().await.into_iter().map(|r| r.event).collect();
    assert_eq!(names.iter().filter(|e| *e == "create").count(), 1);
    assert_eq!(names.iter().filter(|e| *e == "delete").count(), 1);
    assert_eq!(names.len(), 3);
}

#[tokio::test]
async fn schedules_are_read_from_the_default_branch_and_start_when_due() {
    let s = setup("on:\n  schedule:\n    - cron: '*/5 * * * *'\njobs:\n  tick:\n    runs-on: linux\n    steps: [{run: x}]\n").await;
    let ctx = s.f.ctx();
    events::refresh_schedules(ctx, s.repo).await.unwrap();
    let rows = cove_store::actions::schedules::list(ctx.store().reader(), s.repo)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].cron, "*/5 * * * *");
    // Not due yet.
    assert_eq!(events::run_due_schedules(ctx).await.unwrap(), 0);
    s.f.t.clock.advance(std::time::Duration::from_secs(6 * 60));
    assert_eq!(events::run_due_schedules(ctx).await.unwrap(), 1);
    let runs = s.runs().await;
    assert_eq!(runs[0].event, "schedule");
    // The same minute does not start it again.
    assert_eq!(events::run_due_schedules(ctx).await.unwrap(), 0);
    // After a long stop the schedule only moves on.
    s.f.t.clock.advance(std::time::Duration::from_secs(3 * 3600));
    assert_eq!(events::run_due_schedules(ctx).await.unwrap(), 0);
    let rows = cove_store::actions::schedules::list(ctx.store().reader(), s.repo)
        .await
        .unwrap();
    assert!(rows[0].next_run_at > ctx.now());
}

const CALLER: &str = "name: Caller
on: workflow_dispatch
jobs:
  call:
    uses: ./.gitea/workflows/called.yml
    with:
      who: Grace
";

const CALLED: &str = "name: Called
on:
  workflow_call:
    inputs:
      who:
        type: string
        required: true
jobs:
  say:
    runs-on: linux
    steps: [{run: 'echo ${{ inputs.who }}'}]
";

/// A dispatch plans one file; the reusable workflow it calls must still be found among the others (a real
/// runner run found it missing: the files were cut down to the dispatched one before planning).
#[tokio::test]
async fn a_dispatched_workflow_can_call_a_reusable_one() {
    let s = setup(CALLER).await;
    let git = cove_git::GitRepo::open(cove_git::repo_path(s.f.storage().repos_dir(), s.repo.get())).unwrap();
    git.test_commit(
        "main",
        &[cove_git::code::TestEdit::file(
            ".gitea/workflows/called.yml",
            CALLED,
        )],
        "add the called workflow",
        1_700_000_100,
    )
    .unwrap();
    let alice = user(s.f.alice, false);
    let number = dispatch(&s, &alice, "ci.yml", &[]).await.unwrap();
    let run = s.run(number).await;
    assert_eq!(run.jobs.len(), 1);
    assert_eq!(run.jobs[0].name, "call / say");
    // The called file is no workflow of its own for a dispatch.
    assert_eq!(
        dispatch(&s, &alice, "called.yml", &[]).await.unwrap_err(),
        invalid(&[("workflow", "not_dispatchable")])
    );
}
