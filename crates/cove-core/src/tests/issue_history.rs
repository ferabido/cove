//! Deleting versions from the history of edited content (E10.20).

use super::repos::{Fixture, user};
use super::repos_access::{collaborate, make_user};
use crate::issues::{self, CreateComment, CreateIssue, EditComment, IssueRef, UpdateIssue};
use crate::repos::{Role, Visibility};
use crate::{Actor, CommentId, Error, PageRequest, codes};

async fn versions(f: &Fixture, at: &IssueRef, comment: Option<CommentId>) -> Vec<(i64, String)> {
    issues::list_content_versions(f.ctx(), &Actor::System, at.clone(), comment, PageRequest::first())
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|v| (v.id, v.body))
        .collect()
}

#[tokio::test]
async fn versions_are_deleted_by_the_author_or_an_admin_but_not_the_current_one() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let carol_id = make_user(&f, "carol").await;
    let dave_id = make_user(&f, "dave").await;
    let carol = user(carol_id, false);
    let dave = user(dave_id, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    collaborate(&f, repo.id, dave_id, Role::Write).await;
    let issue = issues::create_issue(
        f.ctx(),
        &bob,
        CreateIssue {
            repo: repo.id.into(),
            title: "T".into(),
            body: "v1".into(),
        },
    )
    .await
    .unwrap();
    let at = IssueRef::new(repo.id, issue.number);
    for body in ["v2", "v3"] {
        f.t.clock.advance(std::time::Duration::from_secs(1));
        issues::update_issue(
            f.ctx(),
            &bob,
            UpdateIssue {
                issue: at.clone(),
                title: None,
                body: Some(body.into()),
            },
        )
        .await
        .unwrap();
    }
    let all = versions(&f, &at, None).await;
    assert_eq!(
        all.iter().map(|v| v.1.as_str()).collect::<Vec<_>>(),
        ["v3", "v2", "v1"]
    );
    let (newest, middle, oldest) = (all[0].0, all[1].0, all[2].0);

    // A stranger, a writer who is not the author and anonymous visitors may not.
    assert_eq!(
        issues::delete_content_version(f.ctx(), &carol, at.clone(), None, middle).await,
        Err(Error::Forbidden)
    );
    assert_eq!(
        issues::delete_content_version(f.ctx(), &dave, at.clone(), None, middle).await,
        Err(Error::Forbidden)
    );
    assert_eq!(
        issues::delete_content_version(f.ctx(), &Actor::Anonymous, at.clone(), None, middle).await,
        Err(Error::Unauthenticated)
    );
    // The current text stays; a version of nothing is not found.
    assert_eq!(
        issues::delete_content_version(f.ctx(), &bob, at.clone(), None, newest).await,
        Err(Error::conflict(codes::CURRENT_VERSION))
    );
    assert_eq!(
        issues::delete_content_version(f.ctx(), &bob, at.clone(), None, 9999).await,
        Err(Error::NotFound)
    );
    // The author deletes one, the admin of the repository another.
    issues::delete_content_version(f.ctx(), &bob, at.clone(), None, middle)
        .await
        .unwrap();
    issues::delete_content_version(f.ctx(), &alice, at.clone(), None, oldest)
        .await
        .unwrap();
    assert_eq!(versions(&f, &at, None).await, [(newest, "v3".to_owned())]);
    let now = issues::get_issue(f.ctx(), &bob, at.clone()).await.unwrap();
    assert_eq!(now.body, "v3");

    // A version of the body is not reachable as a version of a comment, and the other way round.
    let c = issues::create_comment(
        f.ctx(),
        &carol,
        CreateComment {
            issue: at.clone(),
            body: "c1".into(),
        },
    )
    .await
    .unwrap();
    f.t.clock.advance(std::time::Duration::from_secs(1));
    issues::edit_comment(
        f.ctx(),
        &carol,
        EditComment {
            issue: at.clone(),
            comment: c.id,
            body: "c2".into(),
        },
    )
    .await
    .unwrap();
    let cv = versions(&f, &at, Some(c.id)).await;
    assert_eq!(cv.len(), 2);
    assert_eq!(
        issues::delete_content_version(f.ctx(), &alice, at.clone(), None, cv[1].0).await,
        Err(Error::NotFound)
    );
    // Bob wrote the issue, not the comment.
    assert_eq!(
        issues::delete_content_version(f.ctx(), &bob, at.clone(), Some(c.id), cv[1].0).await,
        Err(Error::Forbidden)
    );
    issues::delete_content_version(f.ctx(), &carol, at.clone(), Some(c.id), cv[1].0)
        .await
        .unwrap();
    assert_eq!(versions(&f, &at, Some(c.id)).await.len(), 1);
}
