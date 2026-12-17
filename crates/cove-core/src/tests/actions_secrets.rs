//! Actions secrets and variables (E22.7): scopes, precedence, sealing, masking and permissions.

use cove_store::actions::config::{self as raw, Kind};

use super::actions_runs::{fetch_task_payload, setup};
use super::repos::{invalid, user};
use super::repos_access::collaborate;
use crate::actions::RunnerScope;
use crate::actions::logs::{self, LogQuery};
use crate::actions::secrets::{self, MASK};
use crate::actions::tasks::{self, LogRow, LogUpload};
use crate::repos::{RepoRef, Role};
use crate::{Actor, Error, PageRequest};

const WORKFLOW: &str = "name: CI
on: push
jobs:
  build:
    runs-on: ${{ vars.LABEL }}
    steps: [{run: make}]
";

#[test]
fn names_are_checked_and_stored_in_upper_case() {
    assert_eq!(secrets::clean_name(" deploy_Key ").unwrap(), "DEPLOY_KEY");
    for (bad, code) in [
        ("", "required"),
        ("1abc", "invalid"),
        ("a-b", "invalid"),
        ("github_token", "reserved"),
        ("GITEA_X", "reserved"),
    ] {
        assert_eq!(
            secrets::clean_name(bad).unwrap_err(),
            invalid(&[("name", code)]),
            "{bad}"
        );
    }
    assert_eq!(
        secrets::clean_name(&"A".repeat(256)).unwrap_err(),
        invalid(&[("name", "too_long")])
    );
}

#[test]
fn masking_replaces_values_and_their_lines() {
    let values = vec!["hunter2-long-secret".to_owned(), "line-two".to_owned()];
    assert_eq!(
        secrets::mask("pw=hunter2-long-secret and line-two", &values),
        format!("pw={MASK} and {MASK}")
    );
    assert_eq!(secrets::mask("nothing here", &values), "nothing here");
}

#[tokio::test]
async fn secrets_are_sealed_never_returned_and_the_narrowest_scope_wins() {
    let s = setup(WORKFLOW).await;
    let ctx = s.f.ctx();
    let alice = user(s.f.alice, false);
    let admin = user(s.f.admin, true);
    let repo = RunnerScope::Repository { repository: s.repo };
    let owner = RunnerScope::Owner { owner: s.f.alice };

    secrets::set_secret(ctx, &admin, RunnerScope::Instance, "token", "from-instance", "")
        .await
        .unwrap();
    secrets::set_secret(ctx, &alice, owner, "token", "from-owner", "note")
        .await
        .unwrap();
    secrets::set_secret(ctx, &alice, owner, "only_owner", "owner-only-value", "")
        .await
        .unwrap();
    secrets::set_variable(
        ctx,
        &alice,
        RunnerScope::Owner { owner: s.f.alice },
        "label",
        "linux",
        "",
    )
    .await
    .unwrap();

    // Stored sealed, listed without values.
    let stored = raw::get(ctx.store().reader(), Kind::Secret, owner.to_store(), "TOKEN")
        .await
        .unwrap()
        .unwrap();
    assert!(stored.value.starts_with("enc:v1:") && !stored.value.contains("from-owner"));
    let listed = secrets::list_secrets(ctx, &alice, owner, PageRequest::first())
        .await
        .unwrap();
    assert_eq!(
        listed.items.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(),
        ["ONLY_OWNER", "TOKEN"]
    );
    assert!(!format!("{listed:?}").contains("from-owner"));

    // A job gets the owner's value, then the repository's, then falls back.
    s.push(None, &s.head).await;
    let runner = s.runner(RunnerScope::Instance, "r", &["linux"]).await;
    let task = fetch_task_payload(&s.f, &runner).await.unwrap();
    assert_eq!(task.secrets["TOKEN"], "from-owner");
    assert_eq!(task.secrets["ONLY_OWNER"], "owner-only-value");
    assert!(task.secrets["GITHUB_TOKEN"].starts_with("cvjt_"));
    assert_eq!(task.secrets["GITEA_TOKEN"], task.secrets["GITHUB_TOKEN"]);
    assert_eq!(task.vars["LABEL"], "linux");

    secrets::set_secret(ctx, &alice, repo, "token", "from-repo", "")
        .await
        .unwrap();
    assert_eq!(
        secrets::effective_secrets(ctx, s.repo, s.f.alice).await.unwrap()["TOKEN"],
        "from-repo"
    );
    secrets::delete_secret(ctx, &alice, repo, "token").await.unwrap();
    secrets::delete_secret(ctx, &alice, owner, "token").await.unwrap();
    assert_eq!(
        secrets::effective_secrets(ctx, s.repo, s.f.alice).await.unwrap()["TOKEN"],
        "from-instance"
    );
    assert_eq!(
        secrets::delete_secret(ctx, &alice, owner, "token")
            .await
            .unwrap_err(),
        Error::NotFound
    );
}

#[tokio::test]
async fn variables_reach_the_plan_and_are_read_back() {
    let s = setup(WORKFLOW).await;
    let ctx = s.f.ctx();
    let alice = user(s.f.alice, false);
    let repo = RunnerScope::Repository { repository: s.repo };
    secrets::set_variable(ctx, &alice, repo, "label", "special", "where it runs")
        .await
        .unwrap();
    let got = secrets::get_variable(ctx, &alice, repo, "LABEL").await.unwrap();
    assert_eq!((got.value.as_str(), got.name.as_str()), ("special", "LABEL"));
    secrets::set_variable(ctx, &alice, repo, "label", "special2", "")
        .await
        .unwrap();
    secrets::set_variable(ctx, &alice, repo, "label", "special", "")
        .await
        .unwrap();
    assert_eq!(
        secrets::list_variables(ctx, &alice, repo, PageRequest::first())
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    s.push(None, &s.head).await;
    assert_eq!(s.run(1).await.status, crate::actions::runs::Status::Waiting);
    // The job waits for a runner with the label the variable gave.
    let other = s.runner(RunnerScope::Instance, "other", &["linux"]).await;
    assert!(fetch_task_payload(&s.f, &other).await.is_none());
    let right = s.runner(RunnerScope::Instance, "right", &["special"]).await;
    let task = fetch_task_payload(&s.f, &right).await.unwrap();
    assert_eq!(task.vars["LABEL"], "special");
}

#[tokio::test]
async fn log_lines_are_masked_before_they_are_stored() {
    let s = setup(WORKFLOW).await;
    let ctx = s.f.ctx();
    let alice = user(s.f.alice, false);
    secrets::set_variable(
        ctx,
        &alice,
        RunnerScope::Repository { repository: s.repo },
        "label",
        "linux",
        "",
    )
    .await
    .unwrap();
    secrets::set_secret(
        ctx,
        &alice,
        RunnerScope::Owner { owner: s.f.alice },
        "api_key",
        "sk-live-0123456789",
        "",
    )
    .await
    .unwrap();
    s.push(None, &s.head).await;
    let runner = s.runner(RunnerScope::Instance, "r", &["linux"]).await;
    let task = fetch_task_payload(&s.f, &runner).await.unwrap();
    tasks::update_log(
        ctx,
        &runner,
        LogUpload {
            task_id: task.id,
            index: 0,
            rows: ["curl -H sk-live-0123456789 x", "fine"]
                .iter()
                .map(|l| LogRow {
                    time: None,
                    content: (*l).to_owned(),
                })
                .collect(),
            no_more: false,
        },
    )
    .await
    .unwrap();
    let job = s.run(1).await.jobs[0].id;
    let log = logs::get_job_log(
        ctx,
        &Actor::Anonymous,
        RepoRef::Id(s.repo),
        1,
        job,
        LogQuery::Range { from: 0, limit: 10 },
    )
    .await
    .unwrap();
    assert_eq!(log.lines[0].text, format!("curl -H {MASK} x"));
    assert_eq!(log.lines[1].text, "fine");
}

#[tokio::test]
async fn only_those_who_manage_the_scope_may_touch_its_secrets() {
    let s = setup(WORKFLOW).await;
    let ctx = s.f.ctx();
    let bob = user(s.f.bob, false);
    let alice = user(s.f.alice, false);
    let repo = RunnerScope::Repository { repository: s.repo };
    assert!(secrets::set_secret(ctx, &bob, repo, "x", "v", "").await.is_err());
    collaborate(&s.f, s.repo, s.f.bob, Role::Write).await;
    assert_eq!(
        secrets::set_secret(ctx, &bob, repo, "x", "v", "")
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    assert_eq!(
        secrets::list_secrets(ctx, &bob, repo, PageRequest::first())
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    assert_eq!(
        secrets::set_secret(ctx, &alice, RunnerScope::Instance, "x", "v", "")
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    assert_eq!(
        secrets::set_secret(ctx, &alice, repo, "x", "", "")
            .await
            .unwrap_err(),
        invalid(&[("value", "required")])
    );
}
