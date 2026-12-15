//! Dependencies, time tracking and bulk actions on issues (E10.17, E10.18, E10.19): cycles, the closing
//! rule, hidden issues, the stopwatch, entries and totals, and per-issue failures of bulk changes.

use std::time::Duration;

use cove_store::ids::TimeEntryId;

use super::repos::{Fixture, invalid, user};
use super::repos_access::{collaborate, make_user};
use crate::events::Event;
use crate::issues::{
    self, AddTime, BulkChange, CreateIssue, CreateLabel, CreateMilestone, DependencyChange, IssueRef,
    IssueState, LabelRef, MilestoneRef, Relation, TimeTrackers, UpdateIssueSettings,
};
use crate::repos::{RepoRef, Role, Visibility};
use crate::{Actor, Error, PageRequest, RepoId, codes};

fn ok<T>(result: Result<T, Error>) -> Result<(), Error> {
    result.map(|_| ())
}

async fn new_issue(f: &Fixture, actor: &Actor, repo: RepoId, title: &str) -> IssueRef {
    let issue = issues::create_issue(
        f.ctx(),
        actor,
        CreateIssue {
            repo: repo.into(),
            title: title.to_owned(),
            body: String::new(),
        },
    )
    .await
    .unwrap();
    IssueRef::new(repo, issue.number)
}

fn blocked_by(issue: &IssueRef, other: &IssueRef) -> DependencyChange {
    DependencyChange {
        issue: issue.clone(),
        relation: Relation::BlockedBy,
        other: other.clone(),
    }
}

fn blocks(issue: &IssueRef, other: &IssueRef) -> DependencyChange {
    DependencyChange {
        issue: issue.clone(),
        relation: Relation::Blocks,
        other: other.clone(),
    }
}

async fn close(f: &Fixture, actor: &Actor, issue: &IssueRef) -> Result<(), Error> {
    ok(issues::close_issue(f.ctx(), actor, issue.clone(), issues::StateReason::Completed).await)
}

// ---------------------------------------------------------------------------------------------------
// Dependencies (E10.17)

#[tokio::test]
async fn dependencies_are_linked_both_ways_and_refuse_cycles() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let a = new_issue(&f, &alice, repo.id, "a").await;
    let b = new_issue(&f, &alice, repo.id, "b").await;
    let c = new_issue(&f, &alice, repo.id, "c").await;

    // a is blocked by b; the same link read the other way round is the same row.
    let deps = issues::add_dependency(f.ctx(), &alice, blocked_by(&a, &b))
        .await
        .unwrap();
    assert_eq!(deps.blocked_by.len(), 1);
    assert_eq!(deps.blocked_by[0].number, b.number);
    assert_eq!(deps.open_blockers, 1);
    issues::add_dependency(f.ctx(), &alice, blocks(&b, &a))
        .await
        .unwrap();
    let of_b = issues::list_dependencies(f.ctx(), &alice, b.clone())
        .await
        .unwrap();
    assert_eq!((of_b.blocks.len(), of_b.blocked_by.len()), (1, 0));
    assert_eq!(of_b.blocks[0].number, a.number);
    // Adding it again changed nothing and publishes nothing.
    f.take_events();
    issues::add_dependency(f.ctx(), &alice, blocked_by(&a, &b))
        .await
        .unwrap();
    assert!(f.take_events().is_empty());

    // b is blocked by c: a chain a <- b <- c. c blocked by a would be a cycle, so would b by a, and a by a.
    issues::add_dependency(f.ctx(), &alice, blocked_by(&b, &c))
        .await
        .unwrap();
    assert_eq!(
        ok(issues::add_dependency(f.ctx(), &alice, blocked_by(&c, &a)).await),
        Err(invalid(&[("other", codes::DEPENDENCY_CYCLE)]))
    );
    assert_eq!(
        ok(issues::add_dependency(f.ctx(), &alice, blocks(&a, &b)).await),
        Err(invalid(&[("other", codes::DEPENDENCY_CYCLE)]))
    );
    assert_eq!(
        ok(issues::add_dependency(f.ctx(), &alice, blocked_by(&a, &a)).await),
        Err(invalid(&[("other", codes::INVALID)]))
    );
    // A different direction without a cycle is fine: c blocks nothing else yet, a is blocked by c.
    issues::add_dependency(f.ctx(), &alice, blocked_by(&a, &c))
        .await
        .unwrap();

    // Removal, and removing what is not there.
    let events = {
        f.take_events();
        issues::remove_dependency(f.ctx(), &alice, blocked_by(&a, &c))
            .await
            .unwrap();
        f.take_events()
    };
    assert_eq!(events.len(), 1);
    assert!(matches!(events[0].event, Event::IssueDependencyRemoved(_)));
    issues::remove_dependency(f.ctx(), &alice, blocked_by(&a, &c))
        .await
        .unwrap();
    assert!(f.take_events().is_empty());
}

#[tokio::test]
async fn an_issue_with_open_blockers_cannot_be_closed_unless_the_setting_is_off() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let a = new_issue(&f, &alice, repo.id, "a").await;
    let b = new_issue(&f, &alice, repo.id, "b").await;
    issues::add_dependency(f.ctx(), &alice, blocked_by(&a, &b))
        .await
        .unwrap();

    assert_eq!(
        close(&f, &alice, &a).await,
        Err(Error::conflict(codes::HAS_OPEN_BLOCKERS))
    );
    // The blocker itself closes; then a can.
    close(&f, &alice, &b).await.unwrap();
    close(&f, &alice, &a).await.unwrap();
    // Reopening the blocker does not reopen a, and a reopens freely.
    issues::reopen_issue(f.ctx(), &alice, b.clone()).await.unwrap();
    issues::reopen_issue(f.ctx(), &alice, a.clone()).await.unwrap();
    assert_eq!(
        close(&f, &alice, &a).await,
        Err(Error::conflict(codes::HAS_OPEN_BLOCKERS))
    );

    // The setting: off allows it; it needs the settings level.
    let off = UpdateIssueSettings {
        repo: repo.id.into(),
        block_close_with_open_blockers: Some(false),
        time_tracking: None,
        time_trackers: None,
    };
    let bob = user(f.bob, false);
    assert_eq!(
        ok(issues::update_issue_settings(f.ctx(), &bob, off.clone()).await),
        Err(Error::Forbidden)
    );
    let settings = issues::update_issue_settings(f.ctx(), &alice, off).await.unwrap();
    assert!(!settings.block_close_with_open_blockers);
    close(&f, &alice, &a).await.unwrap();
    let read = issues::get_issue_settings(f.ctx(), &bob, repo.id.into())
        .await
        .unwrap();
    assert_eq!(read, settings);
}

#[tokio::test]
async fn dependencies_across_repositories_hide_what_the_viewer_may_not_read() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let public = f.create(f.alice, "pub", Visibility::Public).await;
    let secret = f.create(f.alice, "secret", Visibility::Private).await;
    let a = new_issue(&f, &alice, public.id, "open to all").await;
    let hidden = new_issue(&f, &alice, secret.id, "hidden blocker").await;

    // Bob cannot even name the private issue.
    collaborate(&f, public.id, f.bob, Role::Write).await;
    assert_eq!(
        ok(issues::add_dependency(f.ctx(), &bob, blocked_by(&a, &hidden)).await),
        Err(Error::NotFound)
    );
    issues::add_dependency(f.ctx(), &alice, blocked_by(&a, &hidden))
        .await
        .unwrap();

    // Alice sees it, Bob only counts it; it still blocks closing for him.
    let seen = issues::list_dependencies(f.ctx(), &alice, a.clone())
        .await
        .unwrap();
    assert_eq!((seen.blocked_by.len(), seen.hidden_blocked_by), (1, 0));
    assert_eq!(seen.blocked_by[0].repository, "secret");
    let counted = issues::list_dependencies(f.ctx(), &bob, a.clone()).await.unwrap();
    assert_eq!(
        (
            counted.blocked_by.len(),
            counted.hidden_blocked_by,
            counted.open_blockers
        ),
        (0, 1, 1)
    );
    assert_eq!(
        close(&f, &bob, &a).await,
        Err(Error::conflict(codes::HAS_OPEN_BLOCKERS))
    );

    // Read access to the other issue is not enough to link: both need a writer (Alice owns both).
    collaborate(&f, secret.id, f.bob, Role::Read).await;
    let b = new_issue(&f, &alice, public.id, "b").await;
    assert_eq!(
        ok(issues::add_dependency(f.ctx(), &bob, blocked_by(&b, &hidden)).await),
        Err(Error::Forbidden)
    );
    // Removing the link needs the issue's own repository only.
    issues::remove_dependency(f.ctx(), &bob, blocked_by(&a, &hidden))
        .await
        .unwrap();
    assert_eq!(
        issues::list_dependencies(f.ctx(), &bob, a)
            .await
            .unwrap()
            .hidden_blocked_by,
        0
    );
}

#[tokio::test]
async fn an_issue_has_a_bounded_number_of_dependencies() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let top = new_issue(&f, &alice, repo.id, "top").await;
    for n in 0..issues::MAX_DEPENDENCIES {
        let other = new_issue(&f, &alice, repo.id, &format!("b{n}")).await;
        issues::add_dependency(f.ctx(), &alice, blocked_by(&top, &other))
            .await
            .unwrap();
    }
    let one_more = new_issue(&f, &alice, repo.id, "more").await;
    assert_eq!(
        ok(issues::add_dependency(f.ctx(), &alice, blocked_by(&top, &one_more)).await),
        Err(invalid(&[("other", codes::TOO_MANY_DEPENDENCIES)]))
    );
}

// ---------------------------------------------------------------------------------------------------
// Time tracking (E10.18)

async fn set_time_settings(f: &Fixture, repo: RepoId, tracking: Option<bool>, who: Option<TimeTrackers>) {
    issues::update_issue_settings(
        f.ctx(),
        &user(f.alice, false),
        UpdateIssueSettings {
            repo: repo.into(),
            block_close_with_open_blockers: None,
            time_tracking: tracking,
            time_trackers: who,
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_stopwatch_becomes_an_entry_and_there_is_one_per_user() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let a = new_issue(&f, &alice, repo.id, "a").await;
    let b = new_issue(&f, &alice, repo.id, "b").await;

    assert_eq!(issues::my_stopwatch(f.ctx(), &alice).await.unwrap(), None);
    let started = issues::start_stopwatch(f.ctx(), &alice, a.clone()).await.unwrap();
    assert_eq!((started.number, started.elapsed_seconds), (a.number, 0));
    // The same one again is fine; another issue is refused.
    issues::start_stopwatch(f.ctx(), &alice, a.clone()).await.unwrap();
    assert_eq!(
        ok(issues::start_stopwatch(f.ctx(), &alice, b.clone()).await),
        Err(Error::conflict(codes::STOPWATCH_RUNNING))
    );
    f.t.clock.advance(Duration::from_millis(90_500));
    let running = issues::my_stopwatch(f.ctx(), &alice).await.unwrap().unwrap();
    assert_eq!(running.elapsed_seconds, 90);
    let summary = issues::get_time_summary(f.ctx(), &alice, a.clone())
        .await
        .unwrap();
    assert!(summary.running_since.is_some());

    f.take_events();
    let entry = issues::stop_stopwatch(f.ctx(), &alice, a.clone()).await.unwrap();
    assert_eq!(entry.seconds, 91, "rounded up");
    assert!(matches!(f.take_events()[0].event, Event::IssueTimeLogged(_)));
    assert_eq!(
        ok(issues::stop_stopwatch(f.ctx(), &alice, a.clone()).await),
        Err(Error::conflict(codes::NO_STOPWATCH))
    );
    // Cancel stores nothing; with none running it changes nothing.
    issues::start_stopwatch(f.ctx(), &alice, b.clone()).await.unwrap();
    f.t.clock.advance(Duration::from_secs(10));
    issues::cancel_stopwatch(f.ctx(), &alice, b.clone())
        .await
        .unwrap();
    issues::cancel_stopwatch(f.ctx(), &alice, b.clone())
        .await
        .unwrap();
    assert_eq!(
        issues::get_time_summary(f.ctx(), &alice, b)
            .await
            .unwrap()
            .spent_seconds,
        0
    );
    assert_eq!(issues::my_stopwatch(f.ctx(), &alice).await.unwrap(), None);
    // A stopwatch stopped at once still counts a second.
    issues::start_stopwatch(f.ctx(), &alice, a.clone()).await.unwrap();
    assert_eq!(
        issues::stop_stopwatch(f.ctx(), &alice, a).await.unwrap().seconds,
        1
    );
}

#[tokio::test]
async fn entries_estimates_and_totals_per_issue_and_milestone() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    collaborate(&f, repo.id, f.bob, Role::Write).await;
    let a = new_issue(&f, &alice, repo.id, "a").await;
    let b = new_issue(&f, &alice, repo.id, "b").await;
    let outside = new_issue(&f, &alice, repo.id, "outside").await;
    let ms = issues::create_milestone(
        f.ctx(),
        &alice,
        CreateMilestone {
            repo: repo.id.into(),
            title: "v1".into(),
            description: String::new(),
            due_at: None,
        },
    )
    .await
    .unwrap();
    for issue in [&a, &b] {
        issues::set_issue_milestone(f.ctx(), &alice, issue.clone(), Some(MilestoneRef::Id(ms.id)))
            .await
            .unwrap();
    }

    let mine = issues::add_time(
        f.ctx(),
        &alice,
        AddTime {
            issue: a.clone(),
            seconds: 3_600,
        },
    )
    .await
    .unwrap();
    let theirs = issues::add_time(
        f.ctx(),
        &bob,
        AddTime {
            issue: a.clone(),
            seconds: 600,
        },
    )
    .await
    .unwrap();
    issues::add_time(
        f.ctx(),
        &alice,
        AddTime {
            issue: b.clone(),
            seconds: 60,
        },
    )
    .await
    .unwrap();
    issues::add_time(
        f.ctx(),
        &alice,
        AddTime {
            issue: outside.clone(),
            seconds: 999,
        },
    )
    .await
    .unwrap();
    for bad in [0, -5, issues::MAX_ENTRY_SECONDS + 1] {
        assert_eq!(
            ok(issues::add_time(
                f.ctx(),
                &alice,
                AddTime {
                    issue: a.clone(),
                    seconds: bad
                }
            )
            .await),
            Err(invalid(&[("seconds", codes::OUT_OF_RANGE)]))
        );
    }
    issues::set_estimate(f.ctx(), &alice, a.clone(), 7_200)
        .await
        .unwrap();
    issues::set_estimate(f.ctx(), &alice, b.clone(), 1_800)
        .await
        .unwrap();
    assert_eq!(
        ok(issues::set_estimate(f.ctx(), &alice, a.clone(), issues::MAX_ESTIMATE_SECONDS + 1).await),
        Err(invalid(&[("seconds", codes::OUT_OF_RANGE)]))
    );

    let summary = issues::get_time_summary(f.ctx(), &alice, a.clone())
        .await
        .unwrap();
    assert_eq!(
        (summary.estimate_seconds, summary.spent_seconds, summary.entries),
        (7_200, 4_200, 2)
    );
    assert_eq!(summary.by_user[0].seconds, 3_600);
    assert!(summary.can_track);
    let totals = issues::milestone_time(f.ctx(), &alice, repo.id.into(), MilestoneRef::Id(ms.id))
        .await
        .unwrap();
    assert_eq!(
        (totals.enabled, totals.estimate_seconds, totals.spent_seconds),
        (true, 9_000, 4_260)
    );

    // Entries newest first, paged.
    let first = issues::list_time(f.ctx(), &alice, a.clone(), PageRequest::first().with_limit(1))
        .await
        .unwrap();
    assert_eq!(first.items[0].id, theirs.id);
    let rest = issues::list_time(
        f.ctx(),
        &alice,
        a.clone(),
        PageRequest::after(first.next_cursor.unwrap()),
    )
    .await
    .unwrap();
    assert_eq!(rest.items[0].id, mine.id);

    // Only the author deletes an entry, not even the owner.
    assert_eq!(
        ok(issues::delete_time(f.ctx(), &alice, a.clone(), theirs.id).await),
        Err(Error::Forbidden)
    );
    assert_eq!(
        ok(issues::delete_time(f.ctx(), &alice, a.clone(), TimeEntryId::new(9_999)).await),
        Err(Error::NotFound)
    );
    // An entry of another issue is not found through this one.
    assert_eq!(
        ok(issues::delete_time(f.ctx(), &alice, b.clone(), mine.id).await),
        Err(Error::NotFound)
    );
    issues::delete_time(f.ctx(), &bob, a.clone(), theirs.id)
        .await
        .unwrap();
    assert_eq!(
        issues::get_time_summary(f.ctx(), &alice, a)
            .await
            .unwrap()
            .spent_seconds,
        3_600
    );
}

#[tokio::test]
async fn the_switch_and_the_trackers_setting_decide_who_tracks() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let a = new_issue(&f, &alice, repo.id, "a").await;
    let add = |issue: &IssueRef| AddTime {
        issue: issue.clone(),
        seconds: 60,
    };

    // Defaults: on, writers only: Bob only reads the repository.
    assert_eq!(
        ok(issues::add_time(f.ctx(), &bob, add(&a)).await),
        Err(Error::Forbidden)
    );
    assert!(
        !issues::get_time_summary(f.ctx(), &bob, a.clone())
            .await
            .unwrap()
            .can_track
    );
    set_time_settings(&f, repo.id, None, Some(TimeTrackers::Readers)).await;
    issues::add_time(f.ctx(), &bob, add(&a)).await.unwrap();
    assert!(
        issues::get_time_summary(f.ctx(), &bob, a.clone())
            .await
            .unwrap()
            .can_track
    );
    // Estimates stay with writers.
    assert_eq!(
        ok(issues::set_estimate(f.ctx(), &bob, a.clone(), 60).await),
        Err(Error::Forbidden)
    );
    // Anonymous visitors and tokens that only read do not track.
    assert_eq!(
        ok(issues::add_time(f.ctx(), &Actor::Anonymous, add(&a)).await),
        Err(Error::Unauthenticated)
    );
    let reader = super::repos::token(f.bob, false, "read:issue", None, false);
    assert_eq!(
        ok(issues::add_time(f.ctx(), &reader, add(&a)).await),
        Err(Error::Forbidden)
    );

    // Off: nothing changes, what exists stays readable, and the sums are not offered for milestones.
    set_time_settings(&f, repo.id, Some(false), None).await;
    let off = Error::conflict(codes::TIME_TRACKING_DISABLED);
    assert_eq!(
        ok(issues::add_time(f.ctx(), &alice, add(&a)).await),
        Err(off.clone())
    );
    assert_eq!(
        ok(issues::start_stopwatch(f.ctx(), &alice, a.clone()).await),
        Err(off.clone())
    );
    assert_eq!(
        ok(issues::set_estimate(f.ctx(), &alice, a.clone(), 60).await),
        Err(off)
    );
    let summary = issues::get_time_summary(f.ctx(), &bob, a.clone()).await.unwrap();
    assert_eq!(
        (summary.enabled, summary.can_track, summary.spent_seconds),
        (false, false, 60)
    );
    let entries = issues::list_time(f.ctx(), &bob, a, PageRequest::first())
        .await
        .unwrap();
    assert_eq!(entries.items.len(), 1);
    // The entry's author can still delete it.
    issues::delete_time(f.ctx(), &bob, IssueRef::new(repo.id, 1), entries.items[0].id)
        .await
        .unwrap();
}

#[tokio::test]
async fn time_cannot_be_changed_on_an_archived_repository_and_hidden_issues_stay_hidden() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let carol = make_user(&f, "carol").await;
    let repo = f.create(f.alice, "demo", Visibility::Private).await;
    let a = new_issue(&f, &alice, repo.id, "a").await;
    assert_eq!(
        ok(issues::add_time(
            f.ctx(),
            &user(carol, false),
            AddTime {
                issue: a.clone(),
                seconds: 5
            }
        )
        .await),
        Err(Error::NotFound)
    );
    assert_eq!(
        ok(issues::get_time_summary(f.ctx(), &user(carol, false), a.clone()).await),
        Err(Error::NotFound)
    );
    crate::repos::archive_repository(f.ctx(), &alice, RepoRef::Id(repo.id))
        .await
        .unwrap();
    assert_eq!(
        ok(issues::add_time(
            f.ctx(),
            &alice,
            AddTime {
                issue: a.clone(),
                seconds: 5
            }
        )
        .await),
        Err(Error::conflict(codes::REPOSITORY_ARCHIVED))
    );
    assert!(
        !issues::get_time_summary(f.ctx(), &alice, a)
            .await
            .unwrap()
            .can_track
    );
}

// ---------------------------------------------------------------------------------------------------
// Bulk actions (E10.19)

#[tokio::test]
async fn a_bulk_change_applies_everywhere_it_may_and_reports_the_rest() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let mine = f.create(f.alice, "mine", Visibility::Public).await;
    let shared = f.create(f.alice, "shared", Visibility::Public).await;
    collaborate(&f, shared.id, f.bob, Role::Write).await;
    for repo in [&mine, &shared] {
        issues::create_label(
            f.ctx(),
            &alice,
            CreateLabel {
                repo: repo.id.into(),
                name: "bug".into(),
                color: "#ff0000".into(),
                description: String::new(),
                exclusive: false,
            },
        )
        .await
        .unwrap();
    }
    let a = new_issue(&f, &alice, mine.id, "a").await;
    let b = new_issue(&f, &alice, shared.id, "b").await;
    let c = new_issue(&f, &alice, shared.id, "c").await;
    let change = |issues: Vec<IssueRef>| BulkChange {
        issues,
        add_labels: vec![LabelRef::Name("bug".into())],
        remove_labels: vec![],
        add_assignees: vec![],
        remove_assignees: vec![],
        milestone: None,
        clear_milestone: false,
        add_to_project: None,
        remove_from_project: None,
        state: None,
        state_reason: None,
    };

    // Bob writes `shared` only: the issue in `mine` fails with Forbidden, the others apply.
    f.take_events();
    let ghost = IssueRef::new(shared.id, 99);
    let result = issues::bulk_update_issues(
        f.ctx(),
        &bob,
        change(vec![a.clone(), b.clone(), ghost.clone(), c.clone(), b.clone()]),
    )
    .await
    .unwrap();
    assert_eq!((result.applied(), result.failed()), (2, 2));
    let failures: Vec<_> = result
        .outcomes
        .iter()
        .map(|o| o.failure.as_ref().map(|f| (f.step, f.error.clone())))
        .collect();
    assert_eq!(
        failures,
        [
            Some(("add_labels", Error::Forbidden)),
            None,
            Some(("add_labels", Error::NotFound)),
            None
        ],
        "duplicates are dropped"
    );
    let labels = |issue: &IssueRef| {
        let issue = issue.clone();
        let f = &f;
        let alice = alice.clone();
        async move {
            issues::list_issue_labels(f.ctx(), &alice, issue)
                .await
                .unwrap()
                .len()
        }
    };
    assert_eq!((labels(&a).await, labels(&b).await, labels(&c).await), (0, 1, 1));
    assert_eq!(f.take_events().len(), 2, "one label event per applied issue");

    // Several parts at once: a milestone, an assignee, and closing with a reason. The blocked issue stays
    // open, the other closes; the first parts of the blocked one stay applied.
    let ms = issues::create_milestone(
        f.ctx(),
        &alice,
        CreateMilestone {
            repo: shared.id.into(),
            title: "v1".into(),
            description: String::new(),
            due_at: None,
        },
    )
    .await
    .unwrap();
    issues::add_dependency(f.ctx(), &alice, blocked_by(&b, &c))
        .await
        .unwrap();
    let all = BulkChange {
        issues: vec![b.clone(), c.clone()],
        add_labels: vec![],
        remove_labels: vec![LabelRef::Name("bug".into())],
        add_assignees: vec![crate::users::UserRef::Name("bob".into())],
        remove_assignees: vec![],
        milestone: Some(MilestoneRef::Id(ms.id)),
        clear_milestone: false,
        add_to_project: None,
        remove_from_project: None,
        state: Some(IssueState::Closed),
        state_reason: Some(issues::StateReason::NotPlanned),
    };
    let result = issues::bulk_update_issues(f.ctx(), &alice, all.clone())
        .await
        .unwrap();
    let steps: Vec<_> = result
        .outcomes
        .iter()
        .map(|o| o.failure.as_ref().map(|f| (f.step, f.error.clone())))
        .collect();
    assert_eq!(
        steps,
        [Some(("state", Error::conflict(codes::HAS_OPEN_BLOCKERS))), None]
    );
    assert_eq!(labels(&b).await, 0);
    assert_eq!(
        issues::list_assignees(f.ctx(), &alice, b.clone())
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        issues::get_issue(f.ctx(), &alice, b.clone()).await.unwrap().state,
        IssueState::Open
    );
    assert_eq!(
        issues::get_issue(f.ctx(), &alice, c.clone()).await.unwrap().state,
        IssueState::Closed
    );
    // Repeating is safe and now b closes, as c is no longer open.
    let again = issues::bulk_update_issues(f.ctx(), &alice, all).await.unwrap();
    assert_eq!((again.applied(), again.failed()), (2, 0));
    assert_eq!(
        issues::get_issue(f.ctx(), &alice, b).await.unwrap().state,
        IssueState::Closed
    );
}

#[tokio::test]
async fn a_bulk_change_is_validated_as_a_whole() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let a = new_issue(&f, &alice, repo.id, "a").await;
    let base = BulkChange {
        issues: vec![a.clone()],
        add_labels: vec![],
        remove_labels: vec![],
        add_assignees: vec![],
        remove_assignees: vec![],
        milestone: None,
        clear_milestone: false,
        add_to_project: None,
        remove_from_project: None,
        state: Some(IssueState::Closed),
        state_reason: None,
    };
    let many: Vec<IssueRef> = (1..=i64::try_from(issues::MAX_BULK_ISSUES).unwrap() + 1)
        .map(|n| IssueRef::new(repo.id, n))
        .collect();
    for (input, want) in [
        (
            BulkChange {
                issues: vec![],
                ..base.clone()
            },
            invalid(&[("issues", codes::REQUIRED)]),
        ),
        (
            BulkChange {
                issues: many,
                ..base.clone()
            },
            invalid(&[("issues", codes::TOO_LONG)]),
        ),
        (
            BulkChange {
                state: None,
                ..base.clone()
            },
            invalid(&[("changes", codes::REQUIRED)]),
        ),
        (
            BulkChange {
                state: Some(IssueState::Open),
                state_reason: Some(issues::StateReason::Duplicate),
                ..base.clone()
            },
            invalid(&[("state_reason", codes::INVALID)]),
        ),
    ] {
        assert_eq!(
            ok(issues::bulk_update_issues(f.ctx(), &alice, input).await),
            Err(want)
        );
    }
    // An unknown label fails per issue, not the call.
    let result = issues::bulk_update_issues(
        f.ctx(),
        &alice,
        BulkChange {
            add_labels: vec![LabelRef::Name("nope".into())],
            state: None,
            ..base
        },
    )
    .await
    .unwrap();
    assert_eq!(
        result.outcomes[0].failure.as_ref().map(|f| f.error.clone()),
        Some(invalid(&[("label", codes::UNKNOWN)]))
    );
}
