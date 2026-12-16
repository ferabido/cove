//! `users::commit_authors` (E07.20): addresses of commits to accounts, in one batch.

use super::repos::{Fixture, user};
use crate::mail;
use crate::users::{self, UserRef, commit_authors};
use crate::{Actor, Error};

fn emails(list: &[&str]) -> Vec<String> {
    list.iter().map(|e| (*e).to_owned()).collect()
}

#[tokio::test]
async fn verified_addresses_map_to_accounts_without_regard_to_case() {
    let f = Fixture::with_mail().await;
    let found = commit_authors(
        f.ctx(),
        &Actor::Anonymous,
        &emails(&[
            "Alice@Example.com",
            "bob@example.com",
            "nobody@example.com",
            "alice@example.com",
        ]),
    )
    .await
    .unwrap();
    let pairs: Vec<(&str, &str)> = found
        .iter()
        .map(|a| (a.email.as_str(), a.user.as_str()))
        .collect();
    assert_eq!(
        pairs,
        [("Alice@Example.com", "alice"), ("bob@example.com", "bob")]
    );
    assert!(
        commit_authors(f.ctx(), &Actor::Anonymous, &[])
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn unverified_addresses_and_disabled_accounts_are_not_mapped() {
    let f = Fixture::with_mail().await;
    // A second address added by the user is unverified until its link is followed.
    mail::add_email_address(
        f.ctx(),
        &user(f.alice, false),
        UserRef::Id(f.alice),
        "alice@work.example",
    )
    .await
    .unwrap();
    // An administrator adds one that counts as verified at once.
    mail::add_email_address(
        f.ctx(),
        &user(f.admin, true),
        UserRef::Id(f.alice),
        "alice@checked.example",
    )
    .await
    .unwrap();
    let found = commit_authors(
        f.ctx(),
        &Actor::Anonymous,
        &emails(&["alice@work.example", "alice@checked.example"]),
    )
    .await
    .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].email, "alice@checked.example");

    users::disable_user(f.ctx(), &Actor::System, UserRef::Id(f.bob))
        .await
        .unwrap();
    let found = commit_authors(f.ctx(), &Actor::Anonymous, &emails(&["bob@example.com"]))
        .await
        .unwrap();
    assert!(found.is_empty());
}

#[tokio::test]
async fn a_batch_has_a_limit() {
    let f = Fixture::new().await;
    let many: Vec<String> = (0..=users::MAX_AUTHOR_LOOKUP)
        .map(|n| format!("u{n}@example.com"))
        .collect();
    let err = commit_authors(f.ctx(), &Actor::Anonymous, &many)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Invalid { .. }));
}
