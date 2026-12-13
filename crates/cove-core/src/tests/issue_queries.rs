//! Issue queries (E10.2): filters, sorting, cursors, visibility across repositories, the counters and
//! the budget with 100,000 issues in one repository.

use std::time::{Duration, Instant};

use cove_store::count_queries;
use cove_store::ids::RepoId;
use cove_store::issues::{self as store, IssueState as StoredState, NewIssue};
use cove_store::{Timestamp, WriteTx};

use super::repos::{Fixture, invalid, token, user};
use super::repos_access::{collaborate, make_user};
use crate::discovery::SortOrder;
use crate::issues::{
    self, CreateComment, CreateIssue, IssueKind, IssueQuery, IssueRef, IssueSort, ListedIssue, StateFilter,
    StateReason,
};
use crate::repos::{Role, Visibility};
use crate::{Actor, Error, Page, PageRequest, codes};

async fn open(f: &Fixture, actor: &Actor, repo: RepoId, title: &str, body: &str) -> i64 {
    let input = CreateIssue {
        repo: repo.into(),
        title: title.to_owned(),
        body: body.to_owned(),
    };
    issues::create_issue(f.ctx(), actor, input).await.unwrap().number
}

fn in_repo(repo: RepoId) -> IssueQuery {
    IssueQuery {
        repo: Some(repo.into()),
        ..Default::default()
    }
}

/// `(repo name, number)` of every item of every page.
async fn all(
    f: &Fixture,
    actor: &Actor,
    query: &IssueQuery,
    limit: u32,
) -> Result<Vec<(String, i64)>, Error> {
    let mut found = Vec::new();
    let mut page = PageRequest::first().with_limit(limit);
    loop {
        let got = issues::list_issues(f.ctx(), actor, query.clone(), page).await?;
        found.extend(
            got.items
                .iter()
                .map(|i| (i.repository.name.clone(), i.issue.number)),
        );
        match got.next_cursor {
            Some(cursor) => page = PageRequest::after(cursor).with_limit(limit),
            None => return Ok(found),
        }
    }
}

fn numbers(found: &[(String, i64)]) -> Vec<i64> {
    found.iter().map(|(_, n)| *n).collect()
}

#[tokio::test]
async fn filters_sorting_and_cursors_of_one_repository() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    open(&f, &alice, repo.id, "Crash on start", "stack trace").await; // 1
    open(&f, &bob, repo.id, "100% broken_thing", "needs \\ care").await; // 2
    open(&f, &bob, repo.id, "Third", "mentions CRASH too").await; // 3
    open(&f, &alice, repo.id, "Fourth", "").await; // 4
    for n in 0..3 {
        f.take_events();
        let input = CreateComment {
            issue: IssueRef::new(repo.id, 3),
            body: format!("c{n}"),
        };
        issues::create_comment(f.ctx(), &bob, input).await.unwrap();
    }
    issues::close_issue(
        f.ctx(),
        &alice,
        IssueRef::new(repo.id, 4),
        StateReason::NotPlanned,
    )
    .await
    .unwrap();

    let listed = |query: IssueQuery| {
        let (f, alice) = (&f, &alice);
        async move { numbers(&all(f, alice, &query, 2).await.unwrap()) }
    };
    // Open by default, last changed first: #3 (commented), then 2, 1.
    assert_eq!(listed(in_repo(repo.id)).await, [3, 2, 1]);
    let state = |state| IssueQuery {
        state,
        ..in_repo(repo.id)
    };
    assert_eq!(listed(state(StateFilter::Closed)).await, [4]);
    assert_eq!(listed(state(StateFilter::All)).await, [4, 3, 2, 1]);
    // Authors, without regard to case.
    let by = |author: &str| IssueQuery {
        author: Some(author.to_owned()),
        state: StateFilter::All,
        ..in_repo(repo.id)
    };
    assert_eq!(listed(by("BOB")).await, [3, 2]);
    assert_eq!(listed(by("alice")).await, [4, 1]);
    assert_eq!(listed(by("nobody")).await, Vec::<i64>::new());
    // Text: title, body or comment (FTS5).
    let text = |text: &str| IssueQuery {
        text: Some(text.to_owned()),
        state: StateFilter::All,
        ..in_repo(repo.id)
    };
    assert_eq!(listed(text("crash")).await, [3, 1]);
    // Words match as prefixes, all of them must be found, case and accents do not matter.
    assert_eq!(listed(text("CRA sta")).await, [1]);
    assert_eq!(listed(text("100%")).await, [2]);
    assert_eq!(listed(text("brok thing")).await, [2]);
    assert_eq!(listed(text("crash thing")).await, Vec::<i64>::new());
    // Text without a word matches nothing; the syntax of FTS5 is just punctuation.
    for nothing in ["%", "_", "\\", "*", "NEAR(", "title:crash", "crash OR zzz"] {
        assert_eq!(listed(text(nothing)).await, Vec::<i64>::new(), "{nothing}");
    }
    assert_eq!(listed(text("\"crash")).await, [3, 1]);
    assert_eq!(listed(text("crash -third")).await, [3]);
    assert_eq!(listed(text("   ")).await, [4, 3, 2, 1]);
    assert_eq!(
        issues::list_issues(f.ctx(), &alice, text(&"x".repeat(101)), PageRequest::first())
            .await
            .map(|_| ()),
        Err(invalid(&[("text", codes::TOO_LONG)]))
    );
    // Sorts and directions; the id breaks ties.
    let sorted = |sort, order| IssueQuery {
        sort,
        order,
        state: StateFilter::All,
        ..in_repo(repo.id)
    };
    assert_eq!(listed(sorted(IssueSort::Comments, None)).await, [3, 4, 2, 1]);
    assert_eq!(
        listed(sorted(IssueSort::Comments, Some(SortOrder::Asc))).await,
        [1, 2, 4, 3]
    );
    assert_eq!(
        listed(sorted(IssueSort::Created, Some(SortOrder::Asc))).await,
        [1, 2, 3, 4]
    );
    assert_eq!(listed(sorted(IssueSort::Created, None)).await, [4, 3, 2, 1]);
    // Time ranges: from inclusive, until exclusive.
    let all_issues = issues::list_issues(
        f.ctx(),
        &alice,
        sorted(IssueSort::Created, Some(SortOrder::Asc)),
        PageRequest::first(),
    )
    .await
    .unwrap();
    let created: Vec<Timestamp> = all_issues.items.iter().map(|i| i.issue.created_at).collect();
    let ranged = IssueQuery {
        created_from: Some(created[1]),
        created_until: Some(created[3]),
        ..sorted(IssueSort::Created, Some(SortOrder::Asc))
    };
    let expected: Vec<i64> = all_issues
        .items
        .iter()
        .filter(|i| i.issue.created_at >= created[1] && i.issue.created_at < created[3])
        .map(|i| i.issue.number)
        .collect();
    assert_eq!(listed(ranged).await, expected);
    let never = IssueQuery {
        updated_from: Some(Timestamp::from_unix_millis(i64::MAX / 2)),
        ..sorted(IssueSort::Updated, None)
    };
    assert_eq!(listed(never).await, Vec::<i64>::new());
    // A cursor of another sort, another direction or another list is refused.
    let page = issues::list_issues(
        f.ctx(),
        &alice,
        state(StateFilter::All),
        PageRequest::first().with_limit(1),
    )
    .await
    .unwrap();
    let cursor = page.next_cursor.unwrap();
    for other in [
        IssueQuery {
            sort: IssueSort::Created,
            ..state(StateFilter::All)
        },
        IssueQuery {
            order: Some(SortOrder::Asc),
            ..state(StateFilter::All)
        },
    ] {
        let got = issues::list_issues(f.ctx(), &alice, other, PageRequest::after(cursor.clone())).await;
        assert_eq!(got.map(|_| ()), Err(invalid(&[("cursor", codes::INVALID)])));
    }
    let got = issues::list_issues(
        f.ctx(),
        &alice,
        state(StateFilter::All),
        PageRequest::after("garbage".parse().unwrap()),
    )
    .await;
    assert_eq!(got.map(|_| ()), Err(invalid(&[("cursor", codes::INVALID)])));
}

#[tokio::test]
async fn a_page_stays_stable_while_issues_change() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    for n in 0..6 {
        open(&f, &alice, repo.id, &format!("t{n}"), "").await;
    }
    let query = IssueQuery {
        sort: IssueSort::Created,
        ..in_repo(repo.id)
    };
    let first = issues::list_issues(f.ctx(), &alice, query.clone(), PageRequest::first().with_limit(2))
        .await
        .unwrap();
    assert_eq!(
        first.items.iter().map(|i| i.issue.number).collect::<Vec<_>>(),
        [6, 5]
    );
    // A new issue and a change of an old one do not move the position.
    open(&f, &alice, repo.id, "late", "").await;
    issues::close_issue(f.ctx(), &alice, IssueRef::new(repo.id, 3), StateReason::Completed)
        .await
        .unwrap();
    let next = issues::list_issues(
        f.ctx(),
        &alice,
        query,
        PageRequest::after(first.next_cursor.unwrap()).with_limit(10),
    )
    .await
    .unwrap();
    assert_eq!(
        next.items.iter().map(|i| i.issue.number).collect::<Vec<_>>(),
        [4, 2, 1]
    );
}

#[tokio::test]
async fn across_repositories_only_what_the_actor_may_read() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let carol_id = make_user(&f, "carol").await;
    let carol = user(carol_id, false);
    let admin = user(f.admin, true);
    let public = f.create(f.alice, "pub", Visibility::Public).await;
    let private = f.create(f.alice, "priv", Visibility::Private).await;
    let off = f.create(f.alice, "off", Visibility::Public).await;
    collaborate(&f, private.id, carol_id, Role::Read).await;
    open(&f, &bob, public.id, "p1", "").await;
    open(&f, &alice, private.id, "s1", "").await;
    open(&f, &alice, private.id, "s2", "").await;
    open(&f, &bob, off.id, "o1", "").await;
    issues::set_issues_enabled(f.ctx(), &alice, off.id.into(), false)
        .await
        .unwrap();
    let everything = IssueQuery {
        sort: IssueSort::Created,
        order: Some(SortOrder::Asc),
        ..Default::default()
    };
    let names = |found: Vec<(String, i64)>| {
        found
            .into_iter()
            .map(|(r, n)| format!("{r}#{n}"))
            .collect::<Vec<_>>()
    };

    assert_eq!(
        names(all(&f, &Actor::Anonymous, &everything, 2).await.unwrap()),
        ["pub#1"]
    );
    assert_eq!(names(all(&f, &bob, &everything, 2).await.unwrap()), ["pub#1"]);
    assert_eq!(
        names(all(&f, &carol, &everything, 2).await.unwrap()),
        ["pub#1", "priv#1", "priv#2"]
    );
    assert_eq!(
        names(all(&f, &alice, &everything, 2).await.unwrap()),
        ["pub#1", "priv#1", "priv#2"]
    );
    assert_eq!(
        names(all(&f, &admin, &everything, 2).await.unwrap()),
        ["pub#1", "priv#1", "priv#2"]
    );
    // "My issues": by author across repositories.
    let mine = IssueQuery {
        author: Some("alice".into()),
        ..everything.clone()
    };
    assert_eq!(
        names(all(&f, &alice, &mine, 1).await.unwrap()),
        ["priv#1", "priv#2"]
    );
    assert_eq!(all(&f, &bob, &mine, 1).await.unwrap(), []);
    // The repository of a listed issue.
    let page = issues::list_issues(f.ctx(), &carol, everything.clone(), PageRequest::first())
        .await
        .unwrap();
    let ListedIssue {
        repository, issue, ..
    } = &page.items[1];
    assert_eq!(
        (repository.owner.as_str(), repository.name.as_str()),
        ("alice", "priv")
    );
    assert_eq!((repository.id, issue.repository), (private.id, private.id));

    // Tokens: the scope, the repository restriction.
    let reads = token(f.alice, false, "read:issue,read:repository", None, true);
    assert_eq!(all(&f, &reads, &everything, 10).await.map(|v| v.len()), Ok(3));
    let narrow = token(
        f.alice,
        false,
        "read:issue,read:repository",
        Some(&[public.id]),
        true,
    );
    assert_eq!(names(all(&f, &narrow, &everything, 10).await.unwrap()), ["pub#1"]);
    let no_issue = token(f.alice, false, "read:repository", None, true);
    assert_eq!(all(&f, &no_issue, &everything, 10).await, Err(Error::Forbidden));
    let none = token(f.alice, false, "read:issue", None, true);
    assert_eq!(all(&f, &none, &everything, 10).await, Err(Error::Forbidden));

    // One repository: the same refusals as for reading an issue.
    assert_eq!(
        all(&f, &bob, &in_repo(private.id), 10).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        all(&f, &Actor::Anonymous, &in_repo(private.id), 10).await,
        Err(Error::NotFound)
    );
    assert_eq!(all(&f, &bob, &in_repo(off.id), 10).await, Err(Error::NotFound));
    assert_eq!(all(&f, &alice, &in_repo(off.id), 10).await, Err(Error::NotFound));
    assert_eq!(
        all(&f, &carol, &in_repo(private.id), 10).await.map(|v| v.len()),
        Ok(2)
    );
    // Pull requests are another kind: none yet.
    let prs = IssueQuery {
        kind: IssueKind::PullRequest,
        ..everything.clone()
    };
    assert_eq!(all(&f, &alice, &prs, 10).await, Ok(vec![]));
}

#[tokio::test]
async fn counters_answer_open_and_closed_for_the_same_filters() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let other = f.create(f.alice, "other", Visibility::Private).await;
    for n in 0..5 {
        open(&f, &bob, repo.id, &format!("bug {n}"), "").await;
    }
    open(&f, &alice, repo.id, "feature", "").await;
    open(&f, &alice, other.id, "bug", "").await;
    for n in [1, 2] {
        issues::close_issue(f.ctx(), &alice, IssueRef::new(repo.id, n), StateReason::Completed)
            .await
            .unwrap();
    }
    let counts = |q| issues::count_issues(f.ctx(), &alice, q);
    let c = counts(in_repo(repo.id)).await.unwrap();
    assert_eq!((c.open, c.closed), (4, 2));
    let c = counts(IssueQuery {
        state: StateFilter::Closed,
        ..in_repo(repo.id)
    })
    .await
    .unwrap();
    assert_eq!((c.open, c.closed), (4, 2));
    let c = counts(IssueQuery {
        text: Some("bug".into()),
        ..in_repo(repo.id)
    })
    .await
    .unwrap();
    assert_eq!((c.open, c.closed), (3, 2));
    let c = counts(IssueQuery::default()).await.unwrap();
    assert_eq!((c.open, c.closed), (5, 2));
    let (c, queries) = count_queries(issues::count_issues(f.ctx(), &bob, IssueQuery::default())).await;
    assert_eq!((c.unwrap().open, queries), (4, 1));
    assert_eq!(
        issues::count_issues(f.ctx(), &bob, in_repo(other.id)).await,
        Err(Error::NotFound)
    );
}

/// 100,000 issues in one repository (and a few in another), inserted through the store.
async fn insert_many(f: &Fixture, repo: RepoId, count: i64) {
    let mut tx: WriteTx = f.t.store.write().await.unwrap();
    for n in 0..count {
        let number = store::next_number(&mut tx, repo).await.unwrap();
        // Times with ties (three issues per millisecond-step of 7), authors alternating.
        let at = Timestamp::from_unix_millis(1_700_000_000_000 + (n / 3) * 7);
        let author = if n % 2 == 0 { f.alice } else { f.bob };
        let title = format!("Issue {n} about topic{}", n % 1000);
        let id = store::insert(
            &mut tx,
            &NewIssue {
                repository_id: repo,
                number,
                kind: "issue",
                title: &title,
                body: "Some body text that is a little longer than the title, with words.",
                author_id: Some(author),
                now: at,
            },
        )
        .await
        .unwrap();
        if n % 10 == 0 {
            store::set_state(
                &mut tx,
                id,
                StoredState::Closed {
                    by: None,
                    reason: "completed",
                },
                at,
            )
            .await
            .unwrap();
        }
        if n % 50 == 0 {
            store::touch(&mut tx, id, 1, at).await.unwrap();
        }
    }
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn a_hundred_thousand_issues_cost_two_queries_per_page() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let repo = f.create(f.alice, "big", Visibility::Public).await;
    let small = f.create(f.alice, "small", Visibility::Public).await;
    open(&f, &alice, small.id, "small one", "").await;
    insert_many(&f, repo.id, 100_000).await;
    let bound = Duration::from_millis(1500);

    let queries: Vec<(&str, IssueQuery)> = vec![
        ("default", in_repo(repo.id)),
        (
            "closed",
            IssueQuery {
                state: StateFilter::Closed,
                ..in_repo(repo.id)
            },
        ),
        (
            "all",
            IssueQuery {
                state: StateFilter::All,
                ..in_repo(repo.id)
            },
        ),
        (
            "author",
            IssueQuery {
                author: Some("bob".into()),
                ..in_repo(repo.id)
            },
        ),
        (
            "text",
            IssueQuery {
                text: Some("topic777".into()),
                ..in_repo(repo.id)
            },
        ),
        (
            "text-rare",
            IssueQuery {
                text: Some("Issue 99999 ".into()),
                ..in_repo(repo.id)
            },
        ),
        (
            "text-none",
            IssueQuery {
                text: Some("nothing-like-this".into()),
                ..in_repo(repo.id)
            },
        ),
        (
            "range",
            IssueQuery {
                created_from: Some(Timestamp::from_unix_millis(1_700_000_100_000)),
                created_until: Some(Timestamp::from_unix_millis(1_700_000_200_000)),
                ..in_repo(repo.id)
            },
        ),
        (
            "created asc",
            IssueQuery {
                sort: IssueSort::Created,
                order: Some(SortOrder::Asc),
                ..in_repo(repo.id)
            },
        ),
        (
            "comments",
            IssueQuery {
                sort: IssueSort::Comments,
                ..in_repo(repo.id)
            },
        ),
        (
            "comments all",
            IssueQuery {
                sort: IssueSort::Comments,
                state: StateFilter::All,
                ..in_repo(repo.id)
            },
        ),
        ("across", IssueQuery::default()),
        (
            "mine",
            IssueQuery {
                author: Some("alice".into()),
                ..Default::default()
            },
        ),
    ];
    for (name, query) in &queries {
        // The first page and a page deep inside the list.
        let started = Instant::now();
        let (first, count) = count_queries(issues::list_issues(
            f.ctx(),
            &bob,
            query.clone(),
            PageRequest::first().with_limit(100),
        ))
        .await;
        let first: Page<ListedIssue> = first.unwrap();
        let expected = if query.repo.is_some() { 2 } else { 1 };
        assert!(count <= 2 && count == expected, "{name}: {count} queries");
        assert!(
            started.elapsed() < bound,
            "{name}: first page took {:?}",
            started.elapsed()
        );
        let mut cursor = first.next_cursor;
        for _ in 0..3 {
            let Some(next) = cursor.take() else { break };
            let started = Instant::now();
            let (page, count) = count_queries(issues::list_issues(
                f.ctx(),
                &bob,
                query.clone(),
                PageRequest::after(next).with_limit(100),
            ))
            .await;
            let page = page.unwrap();
            assert!(count <= 2, "{name}: {count} queries");
            assert!(
                started.elapsed() < bound,
                "{name}: page took {:?}",
                started.elapsed()
            );
            cursor = page.next_cursor;
        }
        let started = Instant::now();
        let (counted, count) = count_queries(issues::count_issues(f.ctx(), &bob, query.clone())).await;
        counted.unwrap();
        assert!(count <= 2, "{name}: count {count} queries");
        assert!(
            started.elapsed() < bound,
            "{name}: count took {:?}",
            started.elapsed()
        );
    }
    // Spot checks of what the big list holds.
    let c = issues::count_issues(f.ctx(), &bob, in_repo(repo.id))
        .await
        .unwrap();
    assert_eq!((c.open, c.closed), (90_000, 10_000));
    let page = issues::list_issues(
        f.ctx(),
        &bob,
        IssueQuery {
            text: Some("topic777".into()),
            ..in_repo(repo.id)
        },
        PageRequest::first().with_limit(100),
    )
    .await
    .unwrap();
    assert_eq!(page.items.len(), 100);
}

#[test]
fn every_query_function_goes_through_the_access_check() {
    let source = include_str!("../issues/query.rs");
    let functions = super::repos_access::top_level_functions(source);
    let names: Vec<&str> = functions.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["list_issues", "count_issues", "list_issues_detailed"]);
    // The detailed list reads its issues through `list_issues` and only adds data of that page.
    let (_, detailed) = &functions[2];
    assert!(detailed.contains("list_issues(ctx, actor, query, page)"));
    assert!(!detailed.contains("Where::"));
    // The others read through `scoped`, which asks the access check (one repository) or the listing.
    for (name, body) in &functions[..2] {
        assert!(body.contains("scoped(ctx, actor, &query"), "{name}");
        assert!(!body.contains("Where::"), "{name} builds its own scope");
    }
    let start = source.find("async fn scoped").unwrap();
    let scoped = &source[start..source[start..].find("\n}\n").map_or(source.len(), |e| start + e)];
    assert!(scoped.contains(".authorize(") && scoped.contains("resolver.listing()"));
}

#[tokio::test]
async fn the_detailed_list_adds_labels_assignees_and_milestones_in_three_queries() {
    use crate::issues::{AssigneeChange, CreateLabel, CreateMilestone, LabelRef, MilestoneRef};
    use crate::users::UserRef;
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let bob_user = make_user(&f, "writer").await;
    collaborate(&f, repo.id, bob_user, Role::Write).await;
    let make = |name: &str| CreateLabel {
        repo: repo.id.into(),
        name: name.to_owned(),
        color: "#ff0000".into(),
        description: String::new(),
        exclusive: false,
    };
    issues::create_label(f.ctx(), &alice, make("bug")).await.unwrap();
    issues::create_label(f.ctx(), &alice, make("docs")).await.unwrap();
    let milestone = CreateMilestone {
        repo: repo.id.into(),
        title: "v1".into(),
        description: String::new(),
        due_at: None,
    };
    issues::create_milestone(f.ctx(), &alice, milestone)
        .await
        .unwrap();
    let mut numbers = Vec::new();
    for title in ["One", "Two", "Three"] {
        numbers.push(open(&f, &alice, repo.id, title, "").await);
    }
    let one = IssueRef::new(repo.id, numbers[0]);
    for name in ["bug", "docs"] {
        issues::add_issue_label(f.ctx(), &alice, one.clone(), LabelRef::Name(name.into()))
            .await
            .unwrap();
    }
    issues::set_issue_milestone(
        f.ctx(),
        &alice,
        one.clone(),
        Some(MilestoneRef::Title("v1".into())),
    )
    .await
    .unwrap();
    let change = AssigneeChange {
        issue: one,
        user: UserRef::Name("writer".into()),
    };
    issues::add_assignee(f.ctx(), &alice, change).await.unwrap();

    let query = in_repo(repo.id);
    let (page, queries) = count_queries(issues::list_issues_detailed(
        f.ctx(),
        &Actor::Anonymous,
        query.clone(),
        PageRequest::first(),
    ))
    .await;
    let page = page.unwrap();
    let (plain, plain_queries) = count_queries(issues::list_issues(
        f.ctx(),
        &Actor::Anonymous,
        query,
        PageRequest::first(),
    ))
    .await;
    assert_eq!(page.items.len(), plain.unwrap().items.len());
    assert_eq!(queries, plain_queries + 3);
    let detailed = page
        .items
        .iter()
        .find(|i| i.listed.issue.number == numbers[0])
        .unwrap();
    let names: Vec<_> = detailed.labels.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, ["bug", "docs"]);
    assert_eq!(detailed.assignees.len(), 1);
    assert_eq!(detailed.assignees[0].name, "writer");
    assert_eq!(detailed.milestone.as_deref(), Some("v1"));
    let bare = page
        .items
        .iter()
        .find(|i| i.listed.issue.number == numbers[1])
        .unwrap();
    assert!(bare.labels.is_empty() && bare.assignees.is_empty() && bare.milestone.is_none());
    // A repository the actor may not read stays hidden: the details are no way around the check.
    let secret = f.create(f.alice, "secret", Visibility::Private).await;
    open(&f, &alice, secret.id, "Hidden", "").await;
    let denied = issues::list_issues_detailed(
        f.ctx(),
        &Actor::Anonymous,
        in_repo(secret.id),
        PageRequest::first(),
    )
    .await;
    assert_eq!(denied.unwrap_err(), Error::NotFound);
}
