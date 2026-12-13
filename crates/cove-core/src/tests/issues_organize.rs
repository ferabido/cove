//! Labels, milestones, assignees and mentions of issues (E10.4, E10.5, E10.6): scoped exclusivity and
//! renames, progress and the overdue state, who may do what, timeline entries, events, the mentions of
//! people without access, and the store filters the lists use.

use cove_store::Timestamp;
use cove_store::ids::{IssueId, LabelId};

use super::repos::{Fixture, invalid, token, user};
use super::repos_access::{collaborate, make_user};
use crate::events::Event;
use crate::issues::{
    self, AssigneeChange, CreateComment, CreateIssue, CreateLabel, CreateMilestone, EditComment, IssueRef,
    IssueState, LabelRef, MilestoneRef, StateReason, TimelineEntry, TimelineEvent, UpdateIssue, UpdateLabel,
    UpdateMilestone,
};
use crate::repos::{self, RepoRef, Role, Visibility};
use crate::users::{self, UserRef};
use crate::{Actor, Error, PageRequest, RepoId, codes};

const FAR_FUTURE: Timestamp = Timestamp::from_unix_millis(32_503_680_000_000);
const LONG_AGO: Timestamp = Timestamp::from_unix_millis(1_000);

fn ok<T>(result: Result<T, Error>) -> Result<(), Error> {
    result.map(|_| ())
}

async fn new_issue(f: &Fixture, actor: &Actor, repo: RepoId, title: &str, body: &str) -> IssueRef {
    let issue = issues::create_issue(
        f.ctx(),
        actor,
        CreateIssue {
            repo: repo.into(),
            title: title.to_owned(),
            body: body.to_owned(),
        },
    )
    .await
    .unwrap();
    IssueRef::new(repo, issue.number)
}

fn label(repo: RepoId, name: &str, exclusive: bool) -> CreateLabel {
    CreateLabel {
        repo: repo.into(),
        name: name.to_owned(),
        color: "#AABBCC".to_owned(),
        description: String::new(),
        exclusive,
    }
}

fn milestone(repo: RepoId, title: &str, due_at: Option<Timestamp>) -> CreateMilestone {
    CreateMilestone {
        repo: repo.into(),
        title: title.to_owned(),
        description: String::new(),
        due_at,
    }
}

/// The timeline in a short form.
async fn timeline(f: &Fixture, actor: &Actor, issue: &IssueRef) -> Vec<TimelineEntry> {
    issues::list_timeline(
        f.ctx(),
        actor,
        issue.clone(),
        PageRequest::first().with_limit(100),
    )
    .await
    .unwrap()
    .items
}

fn short(entries: &[TimelineEntry]) -> Vec<String> {
    entries
        .iter()
        .map(|entry| match &entry.event {
            TimelineEvent::Comment { body, .. } => format!("c:{body}"),
            TimelineEvent::LabelAdded { label, .. } => format!("+{label}"),
            TimelineEvent::LabelRemoved { label, .. } => format!("-{label}"),
            TimelineEvent::Milestoned { milestone, .. } => format!("m+{milestone}"),
            TimelineEvent::Demilestoned { milestone, .. } => format!("m-{milestone}"),
            TimelineEvent::Assigned { assignee } => {
                format!("a+{}", assignee.as_ref().map_or("?", |a| a.name.as_str()))
            }
            TimelineEvent::Unassigned { assignee } => {
                format!("a-{}", assignee.as_ref().map_or("?", |a| a.name.as_str()))
            }
            other => format!("{other:?}"),
        })
        .collect()
}

fn names(labels: &[issues::Label]) -> Vec<&str> {
    labels.iter().map(|label| label.name.as_str()).collect()
}

fn kinds(events: &[crate::events::Envelope]) -> Vec<&'static str> {
    events.iter().map(|e| e.event.kind()).collect()
}

// ---------------------------------------------------------------------------------------------------
// Labels (E10.4)

#[tokio::test]
async fn labels_are_managed_per_repository() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let other = f.create(f.alice, "other", Visibility::Public).await;

    let bug = issues::create_label(
        f.ctx(),
        &alice,
        CreateLabel {
            description: "  Broken  ".into(),
            ..label(repo.id, "  Bug  ", false)
        },
    )
    .await
    .unwrap();
    assert_eq!(
        (bug.name.as_str(), bug.color.as_str(), bug.description.as_str()),
        ("Bug", "#aabbcc", "Broken")
    );
    assert_eq!(
        (bug.scope.clone(), bug.exclusive, bug.open_issues),
        (None, false, 0)
    );
    // The short colour form and a missing `#`.
    let short = issues::create_label(
        f.ctx(),
        &alice,
        CreateLabel {
            color: "F0a".into(),
            ..label(repo.id, "short", false)
        },
    )
    .await
    .unwrap();
    assert_eq!(short.color, "#ff00aa");
    // Names are unique per repository without regard to case; another repository has its own.
    assert_eq!(
        ok(issues::create_label(f.ctx(), &alice, label(repo.id, "BUG", false)).await),
        Err(Error::conflict(codes::NAME_TAKEN))
    );
    issues::create_label(f.ctx(), &alice, label(other.id, "bug", false))
        .await
        .unwrap();
    // Validation.
    for (input, want) in [
        (label(repo.id, " ", false), invalid(&[("name", codes::REQUIRED)])),
        (
            label(repo.id, &"x".repeat(51), false),
            invalid(&[("name", codes::TOO_LONG)]),
        ),
        (
            CreateLabel {
                color: "red".into(),
                ..label(repo.id, "c", false)
            },
            invalid(&[("color", codes::INVALID)]),
        ),
        (
            CreateLabel {
                description: "d".repeat(201),
                ..label(repo.id, "d", false)
            },
            invalid(&[("description", codes::TOO_LONG)]),
        ),
        // Exclusive needs a scope.
        (
            label(repo.id, "plain", true),
            invalid(&[("exclusive", codes::INVALID)]),
        ),
        (
            label(repo.id, "trailing/", true),
            invalid(&[("exclusive", codes::INVALID)]),
        ),
    ] {
        assert_eq!(ok(issues::create_label(f.ctx(), &alice, input).await), Err(want));
    }

    // Reading: ordered by name, by id or name (any case).
    let all = issues::list_labels(f.ctx(), &bob, repo.id.into(), PageRequest::first().with_limit(1))
        .await
        .unwrap();
    assert_eq!(names(&all.items), ["Bug"]);
    let next = issues::list_labels(
        f.ctx(),
        &bob,
        repo.id.into(),
        PageRequest::after(all.next_cursor.unwrap()),
    )
    .await
    .unwrap();
    assert_eq!(names(&next.items), ["short"]);
    assert_eq!(next.next_cursor, None);
    assert_eq!(
        issues::get_label(f.ctx(), &bob, repo.id.into(), LabelRef::Name("bUg".into()))
            .await
            .unwrap()
            .id,
        bug.id
    );
    assert_eq!(
        ok(issues::get_label(f.ctx(), &bob, other.id.into(), LabelRef::Id(bug.id)).await),
        Err(Error::NotFound)
    );

    // Deleting removes it; unknown labels are not found.
    issues::delete_label(f.ctx(), &alice, repo.id.into(), short.id.into())
        .await
        .unwrap();
    assert_eq!(
        issues::delete_label(f.ctx(), &alice, repo.id.into(), short.id.into()).await,
        Err(Error::NotFound)
    );
}

#[tokio::test]
async fn only_writers_manage_and_set_labels() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let carol_id = make_user(&f, "carol").await;
    let carol = user(carol_id, false);
    let dave_id = make_user(&f, "dave").await;
    let dave = user(dave_id, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    collaborate(&f, repo.id, carol_id, Role::Write).await;
    collaborate(&f, repo.id, dave_id, Role::Read).await;
    let issue = new_issue(&f, &bob, repo.id, "Bob's", "").await;
    let bug = issues::create_label(f.ctx(), &carol, label(repo.id, "bug", false))
        .await
        .unwrap();

    // Bob opened the issue, Dave reads: neither manages or sets labels (Gitea).
    for who in [&bob, &dave] {
        assert_eq!(
            ok(issues::create_label(f.ctx(), who, label(repo.id, "x", false)).await),
            Err(Error::Forbidden)
        );
        assert_eq!(
            ok(issues::update_label(f.ctx(), who, rename(repo.id, bug.id, "x")).await),
            Err(Error::Forbidden)
        );
        assert_eq!(
            issues::delete_label(f.ctx(), who, repo.id.into(), bug.id.into()).await,
            Err(Error::Forbidden)
        );
        assert_eq!(
            ok(issues::add_issue_label(f.ctx(), who, issue.clone(), bug.id.into()).await),
            Err(Error::Forbidden)
        );
        assert_eq!(
            ok(issues::create_default_labels(f.ctx(), who, repo.id.into()).await),
            Err(Error::Forbidden)
        );
    }
    // Anonymous visitors read and are asked to sign in.
    assert_eq!(
        ok(issues::add_issue_label(f.ctx(), &Actor::Anonymous, issue.clone(), bug.id.into()).await),
        Err(Error::Unauthenticated)
    );
    issues::list_labels(f.ctx(), &Actor::Anonymous, repo.id.into(), PageRequest::first())
        .await
        .unwrap();
    // Writers, the owner and administrators do.
    issues::add_issue_label(f.ctx(), &carol, issue.clone(), bug.id.into())
        .await
        .unwrap();
    issues::remove_issue_label(f.ctx(), &alice, issue.clone(), "bug".into())
        .await
        .unwrap();
    issues::update_label(f.ctx(), &user(f.admin, true), rename(repo.id, bug.id, "defect"))
        .await
        .unwrap();
    // Tokens need `write:issue` (and not read-only) on top of the level.
    let no_scope = token(carol_id, false, "read:issue", None, false);
    let read_only = token(carol_id, false, "write:issue", None, true);
    let scoped = token(carol_id, false, "write:issue", None, false);
    for denied in [&no_scope, &read_only] {
        assert_eq!(
            ok(issues::add_issue_label(f.ctx(), denied, issue.clone(), bug.id.into()).await),
            Err(Error::Forbidden)
        );
    }
    issues::add_issue_label(f.ctx(), &scoped, issue.clone(), bug.id.into())
        .await
        .unwrap();
    // A label of another repository is no label here.
    let elsewhere = f.create(f.alice, "elsewhere", Visibility::Public).await;
    let foreign = issues::create_label(f.ctx(), &alice, label(elsewhere.id, "foreign", false))
        .await
        .unwrap();
    assert_eq!(
        ok(issues::add_issue_label(f.ctx(), &carol, issue.clone(), foreign.id.into()).await),
        Err(invalid(&[("label", codes::UNKNOWN)]))
    );

    // An archived repository refuses the changes after the permission was decided.
    repos::archive_repository(f.ctx(), &alice, repo.id.into())
        .await
        .unwrap();
    let archived = Err(Error::conflict(codes::REPOSITORY_ARCHIVED));
    assert_eq!(
        ok(issues::create_label(f.ctx(), &carol, label(repo.id, "late", false)).await),
        archived
    );
    assert_eq!(
        ok(issues::remove_issue_label(f.ctx(), &carol, issue.clone(), bug.id.into()).await),
        archived
    );
    assert_eq!(
        ok(issues::add_issue_label(f.ctx(), &dave, issue.clone(), bug.id.into()).await),
        Err(Error::Forbidden)
    );
    issues::list_issue_labels(f.ctx(), &dave, issue).await.unwrap();
}

fn rename(repo: RepoId, label: LabelId, name: &str) -> UpdateLabel {
    UpdateLabel {
        repo: repo.into(),
        label: label.into(),
        name: Some(name.to_owned()),
        color: None,
        description: None,
        exclusive: None,
    }
}

#[tokio::test]
async fn exclusive_scopes_keep_one_label_per_scope() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let issue = new_issue(&f, &alice, repo.id, "Scoped", "").await;
    let other = new_issue(&f, &alice, repo.id, "Other", "").await;
    let make = |name: &'static str, exclusive| {
        issues::create_label(f.ctx(), &alice, label(repo.id, name, exclusive))
    };
    let high = make("prio/high", true).await.unwrap();
    let low = make("prio/low", true).await.unwrap();
    let soft = make("prio/soft", false).await.unwrap();
    let area = make("area/ui", true).await.unwrap();
    let plain = make("plain", false).await.unwrap();
    assert_eq!(high.scope.as_deref(), Some("prio"));
    assert_eq!(plain.scope, None);
    f.take_events();

    issues::add_issue_label(f.ctx(), &alice, issue.clone(), high.id.into())
        .await
        .unwrap();
    // A non-exclusive label of the scope, other scopes and unscoped labels coexist.
    for l in [&soft, &area, &plain] {
        issues::add_issue_label(f.ctx(), &alice, issue.clone(), l.id.into())
            .await
            .unwrap();
    }
    // Another exclusive label of the same scope displaces only the exclusive one.
    let now = issues::add_issue_label(f.ctx(), &alice, issue.clone(), low.id.into())
        .await
        .unwrap();
    assert_eq!(names(&now), ["area/ui", "plain", "prio/low", "prio/soft"]);
    assert_eq!(
        short(&timeline(&f, &alice, &issue).await),
        [
            "+prio/high",
            "+prio/soft",
            "+area/ui",
            "+plain",
            "-prio/high",
            "+prio/low"
        ]
    );
    assert_eq!(
        kinds(&f.take_events()),
        [
            "issue.label_added",
            "issue.label_added",
            "issue.label_added",
            "issue.label_added",
            "issue.label_removed",
            "issue.label_added"
        ]
    );
    // The same label again changes nothing: no entry, no event.
    issues::add_issue_label(f.ctx(), &alice, issue.clone(), low.id.into())
        .await
        .unwrap();
    assert_eq!(timeline(&f, &alice, &issue).await.len(), 6);
    assert!(f.take_events().is_empty());
    // Another issue is not affected.
    issues::add_issue_label(f.ctx(), &alice, other.clone(), high.id.into())
        .await
        .unwrap();
    assert_eq!(
        names(&issues::list_issue_labels(f.ctx(), &alice, other).await.unwrap()),
        ["prio/high"]
    );
    // Removing a label that is not on the issue changes nothing.
    issues::remove_issue_label(f.ctx(), &alice, issue.clone(), high.id.into())
        .await
        .unwrap();
    assert_eq!(timeline(&f, &alice, &issue).await.len(), 6);
    // Turning a label exclusive or changing its scope by a rename follows the same rules.
    assert_eq!(
        ok(issues::update_label(f.ctx(), &alice, rename(repo.id, high.id, "highest")).await),
        Err(invalid(&[("exclusive", codes::INVALID)]))
    );
}

#[tokio::test]
async fn renaming_a_label_keeps_it_on_its_issues() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let first = new_issue(&f, &alice, repo.id, "One", "").await;
    let second = new_issue(&f, &alice, repo.id, "Two", "").await;
    let bug = issues::create_label(f.ctx(), &alice, label(repo.id, "bug", false))
        .await
        .unwrap();
    let take = issues::create_label(f.ctx(), &alice, label(repo.id, "taken", false))
        .await
        .unwrap();
    for issue in [&first, &second] {
        issues::add_issue_label(f.ctx(), &alice, issue.clone(), bug.id.into())
            .await
            .unwrap();
    }
    issues::close_issue(f.ctx(), &alice, second.clone(), StateReason::Completed)
        .await
        .unwrap();
    let counted = issues::get_label(f.ctx(), &alice, repo.id.into(), bug.id.into())
        .await
        .unwrap();
    assert_eq!((counted.open_issues, counted.closed_issues), (1, 1));

    // Rename (also in another case), new colour and description.
    let renamed = issues::update_label(
        f.ctx(),
        &alice,
        UpdateLabel {
            color: Some("000".into()),
            description: Some("Not working".into()),
            ..rename(repo.id, bug.id, "Defect")
        },
    )
    .await
    .unwrap();
    assert_eq!(
        (
            renamed.id,
            renamed.name.as_str(),
            renamed.color.as_str(),
            renamed.description.as_str()
        ),
        (bug.id, "Defect", "#000000", "Not working")
    );
    assert!(renamed.updated_at >= bug.updated_at);
    for issue in [&first, &second] {
        let on = issues::list_issue_labels(f.ctx(), &alice, issue.clone())
            .await
            .unwrap();
        assert_eq!((names(&on), on[0].id), (vec!["Defect"], bug.id));
    }
    // Old name is gone, the new one resolves; the timeline keeps the name as it was.
    assert_eq!(
        ok(issues::get_label(f.ctx(), &alice, repo.id.into(), "bug".into()).await),
        Err(Error::NotFound)
    );
    issues::get_label(f.ctx(), &alice, repo.id.into(), "defect".into())
        .await
        .unwrap();
    let entries = timeline(&f, &alice, &first).await;
    assert_eq!(short(&entries), ["+bug"]);
    assert!(matches!(entries[0].event, TimelineEvent::LabelAdded { label_id: Some(id), .. } if id == bug.id));
    // A name taken by another label (in any case) is refused; the same values change nothing.
    assert_eq!(
        ok(issues::update_label(f.ctx(), &alice, rename(repo.id, bug.id, "TAKEN")).await),
        Err(Error::conflict(codes::NAME_TAKEN))
    );
    let same = issues::update_label(f.ctx(), &alice, rename(repo.id, bug.id, "Defect"))
        .await
        .unwrap();
    assert_eq!(same.updated_at, renamed.updated_at);
    // Renaming into or out of a scope.
    let scoped = issues::update_label(f.ctx(), &alice, rename(repo.id, take.id, "kind/taken"))
        .await
        .unwrap();
    assert_eq!(scoped.scope.as_deref(), Some("kind"));
    issues::update_label(
        f.ctx(),
        &alice,
        UpdateLabel {
            exclusive: Some(true),
            ..rename(repo.id, take.id, "kind/taken")
        },
    )
    .await
    .unwrap();
    assert_eq!(
        ok(issues::update_label(f.ctx(), &alice, rename(repo.id, take.id, "unscoped")).await),
        Err(invalid(&[("exclusive", codes::INVALID)]))
    );

    // Deleting takes the label off the issues; the entries keep the name and lose the link.
    issues::delete_label(f.ctx(), &alice, repo.id.into(), bug.id.into())
        .await
        .unwrap();
    assert!(
        issues::list_issue_labels(f.ctx(), &alice, first.clone())
            .await
            .unwrap()
            .is_empty()
    );
    let entries = timeline(&f, &alice, &first).await;
    assert_eq!(short(&entries), ["+bug"]);
    assert!(matches!(
        entries[0].event,
        TimelineEvent::LabelAdded { label_id: None, .. }
    ));
}

#[tokio::test]
async fn the_default_labels_are_created_once() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    issues::create_label(f.ctx(), &alice, label(repo.id, "Bug", false))
        .await
        .unwrap();
    let created = issues::create_default_labels(f.ctx(), &alice, repo.id.into())
        .await
        .unwrap();
    assert_eq!(created.len(), issues::default_labels().len() - 1);
    assert!(created.iter().all(|label| label.name != "bug"));
    assert!(
        issues::create_default_labels(f.ctx(), &alice, repo.id.into())
            .await
            .unwrap()
            .is_empty()
    );
    let all = issues::list_labels(
        f.ctx(),
        &alice,
        repo.id.into(),
        PageRequest::first().with_limit(100),
    )
    .await
    .unwrap();
    assert_eq!(all.items.len(), issues::default_labels().len());
    for default in issues::default_labels() {
        assert!(
            default.color.starts_with('#') && default.color.len() == 7,
            "{}",
            default.name
        );
    }
}

// ---------------------------------------------------------------------------------------------------
// Milestones (E10.5)

#[tokio::test]
async fn milestones_show_progress_and_the_overdue_state() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let late = issues::create_milestone(f.ctx(), &alice, milestone(repo.id, "  v1  ", Some(LONG_AGO)))
        .await
        .unwrap();
    let later = issues::create_milestone(f.ctx(), &alice, milestone(repo.id, "v2", Some(FAR_FUTURE)))
        .await
        .unwrap();
    let undated = issues::create_milestone(f.ctx(), &alice, milestone(repo.id, "v3", None))
        .await
        .unwrap();
    assert_eq!(late.title, "v1");
    assert_eq!(
        (late.state, late.progress_percent, late.overdue),
        (IssueState::Open, 0, true)
    );
    assert_eq!((later.overdue, undated.overdue), (false, false));
    assert_eq!(
        ok(issues::create_milestone(f.ctx(), &alice, milestone(repo.id, "V1", None)).await),
        Err(Error::conflict(codes::NAME_TAKEN))
    );

    // Progress: closed over all, rounded down; pull requests count the same (they share the table).
    let mut refs = Vec::new();
    for i in 0..3 {
        let issue = new_issue(&f, &bob, repo.id, &format!("i{i}"), "").await;
        issues::set_issue_milestone(f.ctx(), &alice, issue.clone(), Some(late.id.into()))
            .await
            .unwrap();
        refs.push(issue);
    }
    let get = |m: MilestoneRef| issues::get_milestone(f.ctx(), &bob, repo.id.into(), m);
    let m = get(late.id.into()).await.unwrap();
    assert_eq!((m.open_issues, m.closed_issues, m.progress_percent), (3, 0, 0));
    issues::close_issue(f.ctx(), &alice, refs[0].clone(), StateReason::Completed)
        .await
        .unwrap();
    let m = get("V1".into()).await.unwrap();
    assert_eq!((m.open_issues, m.closed_issues, m.progress_percent), (2, 1, 33));
    issues::close_issue(f.ctx(), &alice, refs[1].clone(), StateReason::NotPlanned)
        .await
        .unwrap();
    assert_eq!(get(late.id.into()).await.unwrap().progress_percent, 66);
    issues::close_issue(f.ctx(), &alice, refs[2].clone(), StateReason::Completed)
        .await
        .unwrap();
    let done = get(late.id.into()).await.unwrap();
    assert_eq!((done.progress_percent, done.overdue), (100, true));

    // Closing stops the overdue state; reopening brings it back; the issues stay in it.
    let closed = issues::close_milestone(f.ctx(), &alice, repo.id.into(), late.id.into())
        .await
        .unwrap();
    assert_eq!(
        (closed.state, closed.overdue, closed.closed_issues),
        (IssueState::Closed, false, 3)
    );
    assert!(closed.closed_at.is_some());
    let again = issues::close_milestone(f.ctx(), &alice, repo.id.into(), late.id.into())
        .await
        .unwrap();
    assert_eq!(again.closed_at, closed.closed_at);
    let reopened = issues::reopen_milestone(f.ctx(), &alice, repo.id.into(), late.id.into())
        .await
        .unwrap();
    assert_eq!(
        (reopened.state, reopened.overdue, reopened.closed_at),
        (IssueState::Open, true, None)
    );

    // Due dates move and go; an open milestone with a future date is not overdue.
    let edited = issues::update_milestone(
        f.ctx(),
        &alice,
        UpdateMilestone {
            repo: repo.id.into(),
            milestone: late.id.into(),
            title: Some("v1.0".into()),
            description: Some("First".into()),
            due_at: Some(FAR_FUTURE),
            clear_due_at: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        (edited.title.as_str(), edited.description.as_str(), edited.overdue),
        ("v1.0", "First", false)
    );
    let cleared = issues::update_milestone(
        f.ctx(),
        &alice,
        UpdateMilestone {
            repo: repo.id.into(),
            milestone: "v1.0".into(),
            title: None,
            description: None,
            due_at: None,
            clear_due_at: true,
        },
    )
    .await
    .unwrap();
    assert_eq!((cleared.due_at, cleared.overdue), (None, false));
    assert_eq!(
        ok(issues::update_milestone(
            f.ctx(),
            &alice,
            UpdateMilestone {
                repo: repo.id.into(),
                milestone: late.id.into(),
                title: Some("v2".into()),
                description: None,
                due_at: None,
                clear_due_at: false,
            }
        )
        .await),
        Err(Error::conflict(codes::NAME_TAKEN))
    );
    assert_eq!(
        ok(issues::create_milestone(f.ctx(), &alice, milestone(repo.id, " ", None)).await),
        Err(invalid(&[("title", codes::REQUIRED)]))
    );

    // Lists: by state, in pages.
    issues::close_milestone(f.ctx(), &alice, repo.id.into(), undated.id.into())
        .await
        .unwrap();
    let open = issues::list_milestones(
        f.ctx(),
        &bob,
        repo.id.into(),
        Some(IssueState::Open),
        PageRequest::first(),
    )
    .await
    .unwrap();
    assert_eq!(
        open.items.iter().map(|m| m.title.as_str()).collect::<Vec<_>>(),
        ["v1.0", "v2"]
    );
    let closed_only = issues::list_milestones(
        f.ctx(),
        &bob,
        repo.id.into(),
        Some(IssueState::Closed),
        PageRequest::first(),
    )
    .await
    .unwrap();
    assert_eq!(closed_only.items.len(), 1);
    let first = issues::list_milestones(
        f.ctx(),
        &bob,
        repo.id.into(),
        None,
        PageRequest::first().with_limit(2),
    )
    .await
    .unwrap();
    assert_eq!(first.items.len(), 2);
    let rest = issues::list_milestones(
        f.ctx(),
        &bob,
        repo.id.into(),
        None,
        PageRequest::after(first.next_cursor.unwrap()),
    )
    .await
    .unwrap();
    assert_eq!(
        rest.items.iter().map(|m| m.title.as_str()).collect::<Vec<_>>(),
        ["v3"]
    );
}

#[tokio::test]
async fn setting_a_milestone_is_recorded_and_deleting_it_clears_it() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let dave_id = make_user(&f, "dave").await;
    let dave = user(dave_id, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    collaborate(&f, repo.id, dave_id, Role::Read).await;
    let issue = new_issue(&f, &bob, repo.id, "Mine", "").await;
    let one = issues::create_milestone(f.ctx(), &alice, milestone(repo.id, "one", None))
        .await
        .unwrap();
    let two = issues::create_milestone(f.ctx(), &alice, milestone(repo.id, "two", None))
        .await
        .unwrap();
    f.take_events();

    // The author and readers may not; writers may.
    for who in [&bob, &dave] {
        assert_eq!(
            ok(issues::set_issue_milestone(f.ctx(), who, issue.clone(), Some(one.id.into())).await),
            Err(Error::Forbidden)
        );
        assert_eq!(
            ok(issues::create_milestone(f.ctx(), who, milestone(repo.id, "x", None)).await),
            Err(Error::Forbidden)
        );
        assert_eq!(
            issues::delete_milestone(f.ctx(), who, repo.id.into(), one.id.into()).await,
            Err(Error::Forbidden)
        );
        assert_eq!(
            ok(issues::close_milestone(f.ctx(), who, repo.id.into(), one.id.into()).await),
            Err(Error::Forbidden)
        );
    }
    assert_eq!(
        ok(issues::set_issue_milestone(f.ctx(), &Actor::Anonymous, issue.clone(), None).await),
        Err(Error::Unauthenticated)
    );
    let set = issues::set_issue_milestone(f.ctx(), &alice, issue.clone(), Some("ONE".into()))
        .await
        .unwrap();
    assert_eq!(set.map(|m| (m.id, m.open_issues)), Some((one.id, 1)));
    // The same again changes nothing; moving records both sides.
    issues::set_issue_milestone(f.ctx(), &alice, issue.clone(), Some(one.id.into()))
        .await
        .unwrap();
    issues::set_issue_milestone(f.ctx(), &alice, issue.clone(), Some(two.id.into()))
        .await
        .unwrap();
    assert_eq!(
        issues::issue_milestone(f.ctx(), &dave, issue.clone())
            .await
            .unwrap()
            .map(|m| m.id),
        Some(two.id)
    );
    // A closed milestone may be set; an unknown one is invalid; none takes it out.
    issues::close_milestone(f.ctx(), &alice, repo.id.into(), two.id.into())
        .await
        .unwrap();
    assert_eq!(
        ok(issues::set_issue_milestone(
            f.ctx(),
            &alice,
            issue.clone(),
            Some(MilestoneRef::Title("nope".into()))
        )
        .await),
        Err(invalid(&[("milestone", codes::UNKNOWN)]))
    );
    assert_eq!(
        kinds(&f.take_events()),
        [
            "issue.milestone_changed",
            "issue.milestone_changed",
            "repository.updated"
        ]
        .iter()
        .copied()
        .filter(|k| *k != "repository.updated")
        .collect::<Vec<_>>()
    );
    assert_eq!(
        short(&timeline(&f, &bob, &issue).await),
        ["m+one", "m-one", "m+two"]
    );
    // Deleting the milestone takes the issue out without a new entry; the entries keep the title.
    issues::delete_milestone(f.ctx(), &alice, repo.id.into(), two.id.into())
        .await
        .unwrap();
    assert_eq!(
        issues::issue_milestone(f.ctx(), &bob, issue.clone())
            .await
            .unwrap(),
        None
    );
    let entries = timeline(&f, &bob, &issue).await;
    assert_eq!(short(&entries), ["m+one", "m-one", "m+two"]);
    assert!(matches!(
        entries[2].event,
        TimelineEvent::Milestoned {
            milestone_id: None,
            ..
        }
    ));
    assert_eq!(
        ok(issues::get_milestone(f.ctx(), &bob, repo.id.into(), two.id.into()).await),
        Err(Error::NotFound)
    );
    // Archived: refused after the permission.
    repos::archive_repository(f.ctx(), &alice, repo.id.into())
        .await
        .unwrap();
    assert_eq!(
        ok(issues::set_issue_milestone(f.ctx(), &alice, issue.clone(), Some(one.id.into())).await),
        Err(Error::conflict(codes::REPOSITORY_ARCHIVED))
    );
    assert_eq!(
        ok(issues::set_issue_milestone(f.ctx(), &bob, issue, Some(one.id.into())).await),
        Err(Error::Forbidden)
    );
}

// ---------------------------------------------------------------------------------------------------
// Assignees and mentions (E10.6)

#[tokio::test]
async fn assignees_are_writers_and_are_recorded() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let carol_id = make_user(&f, "carol").await;
    let carol = user(carol_id, false);
    let dave_id = make_user(&f, "dave").await;
    let erin_id = make_user(&f, "erin").await;
    let frank_id = make_user(&f, "frank").await;
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    collaborate(&f, repo.id, carol_id, Role::Write).await;
    collaborate(&f, repo.id, dave_id, Role::Read).await;
    collaborate(&f, repo.id, erin_id, Role::Admin).await;
    let issue = new_issue(&f, &bob, repo.id, "Mine", "").await;
    comment_as(&f, &carol, &issue, "looking").await;
    f.take_events();
    let assign = |who: UserRef| AssigneeChange {
        issue: issue.clone(),
        user: who,
    };

    // The owner, a write and an admin collaborator, and an administrator of the instance can be assigned;
    // a reader, a stranger on a public repository and an unknown name cannot.
    for who in [
        UserRef::from("carol"),
        UserRef::from("alice"),
        UserRef::from("erin"),
        UserRef::from("root"),
    ] {
        issues::add_assignee(f.ctx(), &alice, assign(who)).await.unwrap();
    }
    for (who, why) in [
        ("dave", codes::NOT_ASSIGNABLE),
        ("bob", codes::NOT_ASSIGNABLE),
        ("frank", codes::NOT_ASSIGNABLE),
        ("nobody", codes::UNKNOWN),
    ] {
        assert_eq!(
            ok(issues::add_assignee(f.ctx(), &alice, assign(who.into())).await),
            Err(invalid(&[("user", why)])),
            "{who}"
        );
    }
    users::disable_user(f.ctx(), &Actor::System, UserRef::Id(frank_id))
        .await
        .unwrap();
    collaborate(&f, repo.id, frank_id, Role::Write).await;
    assert_eq!(
        ok(issues::add_assignee(f.ctx(), &alice, assign("frank".into())).await),
        Err(invalid(&[("user", codes::DISABLED)]))
    );
    // Again changes nothing.
    let now = issues::add_assignee(f.ctx(), &alice, assign(UserRef::Id(carol_id)))
        .await
        .unwrap();
    assert_eq!(
        now.iter().map(|u| u.name.as_str()).collect::<Vec<_>>(),
        ["alice", "carol", "erin", "root"]
    );
    assert_eq!(
        kinds(&f.take_events()),
        [
            "issue.assigned",
            "issue.assigned",
            "issue.assigned",
            "issue.assigned"
        ]
    );
    // Who may assign: writers; not the author, not readers, not anonymous visitors.
    for (who, want) in [
        (&bob, Error::Forbidden),
        (&Actor::Anonymous, Error::Unauthenticated),
    ] {
        assert_eq!(
            ok(issues::add_assignee(f.ctx(), who, assign("carol".into())).await),
            Err(want.clone())
        );
        assert_eq!(
            ok(issues::remove_assignee(f.ctx(), who, assign("carol".into())).await),
            Err(want)
        );
    }
    issues::add_assignee(f.ctx(), &carol, assign("root".into()))
        .await
        .unwrap();
    let scoped = token(carol_id, false, "read:issue", None, false);
    assert_eq!(
        ok(issues::add_assignee(f.ctx(), &scoped, assign("carol".into())).await),
        Err(Error::Forbidden)
    );

    // Unassigning; someone who lost their access can still be taken off.
    issues::remove_assignee(f.ctx(), &alice, assign("root".into()))
        .await
        .unwrap();
    let left = issues::remove_assignee(f.ctx(), &alice, assign("root".into()))
        .await
        .unwrap();
    assert_eq!(left.len(), 3);
    assert_eq!(kinds(&f.take_events()), ["issue.unassigned"]);
    let carols = issues::list_assignees(f.ctx(), &Actor::Anonymous, issue.clone())
        .await
        .unwrap();
    assert_eq!(carols.len(), 3);
    assert_eq!(
        short(&timeline(&f, &bob, &issue).await),
        ["c:looking", "a+carol", "a+alice", "a+erin", "a+root", "a-root"]
    );
    // Participants (E10.2): the author and who commented.
    let who: Vec<String> = issues::list_participants(f.ctx(), &bob, issue.clone())
        .await
        .unwrap()
        .into_iter()
        .map(|u| u.name)
        .collect();
    assert_eq!(who, ["bob", "carol"]);
    // The filters the lists use.
    let reader = f.ctx().store().reader();
    let other = new_issue(&f, &bob, repo.id, "Unassigned", "").await;
    let ids = |issue: &IssueRef| issue.number;
    assert_eq!(
        cove_store::issue_links::issue_ids_assigned_to(reader, repo.id, Some(carol_id))
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        cove_store::issue_links::issue_ids_assigned_to(reader, repo.id, None)
            .await
            .unwrap()
            .len(),
        1
    );
    let _ = ids(&other);
    // A deleted role: an assignee without access any more stays listed and can be removed.
    let mut tx = f.t.store.write().await.unwrap();
    cove_store::collaborators::delete(&mut tx, repo.id, carol_id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    issues::remove_assignee(f.ctx(), &alice, assign("carol".into()))
        .await
        .unwrap();
}

async fn comment_as(f: &Fixture, actor: &Actor, issue: &IssueRef, body: &str) -> crate::CommentId {
    issues::create_comment(
        f.ctx(),
        actor,
        CreateComment {
            issue: issue.clone(),
            body: body.to_owned(),
        },
    )
    .await
    .unwrap()
    .id
}

#[test]
fn mentions_are_found_outside_code() {
    use issues::extract_mentions as m;
    assert_eq!(
        m("hi @alice and @Bob, see (@carol) [@dave]!"),
        ["alice", "Bob", "carol", "dave"]
    );
    assert_eq!(m("@alice @ALICE @alice."), ["alice"]);
    assert_eq!(m("end of sentence @eve. next @frank-"), ["eve", "frank"]);
    assert_eq!(m("@a.b-c_d ok"), ["a.b-c_d"]);
    // Not mentions: addresses, paths, escapes, a lone `@`, other characters after the name.
    assert!(m("mail a@example.com, path x/@y, \\@z, @ nobody, @#tag, @-x, @name/path").is_empty());
    // Code spans and blocks.
    assert_eq!(m("`@no` @yes ``a ` @no`` @yes2"), ["yes", "yes2"]);
    assert_eq!(m("an `unclosed @maybe"), ["maybe"]);
    assert!(m("```\n@no\n```").is_empty());
    assert_eq!(m("```rust\n@no\n```\n@yes"), ["yes"]);
    assert!(m("~~~\n@no\n~~~").is_empty());
    assert!(m("````\n```\n@no\n```\n````").is_empty());
    assert!(m("```\n@never closed").is_empty());
    assert!(m("    @indented\n\n\n    @still").is_empty());
    assert!(m("\t@tabbed").is_empty());
    assert_eq!(m("text\n    @continuation"), ["continuation"]);
    assert_eq!(m("    @code\nplain @after"), ["after"]);
    // Many names are cut off.
    let many: String = (0..100).map(|i| format!("@u{i} ")).collect();
    assert_eq!(m(&many).len(), issues::MENTIONS_MAX);
    assert_eq!(m(&format!("@{}", "x".repeat(41))), Vec::<String>::new());
}

#[tokio::test]
async fn a_mention_of_someone_without_access_neither_links_nor_notifies() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let carol_id = make_user(&f, "carol").await;
    let dave_id = make_user(&f, "dave").await;
    let erin_id = make_user(&f, "erin").await;
    let secret = f.create(f.alice, "secret", Visibility::Private).await;
    collaborate(&f, secret.id, f.bob, Role::Read).await;
    collaborate(&f, secret.id, carol_id, Role::Read).await;
    users::disable_user(f.ctx(), &Actor::System, UserRef::Id(erin_id))
        .await
        .unwrap();
    f.take_events();

    // Bob (may read), carol (may read) and root (administrator) are mentioned; dave (a stranger to a
    // private repository), a disabled user, a nobody and the author themself are not.
    let issue = new_issue(
        &f,
        &bob,
        secret.id,
        "Needs eyes",
        "@carol @dave @erin @ghost @bob and @root, `@alice`",
    )
    .await;
    let mentioned: Vec<(String, Option<crate::CommentId>)> = f
        .take_events()
        .iter()
        .filter_map(|e| match &e.event {
            Event::UserMentioned(m) => Some((m.user.get().to_string(), m.comment)),
            _ => None,
        })
        .collect();
    let id_of = |name: &str| match name {
        "carol" => carol_id.get().to_string(),
        "root" => f.admin.get().to_string(),
        _ => unreachable!(),
    };
    assert_eq!(mentioned, [(id_of("carol"), None), (id_of("root"), None)]);
    let store = f.ctx().store().reader();
    let found = |user| cove_store::issue_links::issue_ids_mentioning(store, secret.id, user);
    assert_eq!(found(carol_id).await.unwrap().len(), 1);
    assert_eq!(found(f.admin).await.unwrap().len(), 1);
    for nobody in [dave_id, erin_id, f.bob, f.alice] {
        assert!(found(nobody).await.unwrap().is_empty(), "{nobody:?}");
    }
    // What interfaces link: the same rule, by the text.
    let linked = issues::resolve_mentions(f.ctx(), &alice, issue.clone(), "@carol @dave @erin @ghost @root")
        .await
        .unwrap();
    assert_eq!(
        linked.iter().map(|u| u.name.as_str()).collect::<Vec<_>>(),
        ["carol", "root"]
    );
    // Who may not read the issue may not ask.
    assert_eq!(
        ok(issues::resolve_mentions(f.ctx(), &user(dave_id, false), issue.clone(), "@carol").await),
        Err(Error::NotFound)
    );

    // Comments: mentions are per text; an edit rewrites them and only new people are notified.
    let first = comment_as(&f, &alice, &issue, "@carol again, @bob").await;
    let events = f.take_events();
    let users_of = |events: &[crate::events::Envelope]| -> Vec<(i64, Option<i64>)> {
        events
            .iter()
            .filter_map(|e| match &e.event {
                Event::UserMentioned(m) => Some((m.user.get(), m.comment.map(|c| c.get()))),
                _ => None,
            })
            .collect()
    };
    assert_eq!(
        users_of(&events),
        [
            (carol_id.get(), Some(first.get())),
            (f.bob.get(), Some(first.get()))
        ]
    );
    issues::edit_comment(
        f.ctx(),
        &alice,
        EditComment {
            issue: issue.clone(),
            comment: first,
            body: "@carol only, and @root".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(users_of(&f.take_events()), [(f.admin.get(), Some(first.get()))]);
    // Bob's mention in the comment is gone; his one in no body never existed (he wrote it).
    assert!(found(f.bob).await.unwrap().is_empty());
    // Editing the body rewrites its mentions the same way.
    issues::update_issue(
        f.ctx(),
        &bob,
        UpdateIssue {
            issue: issue.clone(),
            title: None,
            body: Some("@carol and @dave now".into()),
        },
    )
    .await
    .unwrap();
    assert!(users_of(&f.take_events()).is_empty());
    assert_eq!(found(carol_id).await.unwrap().len(), 1);
    // Deleting the comment drops its mentions.
    issues::delete_comment(f.ctx(), &alice, issue.clone(), first)
        .await
        .unwrap();
    assert!(found(f.admin).await.unwrap().is_empty());
    // Once dave may read, a new mention counts.
    collaborate(&f, secret.id, dave_id, Role::Read).await;
    comment_as(&f, &alice, &issue, "@dave welcome").await;
    assert_eq!(found(dave_id).await.unwrap().len(), 1);
    // Mentioning oneself notifies nobody.
    comment_as(&f, &alice, &issue, "note to @alice").await;
    assert!(found(f.alice).await.unwrap().is_empty());
}

#[tokio::test]
async fn labels_milestones_and_assignees_filter_issues() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let other = f.create(f.alice, "other", Visibility::Public).await;
    let mut ids: Vec<IssueId> = Vec::new();
    let mut refs = Vec::new();
    for i in 0..3 {
        let issue = new_issue(&f, &alice, repo.id, &format!("i{i}"), "").await;
        let got = issues::get_issue(f.ctx(), &alice, issue.clone()).await.unwrap();
        ids.push(got.id);
        refs.push(issue);
    }
    let elsewhere = new_issue(&f, &alice, other.id, "x", "").await;
    let bug = issues::create_label(f.ctx(), &alice, label(repo.id, "bug", false))
        .await
        .unwrap();
    let ms = issues::create_milestone(f.ctx(), &alice, milestone(repo.id, "v1", None))
        .await
        .unwrap();
    issues::add_issue_label(f.ctx(), &alice, refs[0].clone(), bug.id.into())
        .await
        .unwrap();
    issues::add_issue_label(f.ctx(), &alice, refs[2].clone(), bug.id.into())
        .await
        .unwrap();
    issues::set_issue_milestone(f.ctx(), &alice, refs[1].clone(), Some(ms.id.into()))
        .await
        .unwrap();
    issues::add_assignee(
        f.ctx(),
        &alice,
        AssigneeChange {
            issue: refs[1].clone(),
            user: "alice".into(),
        },
    )
    .await
    .unwrap();
    let _ = elsewhere;
    let r = f.ctx().store().reader();
    assert_eq!(
        cove_store::labels::issue_ids_with_label(r, repo.id, bug.id)
            .await
            .unwrap(),
        [ids[0], ids[2]]
    );
    assert_eq!(
        cove_store::milestones::issue_ids_in_milestone(r, repo.id, Some(ms.id))
            .await
            .unwrap(),
        [ids[1]]
    );
    assert_eq!(
        cove_store::milestones::issue_ids_in_milestone(r, repo.id, None)
            .await
            .unwrap(),
        [ids[0], ids[2]]
    );
    assert_eq!(
        cove_store::issue_links::issue_ids_assigned_to(r, repo.id, Some(f.alice))
            .await
            .unwrap(),
        [ids[1]]
    );
    assert_eq!(
        cove_store::issue_links::issue_ids_assigned_to(r, repo.id, None)
            .await
            .unwrap(),
        [ids[0], ids[2]]
    );
}

// ---------------------------------------------------------------------------------------------------
// The scan: every public function decides through the access check and the policy

#[test]
fn every_organizing_service_calls_the_access_check_and_the_policy() {
    let files = [
        ("labels", include_str!("../issues/labels.rs")),
        ("milestones", include_str!("../issues/milestones.rs")),
        ("assignees", include_str!("../issues/assignees.rs")),
        ("mentions", include_str!("../issues/mentions.rs")),
    ];
    let mut all = Vec::new();
    for (file, source) in files {
        for (name, body) in super::repos_access::top_level_functions(source) {
            if matches!(name.as_str(), "default_labels" | "extract_mentions") {
                all.push(name);
                continue;
            }
            let access = [
                "authorize_organize(",
                "authorize_read(",
                "load_issue(",
                "read_issue(",
                "set_closed(",
                "access::",
            ]
            .iter()
            .any(|call| body.contains(call));
            assert!(access, "{file}::{name} does not ask the access check");
            let reads = body.contains("authorize_read(")
                || body.contains("read_issue(")
                || name.starts_with("get_")
                || name.starts_with("list_");
            let changes = body.contains("set_closed(")
                || body.contains("authorize_organize(")
                || body.contains("policy::organize");
            assert!(
                reads || changes,
                "{file}::{name} neither reads nor goes through the policy"
            );
            all.push(name);
        }
    }
    // `default_labels` and `extract_mentions` decide nothing: they are pure.
    let pure = ["default_labels", "extract_mentions"];
    for name in &pure {
        assert!(all.contains(&(*name).to_owned()));
    }
}

#[test]
fn the_scan_has_teeth() {
    let planted = "pub async fn sneaky(ctx: &Ctx) -> Result<(), Error> {\n    store::delete(1).await\n}\n";
    let functions = super::repos_access::top_level_functions(planted);
    assert!(!functions[0].1.contains("authorize_organize("));
}

#[allow(dead_code)]
fn unused(_: RepoRef, _: LabelRef) {}

#[tokio::test]
async fn list_issues_filters_by_label_milestone_assignee_and_mention() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let other = f.create(f.alice, "other", Visibility::Public).await;
    let one = new_issue(&f, &alice, repo.id, "one", "ping @root").await;
    let two = new_issue(&f, &alice, repo.id, "two", "").await;
    let three = new_issue(&f, &alice, repo.id, "three", "").await;
    let foreign = new_issue(&f, &alice, other.id, "foreign", "").await;
    for (repo, name) in [(repo.id, "bug"), (repo.id, "ui"), (other.id, "bug")] {
        issues::create_label(f.ctx(), &alice, label(repo, name, false))
            .await
            .unwrap();
    }
    for (issue, name) in [(&one, "bug"), (&one, "ui"), (&two, "bug"), (&foreign, "bug")] {
        issues::add_issue_label(f.ctx(), &alice, issue.clone(), name.into())
            .await
            .unwrap();
    }
    issues::create_milestone(f.ctx(), &alice, milestone(repo.id, "v1", None))
        .await
        .unwrap();
    issues::set_issue_milestone(f.ctx(), &alice, two.clone(), Some("v1".into()))
        .await
        .unwrap();
    issues::add_assignee(
        f.ctx(),
        &alice,
        AssigneeChange {
            issue: three.clone(),
            user: "alice".into(),
        },
    )
    .await
    .unwrap();
    comment_as(&f, &alice, &two, "cc @root").await;

    let run = |query: issues::IssueQuery| {
        let (f, alice) = (&f, &alice);
        async move {
            let mut n: Vec<(String, i64)> = issues::list_issues(
                f.ctx(),
                alice,
                issues::IssueQuery {
                    state: issues::StateFilter::All,
                    ..query
                },
                PageRequest::first().with_limit(50),
            )
            .await
            .unwrap()
            .items
            .iter()
            .map(|i| (i.repository.name.clone(), i.issue.number))
            .collect();
            n.sort();
            n
        }
    };
    let here = || issues::IssueQuery {
        repo: Some(repo.id.into()),
        ..Default::default()
    };
    let at = |names: &[(&str, i64)]| -> Vec<(String, i64)> {
        names.iter().map(|(r, n)| ((*r).to_owned(), *n)).collect()
    };
    let labels = |l: &[&str]| issues::IssueQuery {
        labels: l.iter().map(|s| (*s).to_owned()).collect(),
        ..here()
    };
    assert_eq!(run(labels(&["BUG"])).await, at(&[("demo", 1), ("demo", 2)]));
    assert_eq!(run(labels(&["bug", "ui"])).await, at(&[("demo", 1)]));
    assert!(run(labels(&["bug", "nope"])).await.is_empty());
    // Across repositories the label of that name in each repository counts.
    let everywhere = issues::IssueQuery {
        labels: vec!["bug".into()],
        ..Default::default()
    };
    assert_eq!(
        run(everywhere).await,
        at(&[("demo", 1), ("demo", 2), ("other", 1)])
    );
    assert_eq!(
        run(issues::IssueQuery {
            milestone: Some("V1".into()),
            ..here()
        })
        .await,
        at(&[("demo", 2)])
    );
    assert_eq!(
        run(issues::IssueQuery {
            no_milestone: true,
            ..here()
        })
        .await,
        at(&[("demo", 1), ("demo", 3)])
    );
    assert_eq!(
        run(issues::IssueQuery {
            assignee: Some("ALICE".into()),
            ..here()
        })
        .await,
        at(&[("demo", 3)])
    );
    assert_eq!(
        run(issues::IssueQuery {
            no_assignee: true,
            ..here()
        })
        .await,
        at(&[("demo", 1), ("demo", 2)])
    );
    assert_eq!(
        run(issues::IssueQuery {
            mentioned: Some("root".into()),
            ..here()
        })
        .await,
        at(&[("demo", 1), ("demo", 2)])
    );
    assert!(
        run(issues::IssueQuery {
            mentioned: Some("nobody".into()),
            ..here()
        })
        .await
        .is_empty()
    );
    // Filters combine, and the counters use them too.
    let both = issues::IssueQuery {
        labels: vec!["bug".into()],
        mentioned: Some("root".into()),
        no_milestone: true,
        ..here()
    };
    assert_eq!(run(both.clone()).await, at(&[("demo", 1)]));
    let counts = issues::count_issues(f.ctx(), &alice, both).await.unwrap();
    assert_eq!((counts.open, counts.closed), (1, 0));
    let _ = (&one, &three);
}
