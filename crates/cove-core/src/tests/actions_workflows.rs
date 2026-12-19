//! Workflow planning (E22.2): a corpus of workflow files and the jobs each plans to, reading the files
//! from a commit, the trigger filters on real pushes and the commit message markers.

use std::collections::BTreeMap;
use std::path::PathBuf;

use cove_git::GitRepo;
use cove_git::code::TestEdit;
use cove_git::repo_path;
use serde_json::json;

use super::repos::Fixture;
use crate::actions::contexts::{EventFacts, RepoFacts};
use crate::actions::discover::{self, WorkflowFile};
use crate::actions::workflow::{PlanContext, Workflow};
use crate::repos::Visibility;

const T: i64 = 1_767_225_600;

fn corpus_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/tests/actions_corpus")
}

/// What a planned job looks like in `*.expected`: `name | needs | runs-on [| skipped]`.
fn line(job: &crate::actions::workflow::PlannedJob) -> String {
    let join = |items: &[String]| {
        if items.is_empty() {
            "-".to_owned()
        } else {
            items.join(",")
        }
    };
    let mut text = format!("{} | {} | {}", job.name, join(&job.needs), join(&job.runs_on));
    if job.skipped {
        text.push_str(" | skipped");
    }
    text
}

#[test]
fn the_corpus_plans_to_the_expected_jobs() {
    let mut checked = 0;
    // `lib-*.yml` are called workflows: no case of their own, but files of every commit.
    let mut library_files: Vec<(String, String)> = Vec::new();
    for entry in std::fs::read_dir(corpus_dir()).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        if name.starts_with("lib-") {
            library_files.push((
                format!(".gitea/workflows/{name}"),
                std::fs::read_to_string(&path).unwrap(),
            ));
        }
    }
    let library: Vec<(&str, &str)> = library_files
        .iter()
        .map(|(p, t)| (p.as_str(), t.as_str()))
        .collect();
    for entry in std::fs::read_dir(corpus_dir()).unwrap() {
        let path = entry.unwrap().path();
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if (ext != "yml" && ext != "yaml")
            || path
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("lib-"))
        {
            continue;
        }
        let stem = path.file_stem().unwrap().to_str().unwrap().to_owned();
        let expected = std::fs::read_to_string(corpus_dir().join(format!("{stem}.expected"))).unwrap();
        let mut lines = expected.lines().peekable();
        let (event, git_ref) = match lines.peek().and_then(|l| l.strip_prefix("# event: ")) {
            Some(spec) => {
                let (event, git_ref) = spec.split_once(' ').unwrap();
                let (event, git_ref) = (event.to_owned(), git_ref.to_owned());
                lines.next();
                (event, git_ref)
            }
            None => ("push".to_owned(), "refs/heads/main".to_owned()),
        };
        let workflow = Workflow::parse(
            &format!(".gitea/workflows/{}", path.file_name().unwrap().to_str().unwrap()),
            &std::fs::read_to_string(&path).unwrap(),
        )
        .unwrap_or_else(|e| panic!("{stem}: {e}"));
        let plan = workflow
            .plan_with(
                &PlanContext {
                    github: json!({"event_name": event, "ref": git_ref}),
                    vars: BTreeMap::new(),
                    inputs: serde_json::Value::Null,
                },
                &library,
            )
            .unwrap_or_else(|e| panic!("{stem}: {e}"));
        let got: Vec<String> = plan.jobs.iter().map(line).collect();
        let want: Vec<String> = lines.map(str::to_owned).collect();
        assert_eq!(got, want, "{stem}");
        checked += 1;
    }
    assert_eq!(checked, 15);
}

fn facts(event: &str, git_ref: &str) -> (RepoFacts, EventFacts) {
    (
        RepoFacts {
            owner: "alice".to_owned(),
            name: "demo".to_owned(),
            default_branch: "main".to_owned(),
            private: false,
        },
        EventFacts {
            name: event.to_owned(),
            git_ref: git_ref.to_owned(),
            sha: "a".repeat(40),
            before: None,
            base_ref: "main".to_owned(),
            head_ref: "topic".to_owned(),
            action: (event == "pull_request").then(|| "opened".to_owned()),
            pull_number: (event == "pull_request").then_some(1),
            pull_title: "A change".to_owned(),
            actor: "alice".to_owned(),
            commit_message: "msg".to_owned(),
            extra: serde_json::Value::Null,
            inputs: serde_json::Value::Null,
        },
    )
}

fn file(path: &str, content: &str) -> WorkflowFile {
    WorkflowFile {
        path: path.to_owned(),
        content: content.to_owned(),
    }
}

const CI: &str = "name: CI\non:\n  push:\n    branches: [main]\n    paths: ['src/**']\njobs:\n  a:\n    runs-on: x\n    steps: []\n";
const ALWAYS: &str = "name: All\non: [push, pull_request]\njobs:\n  b:\n    runs-on: x\n    steps: []\n";

#[tokio::test]
async fn an_event_starts_the_workflows_its_filters_let_through_and_reports_the_broken_ones() {
    let f = Fixture::new().await;
    let ctx = f.ctx();
    let files = [
        file(".gitea/workflows/ci.yml", CI),
        file(".gitea/workflows/all.yml", ALWAYS),
        file(".gitea/workflows/broken.yml", "on: push\njobs: {}\n"),
        file(".gitea/workflows/bad-yaml.yml", "on: [push\n"),
    ];
    let vars = BTreeMap::new();
    let (repo, event) = facts("push", "refs/heads/main");
    let src = vec!["src/lib.rs".to_owned()];
    let docs = vec!["README.md".to_owned()];

    let plan = discover::plan_event(ctx, &repo, &event, &files, Some(&src), &vars);
    assert_eq!(
        plan.runs.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
        ["CI", "All"]
    );
    assert_eq!(plan.problems.len(), 2);
    assert!(plan.problems.iter().any(|p| p.path.ends_with("broken.yml")));
    assert!(plan.problems.iter().any(|p| p.path.ends_with("bad-yaml.yml")));

    // The path filter keeps CI out when only documentation changed.
    let plan = discover::plan_event(ctx, &repo, &event, &files, Some(&docs), &vars);
    assert_eq!(
        plan.runs.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
        ["All"]
    );

    // Another branch; a pull request.
    let (repo, other) = facts("push", "refs/heads/dev");
    let plan = discover::plan_event(ctx, &repo, &other, &files, None, &vars);
    assert_eq!(plan.runs.len(), 1);
    let (repo, pull) = facts("pull_request", "refs/pull/1/head");
    let plan = discover::plan_event(ctx, &repo, &pull, &files, None, &vars);
    assert_eq!(
        plan.runs.iter().map(|r| r.file.as_str()).collect::<Vec<_>>(),
        [".gitea/workflows/all.yml"]
    );
}

#[test]
fn commit_messages_can_switch_the_workflows_off() {
    for message in [
        "fix [skip ci]",
        "[CI SKIP] wip",
        "docs [no ci]",
        "x [skip actions]",
        "y [actions skip]",
    ] {
        assert!(discover::skips_workflows(message), "{message}");
    }
    assert!(!discover::skips_workflows("skip the ci step"));
}

#[tokio::test]
async fn workflow_files_come_from_the_commit_and_gitea_wins_over_github() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let git = GitRepo::open(repo_path(f.storage().repos_dir(), repo.id.get())).unwrap();
    // No workflows yet.
    let first = git
        .test_commit("main", &[TestEdit::file("README.md", "x")], "first", T)
        .unwrap();
    let head = first.to_hex();
    assert!(
        discover::read_workflow_files(f.ctx(), repo.id, &head)
            .await
            .unwrap()
            .is_empty()
    );

    let second = git
        .test_commit(
            "main",
            &[
                TestEdit::file(".github/workflows/old.yml", ALWAYS),
                TestEdit::file(".gitea/workflows/ci.yml", CI),
                TestEdit::file(".gitea/workflows/notes.txt", "not a workflow"),
                TestEdit::file(".gitea/workflows/b.yaml", ALWAYS),
            ],
            "workflows",
            T + 1,
        )
        .unwrap();
    let head = second.to_hex();
    let files = discover::read_workflow_files(f.ctx(), repo.id, &head)
        .await
        .unwrap();
    assert_eq!(
        files.iter().map(|w| w.path.as_str()).collect::<Vec<_>>(),
        [".gitea/workflows/b.yaml", ".gitea/workflows/ci.yml"],
        "only the first directory that exists, only .yml and .yaml"
    );
    assert_eq!(files[1].content, CI);

    // Only .github exists at the first commit of it.
    let git2 = GitRepo::open(repo_path(f.storage().repos_dir(), repo.id.get())).unwrap();
    let legacy = git2
        .test_commit(
            "legacy",
            &[TestEdit::file(".github/workflows/old.yml", ALWAYS)],
            "legacy",
            T + 2,
        )
        .unwrap()
        .to_hex();
    let files = discover::read_workflow_files(f.ctx(), repo.id, &legacy)
        .await
        .unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, ".github/workflows/old.yml");

    // The changed paths of a push.
    let before = first.to_hex();
    let changed = discover::changed_paths(f.ctx(), repo.id, Some(&before), &head, false)
        .await
        .unwrap();
    assert!(changed.contains(&".gitea/workflows/ci.yml".to_owned()));
    assert!(!changed.contains(&"README.md".to_owned()));
}

/// The corpus workflows run end to end with a fake runner: the plan becomes jobs, the jobs go to the runner
/// in the order of their `needs`, and the run ends the way Gitea's would (E22.14).
mod end_to_end {
    use super::super::actions_runs::{fetch, report, setup};
    use crate::actions::RunnerScope;
    use crate::actions::runs::Status;
    use crate::actions::tasks::{self, TaskResult};

    fn corpus(name: &str) -> String {
        std::fs::read_to_string(super::corpus_dir().join(name)).unwrap()
    }

    #[tokio::test]
    async fn a_diamond_runs_in_order_and_the_always_job_reports_after_a_failure() {
        let s = setup(&corpus("diamond.yml")).await;
        s.push(None, &s.head).await;
        let runner = s
            .runner(RunnerScope::Repository { repository: s.repo }, "r", &["linux"])
            .await;
        let mut order = Vec::new();
        // prepare passes, left fails, right passes: report (if: always()) still runs, deploy is skipped.
        for result in [
            TaskResult::Success,
            TaskResult::Failure,
            TaskResult::Success,
            TaskResult::Success,
        ] {
            let (task, name) = fetch(&s.f, &runner).await.expect("a task");
            order.push(name);
            tasks::update_task(s.f.ctx(), &runner, report(task, result))
                .await
                .unwrap();
        }
        assert_eq!(order, ["prepare", "left", "right", "report"]);
        assert!(fetch(&s.f, &runner).await.is_none());
        let run = s.run(1).await;
        assert_eq!(run.status, Status::Failure);
        let states: Vec<_> = run.jobs.iter().map(|j| (j.key.as_str(), j.status)).collect();
        assert_eq!(
            states,
            [
                ("prepare", Status::Success),
                ("left", Status::Failure),
                ("right", Status::Success),
                ("report", Status::Success),
                ("deploy", Status::Skipped),
            ]
        );
    }

    #[tokio::test]
    async fn a_matrix_makes_one_job_per_cell_for_a_runner_with_the_cells_label() {
        let s = setup(&corpus("matrix-include.yml")).await;
        s.push(None, &s.head).await;
        // A runner that only has the linux label gets nothing: the cells ask for ubuntu and windows.
        let linux = s
            .runner(
                RunnerScope::Repository { repository: s.repo },
                "linux",
                &["linux"],
            )
            .await;
        assert!(fetch(&s.f, &linux).await.is_none());
        let both = s
            .runner(
                RunnerScope::Repository { repository: s.repo },
                "both",
                &["ubuntu-latest", "windows-latest"],
            )
            .await;
        let mut names = Vec::new();
        while let Some((task, name)) = fetch(&s.f, &both).await {
            names.push(name);
            tasks::update_task(s.f.ctx(), &both, report(task, TaskResult::Success))
                .await
                .unwrap();
        }
        assert_eq!(names, ["test (ubuntu-latest)", "test (windows-latest)"]);
        assert_eq!(s.run(1).await.status, Status::Success);
    }

    #[tokio::test]
    async fn a_reusable_workflow_runs_as_its_jobs_between_the_jobs_around_it() {
        use cove_git::{GitRepo, code::TestEdit, repo_path};
        let s = setup(&corpus("reusable-call.yml")).await;
        // The commit that has the called workflow too.
        let git = GitRepo::open(repo_path(s.f.storage().repos_dir(), s.repo.get())).unwrap();
        let head = git
            .test_commit(
                "main",
                &[
                    TestEdit::file(
                        ".gitea/workflows/ci.yml",
                        corpus("reusable-call.yml").replace("suite: unit", "suite: integration"),
                    ),
                    TestEdit::file(".gitea/workflows/lib-test.yml", corpus("lib-test.yml")),
                ],
                "add the called workflow",
                super::T + 5,
            )
            .unwrap()
            .to_hex();
        s.push(None, &head).await;
        let runner = s
            .runner(
                RunnerScope::Repository { repository: s.repo },
                "r",
                &["ubuntu-latest", "linux"],
            )
            .await;
        let mut order = Vec::new();
        while let Some((task, name)) = fetch(&s.f, &runner).await {
            order.push(name);
            tasks::update_task(s.f.ctx(), &runner, report(task, TaskResult::Success))
                .await
                .unwrap();
        }
        assert_eq!(
            order,
            ["prepare", "test / lint", "test / run", "test / skipme", "publish"]
        );
        assert_eq!(s.run(1).await.status, Status::Success);
    }

    #[tokio::test]
    async fn a_workflow_for_pull_requests_starts_nothing_on_a_push() {
        let s = setup(&corpus("pull-request-checks.yml")).await;
        // The workflow listens to pull requests only; a push starts nothing.
        s.push(None, &s.head).await;
        assert!(s.runs().await.is_empty());
    }
}
