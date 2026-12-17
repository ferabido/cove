//! Code owners (E11.29): the file, its patterns and their precedence, review requests and the protection
//! rule.

use super::pulls::{World, commit_to, put};
use super::repos::user;
use super::repos_access::{collaborate, make_user};
use crate::actor::Actor;
use crate::issues::IssueRef;
use crate::protection::{self, CreateProtectionRule, RuleKind};
use crate::pulls::{self, GroupState, MergeBlocker, ReviewVerdict, SubmitReview};
use crate::repos::Role;
use crate::{Error, UserId};

async fn writer(w: &World, name: &str) -> (Actor, UserId) {
    let id = if name == "bob" {
        w.f.bob
    } else {
        make_user(&w.f, name).await
    };
    collaborate(&w.f, w.repo_id, id, Role::Write).await;
    (user(id, false), id)
}

async fn owners_file(w: &World, path: &str, text: &str) {
    commit_to(
        w.ctx(),
        &w.alice,
        &w.repo,
        "main",
        None,
        vec![put(path, text)],
        "Code owners",
    )
    .await;
}

/// A branch with a Rust file and a document, and a pull request for it.
async fn open_change(w: &World) -> i64 {
    commit_to(
        w.ctx(),
        &w.alice,
        &w.repo,
        "feature",
        Some("main"),
        vec![put("src/lib.rs", "pub fn f() {}\n"), put("docs/a.md", "# a\n")],
        "Change",
    )
    .await;
    w.open("feature").await.issue.number
}

async fn approve(w: &World, who: &Actor, number: i64) {
    pulls::submit_review(
        w.ctx(),
        who,
        SubmitReview {
            pull: IssueRef::new(w.repo.clone(), number),
            review: None,
            verdict: ReviewVerdict::Approve,
            body: "ok".into(),
        },
    )
    .await
    .unwrap();
}

const FILE: &str = "# Owners\n\
src/.*\\.rs   @bob\n\
docs/.*       @carol @alice   # the author is no help\n\
!docs/.*      @bob @someone-else\n\
.*\\.md       carol@example.com\n\
broken(       @bob\n\
lonely\n";

#[test]
fn parsing_reads_patterns_negation_owners_and_reports_what_it_skips() {
    let parsed = pulls::codeowners_parse(FILE);
    let rules: Vec<_> = parsed
        .rules
        .iter()
        .map(|r| (r.line, r.pattern.as_str(), r.negative, r.users.clone()))
        .collect();
    assert_eq!(
        rules,
        vec![
            (2, "src/.*\\.rs", false, vec!["bob".to_owned()]),
            (3, "docs/.*", false, vec!["carol".to_owned(), "alice".to_owned()]),
            (
                4,
                "docs/.*",
                true,
                vec!["bob".to_owned(), "someone-else".to_owned()]
            ),
            (5, ".*\\.md", false, Vec::new()),
        ],
        "an e-mail address is no owner; a comment ends the line"
    );
    let problems: Vec<_> = parsed.problems.iter().map(|p| (p.line, p.code)).collect();
    assert_eq!(problems, vec![(6, "invalid_pattern"), (7, "no_owner")]);
    // The pattern covers the whole path, a negated one the paths it does not match.
    assert!(parsed.rules[0].applies("src/lib.rs"));
    assert!(!parsed.rules[0].applies("src/lib.rs.orig"));
    assert!(!parsed.rules[0].applies("x/src/lib.rs"));
    assert!(parsed.rules[2].applies("src/lib.rs"));
    assert!(!parsed.rules[2].applies("docs/a.md"));
    // Teams, in any case.
    let teams = pulls::codeowners_parse("docs/.* @Acme/Docs @acme/docs @dave\n");
    assert_eq!(teams.rules[0].teams, vec!["acme/docs".to_owned()]);
    assert_eq!(teams.rules[0].users, vec!["dave".to_owned()]);
}

#[tokio::test]
async fn every_rule_that_applies_adds_its_owners_and_the_base_branch_decides() {
    let w = World::new().await;
    writer(&w, "bob").await;
    writer(&w, "carol").await;
    owners_file(&w, "CODEOWNERS", FILE).await;
    let number = open_change(&w).await;

    let found = pulls::get_code_owners(w.ctx(), &w.alice, IssueRef::new(w.repo.clone(), number))
        .await
        .unwrap();
    assert_eq!(found.file.as_deref(), Some("CODEOWNERS"));
    let lines: Vec<_> = found.groups.iter().map(|g| (g.line, g.file_count)).collect();
    // Rule 2 and rule 4 (a negation) both cover src/lib.rs; rule 3 covers docs/a.md; rule 5 has no owner but
    // still is a group.
    assert_eq!(lines, vec![(2, 1), (3, 1), (4, 1), (5, 1)]);
    assert_eq!(found.groups[0].files, vec!["src/lib.rs".to_owned()]);
    assert_eq!(found.files_total, 2);
    assert_eq!(found.files_covered, 2);
    assert_eq!(found.problems.len(), 2);

    // A change of the file on the head branch does not count: the base branch's file is used.
    commit_to(
        w.ctx(),
        &w.alice,
        &w.repo,
        "feature",
        None,
        vec![put("CODEOWNERS", ".* @alice\n")],
        "Own everything",
    )
    .await;
    let again = pulls::get_code_owners(w.ctx(), &w.alice, IssueRef::new(w.repo.clone(), number))
        .await
        .unwrap();
    assert_eq!(again.groups.len(), 4);
}

#[tokio::test]
async fn the_first_location_wins_and_no_file_means_no_owners() {
    let w = World::new().await;
    writer(&w, "bob").await;
    owners_file(&w, ".gitea/CODEOWNERS", ".* @bob\n").await;
    owners_file(&w, "docs/CODEOWNERS", "docs/.* @alice\n").await;
    let number = open_change(&w).await;
    let found = pulls::get_code_owners(w.ctx(), &w.alice, IssueRef::new(w.repo.clone(), number))
        .await
        .unwrap();
    assert_eq!(found.file.as_deref(), Some("docs/CODEOWNERS"));
    assert_eq!(found.groups.len(), 1);

    let w2 = World::new().await;
    commit_to(
        w2.ctx(),
        &w2.alice,
        &w2.repo,
        "feature",
        Some("main"),
        vec![put("x.txt", "x\n")],
        "X",
    )
    .await;
    let n = w2.open("feature").await.issue.number;
    let none = pulls::get_code_owners(w2.ctx(), &w2.alice, IssueRef::new(w2.repo.clone(), n))
        .await
        .unwrap();
    assert!(none.file.is_none() && none.groups.is_empty());
}

#[tokio::test]
async fn owners_are_asked_to_review_when_the_pull_request_opens_and_when_it_grows() {
    let w = World::new().await;
    writer(&w, "bob").await;
    writer(&w, "carol").await;
    owners_file(
        &w,
        "CODEOWNERS",
        "src/.*\\.rs @bob\ndocs/.* @carol @alice\nlater/.* @carol\n",
    )
    .await;
    let number = open_change(&w).await;
    let reference = IssueRef::new(w.repo.clone(), number);
    let asked = |list: Vec<pulls::ReviewRequestView>| -> Vec<String> {
        let mut names: Vec<String> = list.into_iter().filter_map(|r| r.user.map(|u| u.name)).collect();
        names.sort();
        names
    };
    let requests = pulls::list_review_requests(w.ctx(), &w.alice, reference.clone())
        .await
        .unwrap();
    assert_eq!(asked(requests), vec!["bob", "carol"], "not the author");

    // Asking again changes nothing.
    let more = pulls::request_code_owner_reviews(w.ctx(), &w.alice, reference.clone())
        .await
        .unwrap();
    assert!(more.users.is_empty() && more.teams.is_empty(), "{more:?}");

    // A push that touches more files asks the owners of those too (carol is asked already).
    w.push("feature", "later/x.txt", "x\n", "Later").await;
    let requests = pulls::list_review_requests(w.ctx(), &w.alice, reference)
        .await
        .unwrap();
    assert_eq!(asked(requests), vec!["bob", "carol"]);
}

#[tokio::test]
async fn the_protection_rule_needs_one_approval_per_group_from_its_owners() {
    let w = World::new().await;
    let (bob, _) = writer(&w, "bob").await;
    let (carol, _) = writer(&w, "carol").await;
    let (dave, _) = writer(&w, "dave").await;
    owners_file(&w, "CODEOWNERS", "src/.*\\.rs @bob\ndocs/.* @carol\n").await;
    let mut rule = CreateProtectionRule::new(w.repo.clone(), RuleKind::Branch, "main");
    rule.require_code_owner_reviews = true;
    protection::create_protection_rule(w.ctx(), &w.alice, rule)
        .await
        .unwrap();
    let number = open_change(&w).await;
    assert_eq!(
        w.get(number).await.blockers,
        vec![MergeBlocker::CodeOwnerReviewRequired {
            groups: 2,
            owners: vec!["bob".to_owned(), "carol".to_owned()],
        }]
    );

    // Someone who is no owner does not help.
    approve(&w, &dave, number).await;
    assert_eq!(w.get(number).await.blockers.len(), 1);
    approve(&w, &bob, number).await;
    assert_eq!(
        w.get(number).await.blockers,
        vec![MergeBlocker::CodeOwnerReviewRequired {
            groups: 1,
            owners: vec!["carol".to_owned()],
        }]
    );
    let merge = pulls::merge_pull_request(
        w.ctx(),
        &w.alice,
        pulls::MergePullRequest {
            pull: IssueRef::new(w.repo.clone(), number),
            style: None,
            title: None,
            message: None,
            delete_branch: false,
            expected_head: None,
            expected_base: None,
            override_protection: false,
        },
    )
    .await;
    assert_eq!(
        merge.unwrap_err(),
        Error::conflict(protection::codes::CODE_OWNER_REVIEW_REQUIRED)
    );
    approve(&w, &carol, number).await;
    assert!(w.get(number).await.blockers.is_empty());

    // The state of the groups says who answered.
    let found = pulls::get_code_owners(w.ctx(), &w.alice, IssueRef::new(w.repo.clone(), number))
        .await
        .unwrap();
    assert_eq!(
        found.groups.iter().map(|g| g.state.clone()).collect::<Vec<_>>(),
        vec![
            GroupState::Approved { by: "bob".into() },
            GroupState::Approved { by: "carol".into() }
        ]
    );
}

#[tokio::test]
async fn a_group_the_author_owns_alone_needs_nothing() {
    let w = World::new().await;
    owners_file(&w, "CODEOWNERS", "docs/.* @alice\n").await;
    let mut rule = CreateProtectionRule::new(w.repo.clone(), RuleKind::Branch, "main");
    rule.require_code_owner_reviews = true;
    protection::create_protection_rule(w.ctx(), &w.alice, rule)
        .await
        .unwrap();
    let number = open_change(&w).await;
    let found = pulls::get_code_owners(w.ctx(), &w.alice, IssueRef::new(w.repo.clone(), number))
        .await
        .unwrap();
    assert_eq!(found.groups[0].state, GroupState::Exempt);
    assert!(w.get(number).await.blockers.is_empty());
}

#[tokio::test]
async fn only_branch_rules_can_require_code_owners() {
    let w = World::new().await;
    let mut rule = CreateProtectionRule::new(w.repo.clone(), RuleKind::Tag, "v*");
    rule.require_code_owner_reviews = true;
    assert!(
        protection::create_protection_rule(w.ctx(), &w.alice, rule)
            .await
            .is_err()
    );
}
