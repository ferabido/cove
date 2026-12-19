//! Actions runs (E22.3): the state machine of jobs and runs, the assignment of jobs to runners, cancel,
//! rerun, approval, concurrency groups and the reaper.

use std::time::Duration;

use cove_git::GitRepo;
use cove_git::code::TestEdit;
use cove_git::repo_path;
use cove_store::ids::RepoId;

use super::repos::{Fixture, user};
use crate::actions::RunnerScope;
use crate::actions::contexts::EventFacts;
use crate::actions::runners::{self, RegisterRunner, RunnerAuth};
use crate::actions::runs::{self, Run, RunQuery, Start, Status};
use crate::actions::tasks::{self, TaskReport, TaskResult};
use crate::actor::ActorRef;
use crate::events::{PushedRef, RepositoryPushed};
use crate::repos::{RepoRef, Visibility};
use crate::{Actor, Error, PageRequest};

const T: i64 = 1_767_225_600;

/// A repository with a workflow on `main`.
pub(super) struct Setup {
    pub(super) f: Fixture,
    pub(super) repo: RepoId,
    pub(super) head: String,
}

pub(super) async fn setup(workflow: &str) -> Setup {
    setup_with(workflow, Visibility::Public).await
}

pub(super) async fn setup_with(workflow: &str, visibility: Visibility) -> Setup {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "demo", visibility).await;
    let git = GitRepo::open(repo_path(f.storage().repos_dir(), repo.id.get())).unwrap();
    let head = git
        .test_commit(
            "main",
            &[TestEdit::file(".gitea/workflows/ci.yml", workflow)],
            "add the workflow",
            T,
        )
        .unwrap()
        .to_hex();
    Setup {
        f,
        repo: repo.id,
        head,
    }
}

impl Setup {
    /// A new commit on `main` that changes `file`.
    pub(super) fn commit(&self, file: &str, message: &str, at: i64) -> String {
        let git = GitRepo::open(repo_path(self.f.storage().repos_dir(), self.repo.get())).unwrap();
        git.test_commit("main", &[TestEdit::file(file, "x")], message, T + at)
            .unwrap()
            .to_hex()
    }

    pub(super) async fn push(&self, old: Option<&str>, new: &str) {
        let pushed = RepositoryPushed::new(
            self.repo,
            self.f.alice,
            "demo",
            vec![PushedRef::new(
                "refs/heads/main",
                old.map(str::to_owned),
                Some(new.to_owned()),
            )],
            None,
            Vec::new(),
        );
        runs::on_push(self.f.ctx(), &pushed, ActorRef::User { user: self.f.alice })
            .await
            .unwrap();
    }

    pub(super) async fn runs(&self) -> Vec<Run> {
        runs::list_runs(
            self.f.ctx(),
            &Actor::Anonymous,
            RepoRef::Id(self.repo),
            RunQuery::default(),
            PageRequest::first(),
        )
        .await
        .unwrap()
        .items
    }

    pub(super) async fn run(&self, number: i64) -> Run {
        runs::get_run(self.f.ctx(), &Actor::Anonymous, RepoRef::Id(self.repo), number)
            .await
            .unwrap()
    }

    pub(super) async fn runner(&self, scope: RunnerScope, name: &str, labels: &[&str]) -> RunnerAuth {
        let ctx = self.f.ctx();
        let admin = user(self.f.admin, true);
        let token = runners::reset_registration_token(ctx, &admin, scope)
            .await
            .unwrap();
        let made = runners::register_runner(
            ctx,
            RegisterRunner {
                name: name.to_owned(),
                token: token.value,
                version: "v0.2.11".to_owned(),
                labels: labels.iter().map(|l| (*l).to_owned()).collect(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        runners::authenticate_runner(ctx, &made.runner.uuid, &made.token)
            .await
            .unwrap()
    }
}

pub(super) fn report(task: i64, result: TaskResult) -> TaskReport {
    TaskReport {
        id: task,
        result,
        ..Default::default()
    }
}

/// Fetches a task and returns its id and the job's name from the workflow payload.
pub(super) async fn fetch(f: &Fixture, runner: &RunnerAuth) -> Option<(i64, String)> {
    let got = tasks::fetch_task(f.ctx(), runner, 0).await.unwrap();
    got.task.map(|task| {
        let payload: serde_json::Value = serde_json::from_slice(&task.workflow_payload).unwrap();
        let job = payload["jobs"]
            .as_object()
            .unwrap()
            .values()
            .next()
            .unwrap()
            .clone();
        let name = job["name"].as_str().unwrap_or_default().to_owned();
        (task.id, name)
    })
}

/// Fetches a task and returns what the runner gets.
pub(super) async fn fetch_task_payload(f: &Fixture, runner: &RunnerAuth) -> Option<tasks::TaskPayload> {
    tasks::fetch_task(f.ctx(), runner, 0).await.unwrap().task
}

fn states(run: &Run) -> Vec<(String, Status)> {
    run.jobs.iter().map(|j| (j.key.clone(), j.status)).collect()
}

const CHAIN: &str = "name: Chain
on: push
jobs:
  build:
    runs-on: linux
    steps: [{run: make}]
  test:
    needs: build
    runs-on: linux
    steps: [{run: make test}]
  report:
    needs: test
    if: always()
    runs-on: linux
    steps: [{run: echo}]
  deploy:
    needs: test
    runs-on: linux
    steps: [{run: echo}]
";

#[tokio::test]
async fn a_push_makes_a_run_whose_jobs_follow_their_needs() {
    let s = setup(CHAIN).await;
    s.push(None, &s.head).await;
    let runs = s.runs().await;
    assert_eq!(runs.len(), 1);
    let run = s.run(runs[0].number).await;
    assert_eq!(run.number, 1);
    assert_eq!(run.workflow_name, "Chain");
    assert_eq!(run.event, "push");
    assert_eq!(run.status, Status::Waiting);
    assert_eq!(
        states(&run),
        [
            ("build".into(), Status::Waiting),
            ("test".into(), Status::Blocked),
            ("report".into(), Status::Blocked),
            ("deploy".into(), Status::Blocked),
        ]
    );

    let runner = s
        .runner(RunnerScope::Repository { repository: s.repo }, "r1", &["linux"])
        .await;
    let (build, _) = fetch(&s.f, &runner).await.unwrap();
    assert_eq!(s.run(1).await.status, Status::Running);
    assert!(fetch(&s.f, &runner).await.is_none(), "test waits for build");

    // build passes, test starts and fails: report (with an if) runs anyway, deploy is skipped.
    tasks::update_task(s.f.ctx(), &runner, report(build, TaskResult::Success))
        .await
        .unwrap();
    assert_eq!(s.run(1).await.jobs[1].status, Status::Waiting);
    let (test, _) = fetch(&s.f, &runner).await.unwrap();
    let updated = tasks::update_task(s.f.ctx(), &runner, report(test, TaskResult::Failure))
        .await
        .unwrap();
    assert_eq!(updated.result, TaskResult::Failure);
    assert_eq!(
        states(&s.run(1).await),
        [
            ("build".into(), Status::Success),
            ("test".into(), Status::Failure),
            ("report".into(), Status::Waiting),
            ("deploy".into(), Status::Skipped),
        ]
    );
    let (last, _) = fetch(&s.f, &runner).await.unwrap();
    tasks::update_task(s.f.ctx(), &runner, report(last, TaskResult::Success))
        .await
        .unwrap();
    let run = s.run(1).await;
    assert_eq!(run.status, Status::Failure, "one job failed");
    assert!(run.stopped_at.is_some() && run.started_at.is_some());

    // A report on an ended task changes nothing and says how it ended.
    let again = tasks::update_task(s.f.ctx(), &runner, report(build, TaskResult::Failure))
        .await
        .unwrap();
    assert_eq!(again.result, TaskResult::Success);
    assert_eq!(s.run(1).await.jobs[0].status, Status::Success);
}

#[test]
fn a_run_is_as_done_as_its_jobs() {
    use Status::*;
    assert_eq!(runs::aggregate(&[]), Skipped);
    assert_eq!(runs::aggregate(&[Skipped, Skipped]), Skipped);
    assert_eq!(runs::aggregate(&[Success, Skipped]), Success);
    assert_eq!(runs::aggregate(&[Success, Failure]), Failure);
    assert_eq!(runs::aggregate(&[Success, Cancelled]), Cancelled);
    assert_eq!(runs::aggregate(&[Success, Running, Blocked]), Running);
    assert_eq!(runs::aggregate(&[Success, Waiting, Blocked]), Waiting);
    assert_eq!(runs::aggregate(&[Success, Blocked]), Blocked);
}

const PAIR: &str = "on: push
jobs:
  on-linux:
    runs-on: [linux, x64]
    steps: [{run: a}]
  on-mac:
    runs-on: macos
    steps: [{run: b}]
  anywhere:
    runs-on: linux
    steps: [{run: c}]
";

#[tokio::test]
async fn jobs_go_to_runners_with_the_labels_and_the_scope() {
    let s = setup(PAIR).await;
    let other = s.f.create(s.f.bob, "other", Visibility::Public).await;
    s.push(None, &s.head).await;

    let wrong_repo = s
        .runner(
            RunnerScope::Repository { repository: other.id },
            "alien",
            &["linux", "x64", "macos"],
        )
        .await;
    let wrong_owner = s
        .runner(
            RunnerScope::Owner { owner: s.f.bob },
            "bobs",
            &["linux", "x64", "macos"],
        )
        .await;
    let linux_only = s
        .runner(RunnerScope::Repository { repository: s.repo }, "lin", &["linux"])
        .await;
    let mac = s
        .runner(
            RunnerScope::Owner { owner: s.f.alice },
            "mac",
            &["macos:host", "linux"],
        )
        .await;
    let everything = s
        .runner(RunnerScope::Instance, "all", &["linux", "x64", "macos"])
        .await;

    assert!(fetch(&s.f, &wrong_repo).await.is_none(), "another repository");
    assert!(fetch(&s.f, &wrong_owner).await.is_none(), "another owner");

    // The oldest job a runner can take: the two-label job needs x64, which `linux_only` lacks.
    let (_, name) = fetch(&s.f, &linux_only).await.unwrap();
    assert_eq!(name, "anywhere");
    assert!(fetch(&s.f, &linux_only).await.is_none());
    let (_, name) = fetch(&s.f, &mac).await.unwrap();
    assert_eq!(
        name, "on-mac",
        "the label name counts, not what stands after the colon"
    );
    let (_, name) = fetch(&s.f, &everything).await.unwrap();
    assert_eq!(name, "on-linux");
    assert!(fetch(&s.f, &everything).await.is_none(), "nothing is left");
    let run = s.run(1).await;
    assert!(run.jobs.iter().all(|j| j.status == Status::Running));
    assert_eq!(run.status, Status::Running);

    // A job is taken once: three tasks, three runners.
    let mut tasks: Vec<_> = run.jobs.iter().map(|j| j.task.unwrap()).collect();
    tasks.dedup();
    assert_eq!(tasks.len(), 3);
}

#[tokio::test]
async fn a_disabled_runner_gets_nothing_and_the_version_shortcut_skips_the_search() {
    let s = setup(CHAIN).await;
    let runner = s.runner(RunnerScope::Instance, "r", &["linux"]).await;
    let version = tasks::fetch_task(s.f.ctx(), &runner, 0)
        .await
        .unwrap()
        .tasks_version;
    s.push(None, &s.head).await;
    let after = tasks::fetch_task(s.f.ctx(), &runner, version).await;
    // The new job moved the version, so the runner is not told "nothing new".
    let after = after.unwrap();
    assert!(after.task.is_some());
    assert!(after.tasks_version > version);
    // Nothing changed since: no search.
    let same = tasks::fetch_task(s.f.ctx(), &runner, after.tasks_version)
        .await
        .unwrap();
    assert!(same.task.is_none());

    // A disabled runner is told there is nothing, whatever waits.
    let mut disabled = runner.clone();
    disabled.disabled = true;
    assert!(
        tasks::fetch_task(s.f.ctx(), &disabled, 0)
            .await
            .unwrap()
            .task
            .is_none()
    );
}

#[tokio::test]
async fn a_run_is_cancelled_and_its_runner_learns_it_with_the_next_report() {
    let s = setup(CHAIN).await;
    s.push(None, &s.head).await;
    let runner = s.runner(RunnerScope::Instance, "r", &["linux"]).await;
    let (build, _) = fetch(&s.f, &runner).await.unwrap();

    // Not allowed without write access.
    let bob = user(s.f.bob, false);
    assert!(
        runs::cancel_run(s.f.ctx(), &bob, RepoRef::Id(s.repo), 1)
            .await
            .is_err()
    );
    assert_eq!(
        runs::cancel_run(s.f.ctx(), &Actor::Anonymous, RepoRef::Id(s.repo), 1)
            .await
            .unwrap_err(),
        Error::Unauthenticated
    );

    let alice = user(s.f.alice, false);
    let run = runs::cancel_run(s.f.ctx(), &alice, RepoRef::Id(s.repo), 1)
        .await
        .unwrap();
    assert_eq!(run.status, Status::Cancelled);
    assert!(run.jobs.iter().all(|j| j.status == Status::Cancelled));
    // The runner is told with its next report.
    let told = tasks::update_task(s.f.ctx(), &runner, report(build, TaskResult::Unspecified))
        .await
        .unwrap();
    assert_eq!(told.result, TaskResult::Cancelled);
    // Cancelling again changes nothing.
    assert_eq!(
        runs::cancel_run(s.f.ctx(), &alice, RepoRef::Id(s.repo), 1)
            .await
            .unwrap()
            .status,
        Status::Cancelled
    );

    // Run again: every job gets another attempt with its own task.
    let again = runs::rerun(s.f.ctx(), &alice, RepoRef::Id(s.repo), 1)
        .await
        .unwrap();
    assert_eq!(again.status, Status::Waiting);
    assert!(again.jobs.iter().all(|j| j.attempt == 2));
    assert_eq!(again.jobs[0].status, Status::Waiting);
    let (second, _) = fetch(&s.f, &runner).await.unwrap();
    assert_ne!(second, build, "a new task");
    assert_eq!(
        runs::rerun(s.f.ctx(), &alice, RepoRef::Id(s.repo), 1)
            .await
            .unwrap_err(),
        Error::conflict(crate::error::codes::NOT_DONE)
    );
}

#[tokio::test]
async fn a_run_that_needs_approval_waits_for_it() {
    let s = setup(CHAIN).await;
    let (repo, event) = {
        let repo = runs::repo_facts(s.f.ctx(), s.repo).await.unwrap();
        let event = EventFacts {
            name: "push".into(),
            git_ref: "refs/heads/main".into(),
            sha: s.head.clone(),
            before: None,
            base_ref: String::new(),
            head_ref: String::new(),
            action: None,
            pull_number: None,
            pull_title: String::new(),
            actor: "mallory".into(),
            commit_message: "x".into(),
            extra: serde_json::Value::Null,
            inputs: serde_json::Value::Null,
        };
        (repo, event)
    };
    runs::start_runs(
        s.f.ctx(),
        Start {
            repo,
            repository: s.repo,
            event,
            trigger_user: Some(s.f.bob),
            need_approval: true,
            changed: None,
            compare_base: None,
            only_file: None,
        },
    )
    .await
    .unwrap();
    let run = s.run(1).await;
    assert!(run.need_approval);
    assert_eq!(run.status, Status::Blocked);
    assert!(run.jobs.iter().all(|j| j.status == Status::Blocked));
    let runner = s.runner(RunnerScope::Instance, "r", &["linux"]).await;
    assert!(fetch(&s.f, &runner).await.is_none());

    let bob = user(s.f.bob, false);
    assert!(
        runs::approve_run(s.f.ctx(), &bob, RepoRef::Id(s.repo), 1)
            .await
            .is_err()
    );
    let alice = user(s.f.alice, false);
    let run = runs::approve_run(s.f.ctx(), &alice, RepoRef::Id(s.repo), 1)
        .await
        .unwrap();
    assert!(!run.need_approval);
    assert_eq!(run.approved_by, Some(s.f.alice));
    assert_eq!(run.jobs[0].status, Status::Waiting);
    assert!(fetch(&s.f, &runner).await.is_some());
    assert_eq!(
        runs::approve_run(s.f.ctx(), &alice, RepoRef::Id(s.repo), 1)
            .await
            .unwrap_err(),
        Error::conflict(crate::error::codes::NOT_WAITING)
    );
}

const GROUPED: &str = "on: push
concurrency:
  group: deploy-${{ github.ref }}
  cancel-in-progress: CANCEL
jobs:
  go:
    runs-on: linux
    steps: [{run: a}]
";

#[tokio::test]
async fn a_concurrency_group_cancels_the_run_before_it() {
    let s = setup(&GROUPED.replace("CANCEL", "true")).await;
    s.push(None, &s.head).await;
    let runner = s.runner(RunnerScope::Instance, "r", &["linux"]).await;
    let (first, _) = fetch(&s.f, &runner).await.unwrap();
    let second = s.commit("a.txt", "second", 1);
    s.push(Some(&s.head), &second).await;
    assert_eq!(s.run(1).await.status, Status::Cancelled);
    assert_eq!(s.run(2).await.status, Status::Waiting);
    let told = tasks::update_task(s.f.ctx(), &runner, report(first, TaskResult::Unspecified))
        .await
        .unwrap();
    assert_eq!(told.result, TaskResult::Cancelled);
}

#[tokio::test]
async fn a_concurrency_group_without_cancelling_queues_and_keeps_the_newest() {
    let s = setup(&GROUPED.replace("CANCEL", "false")).await;
    s.push(None, &s.head).await;
    let runner = s.runner(RunnerScope::Instance, "r", &["linux"]).await;
    let (first, _) = fetch(&s.f, &runner).await.unwrap();
    let second = s.commit("a.txt", "second", 1);
    s.push(Some(&s.head), &second).await;
    let third = s.commit("b.txt", "third", 2);
    s.push(Some(&second), &third).await;

    assert_eq!(s.run(1).await.status, Status::Running);
    assert_eq!(
        s.run(2).await.status,
        Status::Cancelled,
        "replaced by a newer waiting run"
    );
    assert_eq!(s.run(3).await.status, Status::Blocked);
    assert!(fetch(&s.f, &runner).await.is_none(), "the group is busy");

    tasks::update_task(s.f.ctx(), &runner, report(first, TaskResult::Success))
        .await
        .unwrap();
    assert_eq!(s.run(3).await.status, Status::Waiting, "the group is free");
    assert!(fetch(&s.f, &runner).await.is_some());
}

#[tokio::test]
async fn skip_markers_and_other_branches_start_nothing() {
    let s =
        setup("on:\n  push:\n    branches: [release]\njobs:\n  a:\n    runs-on: x\n    steps: []\n").await;
    s.push(None, &s.head).await;
    assert!(s.runs().await.is_empty(), "main is not release");

    let t = setup(CHAIN).await;
    let skipped = t.commit("a.txt", "wip [skip ci]", 1);
    t.push(Some(&t.head), &skipped).await;
    assert!(t.runs().await.is_empty());
    let normal = t.commit("b.txt", "real", 2);
    t.push(Some(&skipped), &normal).await;
    assert_eq!(t.runs().await.len(), 1);
}

#[tokio::test]
async fn the_reaper_fails_tasks_whose_runner_went_silent() {
    let s = setup(CHAIN).await;
    s.push(None, &s.head).await;
    let runner = s.runner(RunnerScope::Instance, "r", &["linux"]).await;
    let (build, _) = fetch(&s.f, &runner).await.unwrap();

    assert_eq!(runs::reap(s.f.ctx()).await.unwrap(), (0, 0));
    // A report keeps the task alive.
    s.f.t.clock.advance(Duration::from_secs(9 * 60));
    tasks::update_task(s.f.ctx(), &runner, report(build, TaskResult::Unspecified))
        .await
        .unwrap();
    s.f.t.clock.advance(Duration::from_secs(9 * 60));
    assert_eq!(runs::reap(s.f.ctx()).await.unwrap(), (0, 0));
    s.f.t.clock.advance(Duration::from_secs(2 * 60));
    assert_eq!(runs::reap(s.f.ctx()).await.unwrap(), (1, 0));
    let run = s.run(1).await;
    assert_eq!(run.jobs[0].status, Status::Failure);
    assert_eq!(run.jobs[1].status, Status::Skipped);
    let told = tasks::update_task(s.f.ctx(), &runner, report(build, TaskResult::Success))
        .await
        .unwrap();
    assert_eq!(told.result, TaskResult::Failure, "too late");

    // Nobody takes the other jobs of another run for a day.
    s.push(Some(&s.head), &s.head).await;
    s.f.t.clock.advance(Duration::from_secs(25 * 3600));
    let (tasks_ended, jobs_ended) = runs::reap(s.f.ctx()).await.unwrap();
    // The `report` job of the first run (an `if`) and the build of the second wait.
    assert_eq!((tasks_ended, jobs_ended), (0, 2));
    assert_eq!(s.run(2).await.jobs[0].status, Status::Cancelled);
}

#[tokio::test]
async fn outputs_reach_the_jobs_that_need_them() {
    let s = setup(CHAIN).await;
    s.push(None, &s.head).await;
    let runner = s.runner(RunnerScope::Instance, "r", &["linux"]).await;
    let (build, _) = fetch(&s.f, &runner).await.unwrap();
    let mut done = report(build, TaskResult::Success);
    done.outputs.insert("version".into(), "1.2.3".into());
    let updated = tasks::update_task(s.f.ctx(), &runner, done).await.unwrap();
    assert_eq!(updated.sent_outputs, ["version"]);
    let next = tasks::fetch_task(s.f.ctx(), &runner, 0)
        .await
        .unwrap()
        .task
        .unwrap();
    let need = &next.needs["build"];
    assert_eq!(need.result, TaskResult::Success);
    assert_eq!(need.outputs["version"], "1.2.3");
    assert_eq!(next.context["event_name"], "push");
    assert_eq!(next.context["repository"], "alice/demo");
    assert_eq!(next.context["sha"], s.head);
    assert!(next.context["token"].as_str().unwrap().starts_with("cvjt_"));
    // Where the runner fetches `actions/checkout` from: without it the runner asks this forge.
    assert_eq!(next.context["gitea_default_actions_url"], "https://github.com");
}

#[tokio::test]
async fn steps_are_stored_as_reported_and_belong_to_the_runner_of_the_task() {
    let s = setup(CHAIN).await;
    s.push(None, &s.head).await;
    let runner = s.runner(RunnerScope::Instance, "r", &["linux"]).await;
    let intruder = s.runner(RunnerScope::Instance, "intruder", &["linux"]).await;
    let (build, _) = fetch(&s.f, &runner).await.unwrap();
    assert_eq!(
        tasks::update_task(s.f.ctx(), &intruder, report(build, TaskResult::Success))
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        tasks::update_task(s.f.ctx(), &runner, report(999_999, TaskResult::Success))
            .await
            .unwrap_err(),
        Error::NotFound
    );
    let mut with_steps = report(build, TaskResult::Unspecified);
    with_steps.reported_steps = vec![
        crate::actions::tasks::StepReport {
            id: 0,
            name: "Set up job".into(),
            stage: 2,
            result: TaskResult::Success,
            ..Default::default()
        },
        crate::actions::tasks::StepReport {
            id: 1,
            name: "make".into(),
            stage: 2,
            ..Default::default()
        },
    ];
    tasks::update_task(s.f.ctx(), &runner, with_steps).await.unwrap();
    let steps = cove_store::actions::runs::steps_of_task(
        s.f.ctx().store().reader(),
        cove_store::ids::ActionTaskId::new(build),
    )
    .await
    .unwrap();
    assert_eq!(steps.len(), 2);
    assert_eq!(
        (steps[0].name.as_str(), steps[0].status.as_str()),
        ("Set up job", "success")
    );
    assert_eq!(steps[1].status, "waiting");
    // When the task fails, the steps still open end with it.
    tasks::update_task(s.f.ctx(), &runner, report(build, TaskResult::Failure))
        .await
        .unwrap();
    let steps = cove_store::actions::runs::steps_of_task(
        s.f.ctx().store().reader(),
        cove_store::ids::ActionTaskId::new(build),
    )
    .await
    .unwrap();
    assert_eq!(steps[1].status, "cancelled");
}

// ---- logs (E22.4) ----

use crate::actions::logs::{self, LogQuery};
use crate::actions::tasks::{LogRow, LogUpload};

fn rows(lines: &[&str]) -> Vec<LogRow> {
    lines
        .iter()
        .map(|l| LogRow {
            time: None,
            content: (*l).to_owned(),
        })
        .collect()
}

fn upload(task: i64, index: i64, lines: &[&str], no_more: bool) -> LogUpload {
    LogUpload {
        task_id: task,
        index,
        rows: rows(lines),
        no_more,
    }
}

async fn texts(s: &Setup, job: cove_store::ids::ActionJobId, query: LogQuery) -> Vec<(i64, String)> {
    logs::get_job_log(s.f.ctx(), &Actor::Anonymous, RepoRef::Id(s.repo), 1, job, query)
        .await
        .unwrap()
        .lines
        .into_iter()
        .map(|l| (l.line, l.text))
        .collect()
}

#[tokio::test]
async fn log_lines_are_stored_once_in_order_and_can_be_queried() {
    let s = setup(CHAIN).await;
    s.push(None, &s.head).await;
    let runner = s.runner(RunnerScope::Instance, "r", &["linux"]).await;
    let (task, _) = fetch(&s.f, &runner).await.unwrap();
    let job = s.run(1).await.jobs[0].id;

    assert_eq!(
        tasks::update_log(s.f.ctx(), &runner, upload(task, 0, &["a", "b", "c"], false))
            .await
            .unwrap(),
        3
    );
    // A repeated and an overlapping range add only what is new.
    assert_eq!(
        tasks::update_log(s.f.ctx(), &runner, upload(task, 0, &["a", "b", "c"], false))
            .await
            .unwrap(),
        3
    );
    assert_eq!(
        tasks::update_log(
            s.f.ctx(),
            &runner,
            upload(task, 2, &["c", "d", "Error: boom"], false)
        )
        .await
        .unwrap(),
        5
    );
    // A gap is not stored; the answer says what the server wants next.
    assert_eq!(
        tasks::update_log(s.f.ctx(), &runner, upload(task, 9, &["x"], false))
            .await
            .unwrap(),
        5
    );

    let all = texts(&s, job, LogQuery::Range { from: 0, limit: 100 }).await;
    assert_eq!(
        all.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>(),
        ["a", "b", "c", "d", "Error: boom"]
    );
    assert_eq!(all[4].0, 4);
    assert_eq!(
        texts(&s, job, LogQuery::Range { from: 3, limit: 1 }).await,
        [(3, "d".to_owned())]
    );
    assert_eq!(
        texts(&s, job, LogQuery::Tail { count: 2 }).await,
        [(3, "d".to_owned()), (4, "Error: boom".to_owned())]
    );
    assert_eq!(
        texts(
            &s,
            job,
            LogQuery::Search {
                text: "ERROR".into(),
                from: 0,
                limit: 10
            }
        )
        .await,
        [(4, "Error: boom".to_owned())]
    );
    assert!(
        texts(
            &s,
            job,
            LogQuery::Search {
                text: "100%".into(),
                from: 0,
                limit: 10
            }
        )
        .await
        .is_empty()
    );
    let view = logs::get_job_log(
        s.f.ctx(),
        &Actor::Anonymous,
        RepoRef::Id(s.repo),
        1,
        job,
        LogQuery::Tail { count: 1 },
    )
    .await
    .unwrap();
    assert_eq!(view.total, 5);
    assert!(!view.complete);
    assert_eq!(
        logs::get_job_log(
            s.f.ctx(),
            &Actor::Anonymous,
            RepoRef::Id(s.repo),
            1,
            job,
            LogQuery::Search {
                text: String::new(),
                from: 0,
                limit: 1
            }
        )
        .await
        .unwrap_err(),
        Error::invalid("text", crate::error::codes::REQUIRED)
    );

    // The last lines come with `no_more`; after that nothing is accepted, and the job result completes it.
    tasks::update_log(s.f.ctx(), &runner, upload(task, 5, &["end"], true))
        .await
        .unwrap();
    assert_eq!(
        tasks::update_log(s.f.ctx(), &runner, upload(task, 6, &["late"], false))
            .await
            .unwrap(),
        6
    );
    tasks::update_task(s.f.ctx(), &runner, report(task, TaskResult::Success))
        .await
        .unwrap();
    let view = logs::get_job_log(
        s.f.ctx(),
        &Actor::Anonymous,
        RepoRef::Id(s.repo),
        1,
        job,
        LogQuery::Tail { count: 1 },
    )
    .await
    .unwrap();
    assert!(view.complete);
    assert_eq!(view.lines[0].text, "end");
}

#[tokio::test]
async fn only_the_runner_of_a_task_logs_to_it_and_private_logs_stay_private() {
    let s = setup(CHAIN).await;
    s.push(None, &s.head).await;
    let runner = s.runner(RunnerScope::Instance, "r", &["linux"]).await;
    let other = s.runner(RunnerScope::Instance, "o", &["linux"]).await;
    let (task, _) = fetch(&s.f, &runner).await.unwrap();
    assert_eq!(
        tasks::update_log(s.f.ctx(), &other, upload(task, 0, &["x"], false))
            .await
            .unwrap_err(),
        Error::NotFound
    );
    let long = "é".repeat(20_000);
    tasks::update_log(s.f.ctx(), &runner, upload(task, 0, &[&long], false))
        .await
        .unwrap();
    let job = s.run(1).await.jobs[0].id;
    let got = texts(&s, job, LogQuery::Range { from: 0, limit: 1 }).await;
    assert!(got[0].1.len() <= crate::actions::tasks::LOG_LINE_MAX_BYTES);

    // A job of another run or repository is not found.
    assert_eq!(
        logs::get_job_log(
            s.f.ctx(),
            &Actor::Anonymous,
            RepoRef::Id(s.repo),
            2,
            job,
            LogQuery::Tail { count: 1 }
        )
        .await
        .unwrap_err(),
        Error::NotFound
    );
}

#[tokio::test]
async fn a_private_repositorys_log_is_not_for_anonymous_readers() {
    let s = setup_with(CHAIN, Visibility::Private).await;
    s.push(None, &s.head).await;
    let job = cove_store::actions::runs::jobs_of_run(
        s.f.ctx().store().reader(),
        cove_store::ids::ActionRunId::new(1),
    )
    .await
    .unwrap()[0]
        .id;
    let tail = || LogQuery::Tail { count: 1 };
    assert!(
        logs::get_job_log(s.f.ctx(), &Actor::Anonymous, RepoRef::Id(s.repo), 1, job, tail())
            .await
            .is_err()
    );
    assert!(
        logs::get_job_log(
            s.f.ctx(),
            &user(s.f.alice, false),
            RepoRef::Id(s.repo),
            1,
            job,
            tail()
        )
        .await
        .is_ok()
    );
}

#[tokio::test]
async fn the_latest_status_of_a_workflow_serves_the_badge() {
    let s = setup(CHAIN).await;
    let anon = Actor::Anonymous;
    let repo = || RepoRef::Id(s.repo);
    assert_eq!(
        runs::latest_status(s.f.ctx(), &anon, repo(), "ci.yml", None)
            .await
            .unwrap(),
        None
    );
    s.push(None, &s.head).await;
    assert_eq!(
        runs::latest_status(s.f.ctx(), &anon, repo(), "ci.yml", None)
            .await
            .unwrap(),
        Some(Status::Waiting)
    );
    assert_eq!(
        runs::latest_status(s.f.ctx(), &anon, repo(), ".gitea/workflows/ci.yml", Some("main"))
            .await
            .unwrap(),
        Some(Status::Waiting)
    );
    assert_eq!(
        runs::latest_status(s.f.ctx(), &anon, repo(), "ci.yml", Some("dev"))
            .await
            .unwrap(),
        None
    );
}

// ---- checks (E22.5) ----

use crate::actions::checks;
use crate::protection::{self, CreateProtectionRule, RuleKind};
use crate::pulls::{self, MergeBlocker, MergeOutcome, MergePullRequest};
use crate::statuses::{self, CommitState};

fn merge_of(world: &super::pulls::World, number: i64) -> MergePullRequest {
    MergePullRequest {
        pull: crate::issues::IssueRef::new(world.repo.clone(), number),
        style: None,
        title: None,
        message: None,
        delete_branch: false,
        expected_head: None,
        expected_base: None,
        override_protection: false,
    }
}

const REQUIRED: &str = "name: CI
on: pull_request
jobs:
  build:
    runs-on: linux
    steps: [{run: make}]
  lint:
    runs-on: linux
    steps: [{run: make lint}]
";

#[test]
fn job_states_map_to_commit_states_and_contexts_follow_gitea() {
    assert_eq!(
        checks::context_of("CI", "build (1.0)", "push"),
        "CI / build (1.0) (push)"
    );
    use CommitState as C;
    for (status, state) in [
        (Status::Blocked, C::Pending),
        (Status::Waiting, C::Pending),
        (Status::Running, C::Running),
        (Status::Success, C::Success),
        (Status::Failure, C::Failure),
        (Status::Cancelled, C::Failure),
        (Status::Skipped, C::Skipped),
    ] {
        assert_eq!(checks::commit_state(status), state, "{status:?}");
    }
}

#[tokio::test]
async fn a_required_workflow_holds_the_merge_until_its_jobs_pass() {
    let w = super::pulls::World::new().await;
    // The workflow is part of the pull request's head; the rule on main requires its jobs by pattern.
    w.branch("feature", ".gitea/workflows/ci.yml", REQUIRED, "Add CI")
        .await;
    let pull = w.open("feature").await;
    let number = pull.issue.number;
    let mut rule = CreateProtectionRule::new(w.repo.clone(), RuleKind::Branch, "main");
    rule.required_contexts = vec!["CI / * (pull_request)".into()];
    protection::create_protection_rule(w.ctx(), &w.alice, rule)
        .await
        .unwrap();

    // Nothing ran yet: the check is missing.
    let blockers = |p: pulls::PullRequest| p.blockers;
    assert!(matches!(
        blockers(w.get(number).await).as_slice(),
        [MergeBlocker::StatusMissing { .. }]
    ));

    // The pull request starts the workflow: both jobs are pending and show in the pull request's data.
    let change = crate::events::IssueChange::new(w.repo_id, pull.issue.id, number);
    runs::on_pull_request(w.ctx(), &change, "opened", ActorRef::User { user: w.f.alice })
        .await
        .unwrap();
    let head = w.get(number).await.head_commit;
    let listed =
        statuses::list_commit_statuses(w.ctx(), &w.alice, w.repo.clone(), &head, PageRequest::first())
            .await
            .unwrap();
    let contexts: Vec<_> = listed.items.iter().map(|s| s.context.as_str()).collect();
    assert_eq!(
        contexts,
        ["CI / build (pull_request)", "CI / lint (pull_request)"]
    );
    assert!(listed.items.iter().all(|s| s.state == CommitState::Pending));
    assert!(
        listed.items[0]
            .target_url
            .contains("/alice/demo/actions/runs/1?job=")
    );
    let shown = w.get(number).await;
    assert_eq!(shown.status.as_ref().unwrap().state, CommitState::Pending);
    assert!(matches!(
        shown.blockers.as_slice(),
        [
            MergeBlocker::StatusPending { .. },
            MergeBlocker::StatusPending { .. }
        ]
    ));
    assert!(
        pulls::merge_pull_request(w.ctx(), &w.alice, merge_of(&w, number))
            .await
            .is_err()
    );

    // A runner takes the jobs; running is still not enough, one failure blocks, both successes release.
    let admin = user(w.f.admin, true);
    let token = runners::reset_registration_token(w.ctx(), &admin, RunnerScope::Instance)
        .await
        .unwrap();
    let made = runners::register_runner(
        w.ctx(),
        RegisterRunner {
            name: "r".into(),
            token: token.value,
            version: "v".into(),
            labels: vec!["linux".into()],
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let runner = runners::authenticate_runner(w.ctx(), &made.runner.uuid, &made.token)
        .await
        .unwrap();
    let first = tasks::fetch_task(w.ctx(), &runner, 0)
        .await
        .unwrap()
        .task
        .unwrap()
        .id;
    let second = tasks::fetch_task(w.ctx(), &runner, 0)
        .await
        .unwrap()
        .task
        .unwrap()
        .id;
    let state_of = |p: &pulls::PullRequest| p.status.as_ref().unwrap().state;
    assert_eq!(
        state_of(&w.get(number).await),
        CommitState::Pending,
        "running counts as pending"
    );
    assert!(
        pulls::merge_pull_request(w.ctx(), &w.alice, merge_of(&w, number))
            .await
            .is_err()
    );

    tasks::update_task(w.ctx(), &runner, report(first, TaskResult::Failure))
        .await
        .unwrap();
    assert_eq!(state_of(&w.get(number).await), CommitState::Failure);
    assert!(
        pulls::merge_pull_request(w.ctx(), &w.alice, merge_of(&w, number))
            .await
            .is_err()
    );

    // Run the failed workflow again: the same contexts are reported again and replace the old states.
    tasks::update_task(w.ctx(), &runner, report(second, TaskResult::Success))
        .await
        .unwrap();
    runs::rerun(w.ctx(), &w.alice, w.repo.clone(), 1).await.unwrap();
    let after =
        statuses::list_commit_statuses(w.ctx(), &w.alice, w.repo.clone(), &head, PageRequest::first())
            .await
            .unwrap();
    assert_eq!(after.items.len(), 2, "one status per context");
    assert!(after.items.iter().all(|s| s.state == CommitState::Pending));
    for _ in 0..2 {
        let task = tasks::fetch_task(w.ctx(), &runner, 0)
            .await
            .unwrap()
            .task
            .unwrap()
            .id;
        tasks::update_task(w.ctx(), &runner, report(task, TaskResult::Success))
            .await
            .unwrap();
    }
    assert_eq!(state_of(&w.get(number).await), CommitState::Success);
    assert!(w.get(number).await.blockers.is_empty());
    match pulls::merge_pull_request(w.ctx(), &w.alice, merge_of(&w, number))
        .await
        .unwrap()
    {
        MergeOutcome::Merged(_) => {}
        other => panic!("{other:?}"),
    }
}

// ---- job tokens (E22.6) ----

use crate::code::{self, ReadFile};
use crate::tokens;

async fn read(ctx: &crate::Ctx, actor: &Actor, repo: RepoId, path: &str) -> Result<String, Error> {
    code::read_file(
        ctx,
        actor,
        ReadFile {
            repo: RepoRef::Id(repo),
            rev: Some("main".to_owned()),
            path: path.to_owned(),
            lines: None,
            max_bytes: None,
        },
    )
    .await
    .map(|f| f.text.unwrap_or_default())
}

#[tokio::test]
async fn a_job_token_reads_its_repository_and_nothing_else() {
    let s = setup_with(CHAIN, Visibility::Private).await;
    let other = s.f.create(s.f.alice, "other", Visibility::Private).await;
    let other_git = GitRepo::open(repo_path(s.f.storage().repos_dir(), other.id.get())).unwrap();
    other_git
        .test_commit("main", &[TestEdit::file("secret.txt", "s3cret")], "x", T)
        .unwrap();
    s.push(None, &s.head).await;
    let runner = s.runner(RunnerScope::Instance, "r", &["linux"]).await;
    let task = tasks::fetch_task(s.f.ctx(), &runner, 0)
        .await
        .unwrap()
        .task
        .unwrap();
    let token = task.context["token"].as_str().unwrap().to_owned();
    assert!(token.starts_with("cvjt_") && token.len() == 45);

    let ctx = s.f.ctx();
    let actor = tokens::authenticate_token(ctx, &token).await.unwrap();
    // Its own repository, though private: the workflow file is readable.
    assert!(
        read(ctx, &actor, s.repo, ".gitea/workflows/ci.yml")
            .await
            .unwrap()
            .contains("name: Chain")
    );
    // Another repository of the same user, even a private one: not found, not forbidden.
    assert_eq!(
        read(ctx, &actor, other.id, "secret.txt").await.unwrap_err(),
        Error::NotFound
    );
    // And nothing can be written: no status, no commit.
    let write = statuses::create_commit_status(
        ctx,
        &actor,
        statuses::CreateCommitStatus {
            repo: RepoRef::Id(s.repo),
            revision: s.head.clone(),
            context: Some("x".into()),
            state: CommitState::Success,
            target_url: None,
            description: None,
        },
    )
    .await;
    assert!(write.is_err(), "read-only");
    // The same user's own token is not limited, which shows the restriction comes from the job token.
    assert!(matches!(&actor, Actor::Token(t) if t.read_only()));

    // `actions/checkout` sends it over git HTTP as Basic `x-access-token:<token>`, in a header of its own.
    let basic = crate::git_auth::GitCredentials::Basic {
        login: "x-access-token".into(),
        secret: crate::users::Password::new(&token),
    };
    let git_actor = crate::git_auth::authenticate(ctx, &basic, None).await.unwrap();
    assert!(matches!(&git_actor, Actor::Token(t) if t.read_only()));

    // Wrong values are not told apart.
    for wrong in [
        "cvjt_".to_owned(),
        format!("cvjt_{}", "0".repeat(40)),
        format!("cvjt_{}", "g".repeat(40)),
        token.replace("cvjt_", "cvjx_"),
    ] {
        assert_eq!(
            tokens::authenticate_token(ctx, &wrong).await.unwrap_err(),
            Error::Unauthenticated,
            "{wrong}"
        );
    }

    // The token lives as long as the task: after its result it is dead.
    tasks::update_task(ctx, &runner, report(task.id, TaskResult::Success))
        .await
        .unwrap();
    assert_eq!(
        tokens::authenticate_token(ctx, &token).await.unwrap_err(),
        Error::Unauthenticated
    );
}

#[tokio::test]
async fn a_cancelled_or_failed_task_takes_its_token_with_it() {
    let s = setup(CHAIN).await;
    s.push(None, &s.head).await;
    let runner = s.runner(RunnerScope::Instance, "r", &["linux"]).await;
    let task = tasks::fetch_task(s.f.ctx(), &runner, 0)
        .await
        .unwrap()
        .task
        .unwrap();
    let token = task.context["token"].as_str().unwrap().to_owned();
    assert!(tokens::authenticate_token(s.f.ctx(), &token).await.is_ok());
    runs::cancel_run(s.f.ctx(), &user(s.f.alice, false), RepoRef::Id(s.repo), 1)
        .await
        .unwrap();
    assert_eq!(
        tokens::authenticate_token(s.f.ctx(), &token).await.unwrap_err(),
        Error::Unauthenticated
    );
}
