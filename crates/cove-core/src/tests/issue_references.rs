//! References between issues (E10.7) and the full-text search of issues (E10.2, FTS5; that the bundled
//! SQLite has FTS5 is proven by the migration 0019 running in every fixture).

use cove_store::ids::RepoId;

use super::repos::{Fixture, user};
use super::repos_access::{collaborate, make_user};
use crate::issues::{
    self, CreateComment, CreateIssue, EditComment, IssueQuery, IssueRef, StateFilter, TimelineEvent,
    UpdateIssue,
};
use crate::repos::{Role, Visibility};
use crate::{Actor, PageRequest};

async fn open(f: &Fixture, actor: &Actor, repo: RepoId, title: &str, body: &str) -> i64 {
    let input = CreateIssue {
        repo: repo.into(),
        title: title.to_owned(),
        body: body.to_owned(),
    };
    issues::create_issue(f.ctx(), actor, input).await.unwrap().number
}

async fn say(
    f: &Fixture,
    actor: &Actor,
    repo: RepoId,
    number: i64,
    body: &str,
) -> cove_store::ids::CommentId {
    let input = CreateComment {
        issue: IssueRef::new(repo, number),
        body: body.to_owned(),
    };
    issues::create_comment(f.ctx(), actor, input).await.unwrap().id
}

/// The `ref:` entries of an issue's timeline as `owner/repo#number` (comment id when from a comment).
async fn refs(f: &Fixture, actor: &Actor, repo: RepoId, number: i64) -> Vec<String> {
    let page = issues::list_timeline(f.ctx(), actor, IssueRef::new(repo, number), PageRequest::first())
        .await
        .unwrap();
    page.items
        .into_iter()
        .filter_map(|entry| match entry.event {
            TimelineEvent::Referenced { source } => Some(format!(
                "{}/{}#{}{}",
                source.owner,
                source.repository,
                source.number,
                source.comment.map(|_| "c").unwrap_or("")
            )),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn references_are_recorded_edited_and_hidden_across_visibility() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let public = f.create(f.alice, "pub", Visibility::Public).await;
    let private = f.create(f.alice, "priv", Visibility::Private).await;
    let target = open(&f, &alice, public.id, "target", "").await; // pub#1
    let other = open(&f, &alice, public.id, "other", "").await; // pub#2
    let secret = open(&f, &alice, private.id, "secret", "").await; // priv#1

    // Long form from a private repository, short form in the same repository, code is ignored,
    // the same target twice and the issue itself count once or not at all.
    let source = open(
        &f,
        &alice,
        private.id,
        "source",
        "see alice/pub#1 and alice/pub#1, #1, `alice/pub#2` and #2",
    )
    .await; // priv#2
    assert_eq!(source, 2);
    assert_eq!(refs(&f, &alice, public.id, target).await, ["alice/priv#2"]);
    assert_eq!(refs(&f, &alice, private.id, secret).await, ["alice/priv#2"]);
    assert_eq!(refs(&f, &alice, public.id, other).await, Vec::<String>::new());

    // Bob cannot read priv: the reference is not there for him (nor for anonymous visitors).
    assert_eq!(refs(&f, &bob, public.id, target).await, Vec::<String>::new());
    assert_eq!(
        refs(&f, &Actor::Anonymous, public.id, target).await,
        Vec::<String>::new()
    );
    collaborate(&f, private.id, f.bob, Role::Read).await;
    assert_eq!(refs(&f, &bob, public.id, target).await, ["alice/priv#2"]);

    // A mention of what the author may not read neither links nor reveals anything.
    let carol = make_user(&f, "carol").await;
    let carol_actor = user(carol, false);
    let note = open(&f, &carol_actor, public.id, "note", "about alice/priv#1").await;
    assert_eq!(refs(&f, &alice, private.id, secret).await, ["alice/priv#2"]);
    say(
        &f,
        &carol_actor,
        public.id,
        note,
        "and again alice/priv#1 and alice/nothing#1",
    )
    .await;
    assert_eq!(refs(&f, &alice, private.id, secret).await, ["alice/priv#2"]);

    // Comments are sources of their own; an edit adds what is new and removes what is gone.
    let c1 = say(&f, &alice, public.id, other, "relates to #1").await;
    assert_eq!(
        refs(&f, &alice, public.id, target).await,
        ["alice/priv#2", "alice/pub#2c"]
    );
    let edit = |text: &str| EditComment {
        issue: IssueRef::new(public.id, other),
        comment: c1,
        body: text.to_owned(),
    };
    issues::edit_comment(f.ctx(), &alice, edit("relates to #1 and still #1 (more)"))
        .await
        .unwrap();
    assert_eq!(
        refs(&f, &alice, public.id, target).await,
        ["alice/priv#2", "alice/pub#2c"]
    );
    issues::edit_comment(f.ctx(), &alice, edit("nothing now"))
        .await
        .unwrap();
    assert_eq!(refs(&f, &alice, public.id, target).await, ["alice/priv#2"]);
    issues::edit_comment(f.ctx(), &alice, edit("back to #1"))
        .await
        .unwrap();
    assert_eq!(refs(&f, &alice, public.id, target).await.len(), 2);
    // Deleting the comment takes its entry along.
    issues::delete_comment(f.ctx(), &alice, IssueRef::new(public.id, other), c1)
        .await
        .unwrap();
    assert_eq!(refs(&f, &alice, public.id, target).await, ["alice/priv#2"]);

    // Editing the body of the source: drop #1 of the private repo's mention of pub#1 and keep another.
    let update = |body: &str| UpdateIssue {
        issue: IssueRef::new(private.id, source),
        title: None,
        body: Some(body.to_owned()),
    };
    issues::update_issue(f.ctx(), &alice, update("only alice/pub#2"))
        .await
        .unwrap();
    assert_eq!(refs(&f, &alice, public.id, target).await, Vec::<String>::new());
    assert_eq!(refs(&f, &alice, public.id, other).await, ["alice/priv#2"]);
    assert_eq!(refs(&f, &alice, private.id, secret).await, Vec::<String>::new());
}

#[tokio::test]
async fn full_text_search_covers_titles_bodies_and_comments() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let a = open(&f, &alice, repo.id, "Rendering glitch", "flicker on resize").await;
    let b = open(&f, &alice, repo.id, "Slow startup", "profile attached").await;
    let query = |text: &str| IssueQuery {
        repo: Some(repo.id.into()),
        text: Some(text.to_owned()),
        state: StateFilter::All,
        ..Default::default()
    };
    let found = |text: &'static str| {
        let (f, alice, q) = (&f, &alice, query(text));
        async move {
            let mut numbers: Vec<i64> = issues::list_issues(f.ctx(), alice, q, PageRequest::first())
                .await
                .unwrap()
                .items
                .into_iter()
                .map(|i| i.issue.number)
                .collect();
            numbers.sort_unstable();
            numbers
        }
    };
    assert_eq!(found("xylophone").await, Vec::<i64>::new());
    // A word that only a comment has.
    let comment = say(&f, &alice, repo.id, b, "reproduced with the Xylophone driver").await;
    assert_eq!(found("xylo").await, [b]);
    assert_eq!(found("xylophone driver").await, [b]);
    // Edited and deleted comments follow.
    let edit = EditComment {
        issue: IssueRef::new(repo.id, b),
        comment,
        body: "reproduced with the marimba driver".into(),
    };
    issues::edit_comment(f.ctx(), &alice, edit).await.unwrap();
    assert_eq!(found("xylophone").await, Vec::<i64>::new());
    assert_eq!(found("marimba").await, [b]);
    issues::delete_comment(f.ctx(), &alice, IssueRef::new(repo.id, b), comment)
        .await
        .unwrap();
    assert_eq!(found("marimba").await, Vec::<i64>::new());
    // Edited titles and bodies follow too.
    issues::update_issue(
        f.ctx(),
        &alice,
        UpdateIssue {
            issue: IssueRef::new(repo.id, a),
            title: Some("Vulkan glitch".into()),
            body: Some("tearing on resize".into()),
        },
    )
    .await
    .unwrap();
    assert_eq!(found("rendering").await, Vec::<i64>::new());
    assert_eq!(found("vulk").await, [a]);
    assert_eq!(found("tearing resize").await, [a]);
    assert_eq!(found("flicker").await, Vec::<i64>::new());
}
