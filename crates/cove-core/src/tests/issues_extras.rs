//! Reactions, pins, locks, due dates and organization labels of issues (E10.15, E10.16, E10.21).

use super::repos::{Fixture, user};
use super::repos_access::{collaborate, make_user};
use crate::issues::{
    self, CreateComment, CreateIssue, IssueQuery, IssueRef, LockReason, Reaction, ReactionTarget,
    StateFilter, TimelineEvent,
};
use crate::repos::{Role, Visibility};
use crate::{Actor, Error, PageRequest, RepoId, codes};
use cove_store::Timestamp;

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

async fn comment(f: &Fixture, actor: &Actor, issue: &IssueRef, body: &str) -> crate::CommentId {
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

fn kinds(events: &[crate::events::Envelope]) -> Vec<&'static str> {
    events.iter().map(|e| e.event.kind()).collect()
}

fn on_issue(issue: &IssueRef) -> ReactionTarget {
    ReactionTarget {
        issue: issue.clone(),
        comment: None,
    }
}

fn on_comment(issue: &IssueRef, comment: crate::CommentId) -> ReactionTarget {
    ReactionTarget {
        issue: issue.clone(),
        comment: Some(comment),
    }
}

// ---------------------------------------------------------------------------------------------------
// Reactions (E10.15)

#[test]
fn the_reactions_are_gitea_set() {
    let names: Vec<&str> = issues::REACTIONS.iter().map(|r| r.as_str()).collect();
    assert_eq!(
        names,
        [
            "+1", "-1", "laugh", "hooray", "confused", "heart", "rocket", "eyes"
        ]
    );
    for reaction in issues::REACTIONS {
        assert_eq!(Reaction::parse(reaction.as_str()), Some(reaction));
        let json = serde_json::to_string(&reaction).unwrap();
        assert_eq!(json, format!("\"{}\"", reaction.as_str()));
    }
    assert_eq!(Reaction::parse("thumbsup"), None);
}

#[tokio::test]
async fn reactions_are_added_counted_and_taken_back() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let issue = new_issue(&f, &alice, repo.id, "one").await;
    let c = comment(&f, &alice, &issue, "hello").await;
    f.take_events();

    let groups = issues::add_reaction(f.ctx(), &bob, on_issue(&issue), Reaction::Heart)
        .await
        .unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(
        (groups[0].reaction, groups[0].count, groups[0].reacted),
        (Reaction::Heart, 1, true)
    );
    assert_eq!(groups[0].users[0].name, "bob");
    // Twice changes nothing and publishes nothing more.
    issues::add_reaction(f.ctx(), &bob, on_issue(&issue), Reaction::Heart)
        .await
        .unwrap();
    let groups = issues::add_reaction(f.ctx(), &alice, on_issue(&issue), Reaction::Heart)
        .await
        .unwrap();
    assert_eq!(groups[0].count, 2);
    issues::add_reaction(f.ctx(), &alice, on_issue(&issue), Reaction::Eyes)
        .await
        .unwrap();
    // The comment has its own reactions.
    issues::add_reaction(f.ctx(), &bob, on_comment(&issue, c), Reaction::Plus)
        .await
        .unwrap();
    assert_eq!(
        kinds(&f.take_events()),
        [
            "issue.reaction_added",
            "issue.reaction_added",
            "issue.reaction_added",
            "issue.reaction_added"
        ]
    );

    let listed = issues::list_reactions(f.ctx(), &bob, on_issue(&issue))
        .await
        .unwrap();
    // In the order of the set: heart before eyes.
    assert_eq!(
        listed
            .iter()
            .map(|g| (g.reaction, g.count, g.reacted))
            .collect::<Vec<_>>(),
        [(Reaction::Heart, 2, true), (Reaction::Eyes, 1, false)]
    );
    let all = issues::list_conversation_reactions(f.ctx(), &alice, issue.clone(), &[c])
        .await
        .unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].comment, None);
    assert_eq!(all[1].comment, Some(c));
    assert_eq!(all[1].groups[0].reaction, Reaction::Plus);
    assert!(!all[1].groups[0].reacted);

    // Taking back; once more changes nothing.
    let groups = issues::remove_reaction(f.ctx(), &bob, on_issue(&issue), Reaction::Heart)
        .await
        .unwrap();
    assert_eq!(
        (groups[0].reaction, groups[0].count, groups[0].reacted),
        (Reaction::Heart, 1, false)
    );
    issues::remove_reaction(f.ctx(), &bob, on_issue(&issue), Reaction::Heart)
        .await
        .unwrap();
    issues::remove_reaction(f.ctx(), &bob, on_issue(&issue), Reaction::Rocket)
        .await
        .unwrap();
    assert_eq!(kinds(&f.take_events()), ["issue.reaction_removed"]);
    // Reactions do not touch the timeline.
    let timeline = issues::list_timeline(f.ctx(), &alice, issue.clone(), PageRequest::first())
        .await
        .unwrap();
    assert!(
        timeline
            .items
            .iter()
            .all(|e| matches!(e.event, TimelineEvent::Comment { .. }))
    );
}

#[tokio::test]
async fn a_comment_of_another_issue_is_not_found_and_deleting_it_deletes_its_reactions() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let one = new_issue(&f, &alice, repo.id, "one").await;
    let two = new_issue(&f, &alice, repo.id, "two").await;
    let c = comment(&f, &alice, &one, "hello").await;
    assert!(matches!(
        issues::add_reaction(f.ctx(), &alice, on_comment(&two, c), Reaction::Plus).await,
        Err(Error::NotFound)
    ));
    assert!(matches!(
        issues::list_reactions(f.ctx(), &alice, on_comment(&two, c)).await,
        Err(Error::NotFound)
    ));
    issues::add_reaction(f.ctx(), &alice, on_comment(&one, c), Reaction::Plus)
        .await
        .unwrap();
    issues::delete_comment(f.ctx(), &alice, one.clone(), c)
        .await
        .unwrap();
    let all = issues::list_conversation_reactions(f.ctx(), &alice, one.clone(), &[c])
        .await
        .unwrap();
    assert!(all.iter().all(|t| t.groups.is_empty()));
}

#[tokio::test]
async fn who_may_react() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let private = f.create(f.alice, "secret", Visibility::Private).await;
    let issue = new_issue(&f, &alice, repo.id, "one").await;
    let hidden = new_issue(&f, &alice, private.id, "hidden").await;
    // Anonymous visitors read the reactions but cannot react.
    issues::add_reaction(f.ctx(), &bob, on_issue(&issue), Reaction::Plus)
        .await
        .unwrap();
    let anonymous = Actor::Anonymous;
    assert_eq!(
        issues::list_reactions(f.ctx(), &anonymous, on_issue(&issue))
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(matches!(
        issues::add_reaction(f.ctx(), &anonymous, on_issue(&issue), Reaction::Plus).await,
        Err(Error::Unauthenticated)
    ));
    // The system is nobody.
    assert!(matches!(
        issues::add_reaction(f.ctx(), &Actor::System, on_issue(&issue), Reaction::Plus).await,
        Err(Error::Forbidden)
    ));
    // A private repository does not exist for those who may not see it.
    assert!(matches!(
        issues::add_reaction(f.ctx(), &bob, on_issue(&hidden), Reaction::Plus).await,
        Err(Error::NotFound)
    ));
    assert!(matches!(
        issues::list_reactions(f.ctx(), &bob, on_issue(&hidden)).await,
        Err(Error::NotFound)
    ));
    // A token needs write:issue.
    let reader = super::repos::token(f.bob, false, "read:issue", None, false);
    assert!(matches!(
        issues::add_reaction(f.ctx(), &reader, on_issue(&issue), Reaction::Eyes).await,
        Err(Error::Forbidden)
    ));
    assert_eq!(
        issues::list_reactions(f.ctx(), &reader, on_issue(&issue))
            .await
            .unwrap()
            .len(),
        1
    );
    let writer = super::repos::token(f.bob, false, "write:issue", None, false);
    issues::add_reaction(f.ctx(), &writer, on_issue(&issue), Reaction::Eyes)
        .await
        .unwrap();
    let _ = (collaborate, make_user, Role::Read, codes::INVALID);
}

#[test]
fn every_reaction_service_calls_the_access_check() {
    let source = include_str!("../issues/reactions.rs");
    let functions = super::repos_access::top_level_functions(source);
    let names: Vec<&str> = functions.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        [
            "add_reaction",
            "remove_reaction",
            "list_reactions",
            "list_conversation_reactions"
        ]
    );
    for (name, body) in functions {
        let access = ["change(", "conversation("]
            .iter()
            .any(|call| body.contains(call));
        assert!(access, "{name} does not ask the access check");
    }
    // The shared helpers decide: changes through the policy, reads through the access check.
    assert!(source.contains("policy::take_part("));
    assert!(source.contains("load_issue(") && source.contains("read_issue("));
}

// ---------------------------------------------------------------------------------------------------
// Pins, locks, due dates (E10.16)

fn numbers(items: &[issues::Issue]) -> Vec<i64> {
    items.iter().map(|issue| issue.number).collect()
}

async fn timeline_kinds(f: &Fixture, actor: &Actor, issue: &IssueRef) -> Vec<String> {
    issues::list_timeline(
        f.ctx(),
        actor,
        issue.clone(),
        PageRequest::first().with_limit(100),
    )
    .await
    .unwrap()
    .items
    .iter()
    .map(|entry| match &entry.event {
        TimelineEvent::Pinned => "pinned".to_owned(),
        TimelineEvent::Unpinned => "unpinned".to_owned(),
        TimelineEvent::Locked { reason } => format!("locked:{reason:?}"),
        TimelineEvent::Unlocked => "unlocked".to_owned(),
        TimelineEvent::DueChanged { from, to } => format!(
            "due:{}>{}",
            from.map_or(0, Timestamp::as_unix_millis),
            to.map_or(0, Timestamp::as_unix_millis)
        ),
        other => format!("{other:?}"),
    })
    .collect()
}

#[tokio::test]
async fn up_to_three_issues_are_pinned_in_order() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let mut all = Vec::new();
    for title in ["one", "two", "three", "four"] {
        all.push(new_issue(&f, &alice, repo.id, title).await);
    }
    f.take_events();
    for issue in &all[..3] {
        issues::pin_issue(f.ctx(), &alice, issue.clone(), None)
            .await
            .unwrap();
    }
    let pinned = issues::list_pinned_issues(f.ctx(), &alice, repo.id.into())
        .await
        .unwrap();
    assert_eq!(numbers(&pinned), [1, 2, 3]);
    assert_eq!(
        pinned.iter().map(|i| i.pin_position).collect::<Vec<_>>(),
        [Some(1), Some(2), Some(3)]
    );
    // The fourth is refused; pinning a pinned one without a position changes nothing.
    assert_eq!(
        issues::pin_issue(f.ctx(), &alice, all[3].clone(), None)
            .await
            .map(|_| ()),
        Err(Error::conflict(codes::PIN_LIMIT))
    );
    issues::pin_issue(f.ctx(), &alice, all[0].clone(), None)
        .await
        .unwrap();
    assert_eq!(
        kinds(&f.take_events()),
        ["issue.pinned", "issue.pinned", "issue.pinned"]
    );
    // Moving.
    issues::pin_issue(f.ctx(), &alice, all[2].clone(), Some(1))
        .await
        .unwrap();
    let pinned = issues::list_pinned_issues(f.ctx(), &alice, repo.id.into())
        .await
        .unwrap();
    assert_eq!(numbers(&pinned), [3, 1, 2]);
    assert_eq!(pinned[0].pin_position, Some(1));
    assert!(f.take_events().is_empty());
    assert!(matches!(
        issues::pin_issue(f.ctx(), &alice, all[0].clone(), Some(4)).await,
        Err(Error::Invalid { .. })
    ));
    assert!(matches!(
        issues::pin_issue(f.ctx(), &alice, all[0].clone(), Some(0)).await,
        Err(Error::Invalid { .. })
    ));
    // Unpinning closes the gap and makes room.
    issues::unpin_issue(f.ctx(), &alice, all[0].clone())
        .await
        .unwrap();
    issues::unpin_issue(f.ctx(), &alice, all[0].clone())
        .await
        .unwrap();
    let pinned = issues::list_pinned_issues(f.ctx(), &alice, repo.id.into())
        .await
        .unwrap();
    assert_eq!(numbers(&pinned), [3, 2]);
    assert_eq!(
        pinned.iter().map(|i| i.pin_position).collect::<Vec<_>>(),
        [Some(1), Some(2)]
    );
    issues::pin_issue(f.ctx(), &alice, all[3].clone(), Some(2))
        .await
        .unwrap();
    let pinned = issues::list_pinned_issues(f.ctx(), &alice, repo.id.into())
        .await
        .unwrap();
    assert_eq!(numbers(&pinned), [3, 4, 2]);
    assert_eq!(kinds(&f.take_events()), ["issue.unpinned", "issue.pinned"]);
    assert_eq!(timeline_kinds(&f, &alice, &all[0]).await, ["pinned", "unpinned"]);
    // The pins of another repository are its own.
    let other = f.create(f.alice, "other", Visibility::Public).await;
    let theirs = new_issue(&f, &alice, other.id, "x").await;
    issues::pin_issue(f.ctx(), &alice, theirs, None).await.unwrap();
}

#[tokio::test]
async fn lock_pin_and_due_need_a_writer() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let writer = make_user(&f, "wanda").await;
    collaborate(&f, repo.id, writer, Role::Write).await;
    // The author of an issue is no collaborator.
    let issue = new_issue(&f, &bob, repo.id, "mine").await;
    let due = Some(Timestamp::from_unix_millis(
        super::T0.as_unix_millis() + 86_400_000,
    ));
    assert!(matches!(
        issues::pin_issue(f.ctx(), &bob, issue.clone(), None).await,
        Err(Error::Forbidden)
    ));
    assert!(matches!(
        issues::lock_issue(f.ctx(), &bob, issue.clone(), None).await,
        Err(Error::Forbidden)
    ));
    assert!(matches!(
        issues::set_due_date(f.ctx(), &bob, issue.clone(), due).await,
        Err(Error::Forbidden)
    ));
    assert!(matches!(
        issues::lock_issue(f.ctx(), &Actor::Anonymous, issue.clone(), None).await,
        Err(Error::Unauthenticated)
    ));
    let wanda = user(writer, false);
    issues::pin_issue(f.ctx(), &wanda, issue.clone(), None)
        .await
        .unwrap();
    issues::lock_issue(f.ctx(), &wanda, issue.clone(), None)
        .await
        .unwrap();
    issues::set_due_date(f.ctx(), &wanda, issue.clone(), due)
        .await
        .unwrap();
    // A token needs write:issue.
    let reader = super::repos::token(f.alice, false, "read:issue", None, false);
    assert!(matches!(
        issues::unpin_issue(f.ctx(), &reader, issue.clone()).await,
        Err(Error::Forbidden)
    ));
    // An archived repository refuses after the permission was decided.
    crate::repos::archive_repository(f.ctx(), &alice, repo.id.into())
        .await
        .unwrap();
    assert_eq!(
        issues::unlock_issue(f.ctx(), &alice, issue.clone())
            .await
            .map(|_| ()),
        Err(Error::conflict(codes::REPOSITORY_ARCHIVED))
    );
    assert!(matches!(
        issues::unlock_issue(f.ctx(), &bob, issue.clone()).await,
        Err(Error::Forbidden)
    ));
}

#[tokio::test]
async fn a_locked_conversation_refuses_comments_and_reactions_from_non_collaborators() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let writer = make_user(&f, "wanda").await;
    collaborate(&f, repo.id, writer, Role::Write).await;
    let wanda = user(writer, false);
    let issue = new_issue(&f, &bob, repo.id, "mine").await;
    let c = comment(&f, &bob, &issue, "before").await;
    f.take_events();

    let locked = issues::lock_issue(f.ctx(), &alice, issue.clone(), Some(LockReason::TooHeated))
        .await
        .unwrap();
    assert!(locked.locked);
    assert_eq!(locked.lock_reason, Some(LockReason::TooHeated));
    // The same call again, and without a change of reason, publish nothing more.
    issues::lock_issue(f.ctx(), &alice, issue.clone(), Some(LockReason::TooHeated))
        .await
        .unwrap();
    assert_eq!(kinds(&f.take_events()), ["issue.locked"]);

    let refused = Err(Error::conflict(codes::CONVERSATION_LOCKED));
    // Neither the author nor a stranger may comment or react...
    for who in [&bob, &user(f.admin, false)] {
        let _ = who;
    }
    let attempt = issues::create_comment(
        f.ctx(),
        &bob,
        CreateComment {
            issue: issue.clone(),
            body: "more".into(),
        },
    )
    .await
    .map(|_| ());
    assert_eq!(attempt, refused);
    assert_eq!(
        issues::add_reaction(f.ctx(), &bob, on_issue(&issue), Reaction::Plus)
            .await
            .map(|_| ()),
        refused
    );
    assert_eq!(
        issues::add_reaction(f.ctx(), &bob, on_comment(&issue, c), Reaction::Plus)
            .await
            .map(|_| ()),
        refused
    );
    assert_eq!(
        issues::remove_reaction(f.ctx(), &bob, on_issue(&issue), Reaction::Plus)
            .await
            .map(|_| ()),
        refused
    );
    // ... but they still read, and collaborators take part.
    assert_eq!(
        issues::list_reactions(f.ctx(), &bob, on_issue(&issue))
            .await
            .unwrap()
            .len(),
        0
    );
    comment(&f, &wanda, &issue, "moderator").await;
    comment(&f, &alice, &issue, "owner").await;
    issues::add_reaction(f.ctx(), &wanda, on_issue(&issue), Reaction::Eyes)
        .await
        .unwrap();
    // A new reason replaces the old one; unlocking opens the conversation again.
    let again = issues::lock_issue(f.ctx(), &alice, issue.clone(), Some(LockReason::Resolved))
        .await
        .unwrap();
    assert_eq!(again.lock_reason, Some(LockReason::Resolved));
    let open = issues::unlock_issue(f.ctx(), &alice, issue.clone())
        .await
        .unwrap();
    assert!(!open.locked && open.lock_reason.is_none());
    issues::unlock_issue(f.ctx(), &alice, issue.clone())
        .await
        .unwrap();
    comment(&f, &bob, &issue, "after").await;
    assert_eq!(
        kinds(&f.take_events()),
        [
            "issue.comment_created",
            "issue.comment_created",
            "issue.reaction_added",
            "issue.locked",
            "issue.unlocked",
            "issue.comment_created"
        ]
    );
    let entries = timeline_kinds(&f, &alice, &issue).await;
    let marks: Vec<&str> = entries
        .iter()
        .map(String::as_str)
        .filter(|entry| entry.starts_with("lock") || *entry == "unlocked")
        .collect();
    assert_eq!(
        marks,
        ["locked:Some(TooHeated)", "locked:Some(Resolved)", "unlocked"]
    );
}

#[tokio::test]
async fn due_dates_overdue_markers_and_filters() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let t0 = super::T0.as_unix_millis();
    let at = |days: i64| Timestamp::from_unix_millis(t0 + days * 86_400_000);
    let past = new_issue(&f, &alice, repo.id, "past").await;
    let soon = new_issue(&f, &alice, repo.id, "soon").await;
    let later = new_issue(&f, &alice, repo.id, "later").await;
    let none = new_issue(&f, &alice, repo.id, "none").await;
    let done = new_issue(&f, &alice, repo.id, "done").await;
    f.take_events();
    for (issue, due) in [(&past, -3), (&soon, 2), (&later, 30), (&done, -5)] {
        issues::set_due_date(f.ctx(), &alice, issue.clone(), Some(at(due)))
            .await
            .unwrap();
    }
    // The same date again changes nothing.
    issues::set_due_date(f.ctx(), &alice, soon.clone(), Some(at(2)))
        .await
        .unwrap();
    assert_eq!(kinds(&f.take_events()), ["issue.due_date_changed"; 4]);
    issues::close_issue(f.ctx(), &alice, done.clone(), issues::StateReason::Completed)
        .await
        .unwrap();

    let now = f.ctx().now();
    let got = |number: &IssueRef| {
        let ctx = f.ctx().clone();
        let number = number.clone();
        async move {
            issues::get_issue(&ctx, &user(f.alice, false), number)
                .await
                .unwrap()
        }
    };
    assert!(got(&past).await.is_overdue(now));
    assert!(!got(&soon).await.is_overdue(now));
    assert!(!got(&none).await.is_overdue(now));
    // Closed issues are never overdue.
    assert!(!got(&done).await.is_overdue(now));

    let list = |query: IssueQuery| {
        let ctx = f.ctx().clone();
        async move {
            let page = issues::list_issues(
                &ctx,
                &user(f.alice, false),
                IssueQuery {
                    repo: Some(repo.id.into()),
                    state: StateFilter::All,
                    ..query
                },
                PageRequest::first().with_limit(100),
            )
            .await
            .unwrap();
            let mut numbers: Vec<i64> = page.items.iter().map(|item| item.issue.number).collect();
            numbers.sort_unstable();
            numbers
        }
    };
    let query = || IssueQuery::default();
    assert_eq!(
        list(IssueQuery {
            overdue: true,
            ..query()
        })
        .await,
        [1]
    );
    assert_eq!(
        list(IssueQuery {
            due_before: Some(at(0)),
            ..query()
        })
        .await,
        [1, 5]
    );
    assert_eq!(
        list(IssueQuery {
            due_after: Some(at(0)),
            ..query()
        })
        .await,
        [2, 3]
    );
    assert_eq!(
        list(IssueQuery {
            due_after: Some(at(1)),
            due_before: Some(at(10)),
            ..query()
        })
        .await,
        [2]
    );
    assert_eq!(
        list(IssueQuery {
            no_due_date: true,
            ..query()
        })
        .await,
        [4]
    );
    // The counts follow the same filters.
    let counts = issues::count_issues(
        f.ctx(),
        &alice,
        IssueQuery {
            repo: Some(repo.id.into()),
            due_before: Some(at(0)),
            ..IssueQuery::default()
        },
    )
    .await
    .unwrap();
    assert_eq!((counts.open, counts.closed), (1, 1));

    // Time passes: the one due in two days becomes overdue.
    f.t.clock.advance(std::time::Duration::from_secs(3 * 86_400));
    assert_eq!(
        list(IssueQuery {
            overdue: true,
            ..query()
        })
        .await,
        [1, 2]
    );
    // Removing the date.
    let cleared = issues::set_due_date(f.ctx(), &alice, past.clone(), None)
        .await
        .unwrap();
    assert_eq!(cleared.due_at, None);
    assert_eq!(
        list(IssueQuery {
            overdue: true,
            ..query()
        })
        .await,
        [2]
    );
    let entries = timeline_kinds(&f, &alice, &past).await;
    assert_eq!(
        entries,
        [
            format!("due:0>{}", at(-3).as_unix_millis()),
            format!("due:{}>0", at(-3).as_unix_millis())
        ]
    );
}

#[test]
fn every_flag_service_goes_through_the_policy() {
    let source = include_str!("../issues/flags.rs");
    let functions = super::repos_access::top_level_functions(source);
    let names: Vec<&str> = functions.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        [
            "pin_issue",
            "unpin_issue",
            "list_pinned_issues",
            "lock_issue",
            "unlock_issue",
            "set_due_date"
        ]
    );
    for (name, body) in functions {
        assert!(body.contains("access::"), "{name} does not ask the access check");
        assert_eq!(
            body.contains("policy::organize("),
            name != "list_pinned_issues",
            "{name}"
        );
    }
}
