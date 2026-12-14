//! Reactions, pins, locks, due dates and organization labels of issues (E10.15, E10.16, E10.21).

use super::repos::{Fixture, user};
use super::repos_access::{collaborate, make_user};
use crate::issues::{self, CreateComment, CreateIssue, IssueRef, Reaction, ReactionTarget, TimelineEvent};
use crate::repos::{Role, Visibility};
use crate::{Actor, Error, PageRequest, RepoId, codes};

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
