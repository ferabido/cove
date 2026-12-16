//! Protected branches and tags (E11.16 to E11.19): the rules, direct changes by the services, merges with
//! approvals and status checks, the administrator override.

use super::pulls::{World, put};
use super::repos::user;
use super::repos_access::{collaborate, make_user};
use crate::actor::Actor;
use crate::code_write::{self, CommitFiles, CommitOutcome, CreateBranch, CreateTag, DeleteBranch, DeleteTag};
use crate::issues::{IssueRef, TimelineEvent};
use crate::protection::{
    self, AllowList, AllowRole, CreateProtectionRule, ListProtectionRules, ProtectionRule, PushAction,
    RuleKind, UpdateProtectionRule, codes as pc,
};
use crate::pulls::{self, MergeBlocker, MergeOutcome, MergePullRequest, ReviewVerdict, SubmitReview};
use crate::repos::Role;
use crate::statuses::{self, CommitState, CreateCommitStatus};
use crate::{Error, PageRequest, UserId, codes};

fn conflict(code: &'static str) -> Error {
    Error::conflict(code)
}

async fn rule(
    w: &World,
    kind: RuleKind,
    pattern: &str,
    set: impl FnOnce(&mut CreateProtectionRule),
) -> ProtectionRule {
    let mut input = CreateProtectionRule::new(w.repo.clone(), kind, pattern);
    set(&mut input);
    protection::create_protection_rule(w.ctx(), &w.alice, input)
        .await
        .unwrap()
}

async fn try_commit(
    w: &World,
    who: &Actor,
    branch: &str,
    create_from: Option<&str>,
    file: &str,
) -> Result<CommitOutcome, Error> {
    code_write::commit_files(
        w.ctx(),
        who,
        CommitFiles {
            repo: w.repo.clone(),
            branch: branch.into(),
            create_branch: create_from.is_some(),
            start: create_from.map(str::to_owned),
            expected_tip: None,
            files: vec![put(file, "x\n")],
            message: format!("Add {file}"),
            signoff: false,
            allow_empty: false,
        },
    )
    .await
}

async fn bob(w: &World, role: Role) -> (Actor, UserId) {
    let id = w.f.bob;
    collaborate(&w.f, w.repo_id, id, role).await;
    (user(id, false), id)
}

fn merge_input(w: &World, number: i64) -> MergePullRequest {
    MergePullRequest {
        pull: IssueRef::new(w.repo.clone(), number),
        style: None,
        title: None,
        message: None,
        delete_branch: false,
        expected_head: None,
        expected_base: None,
        override_protection: false,
    }
}

async fn status(w: &World, who: &Actor, sha: &str, context: &str, state: CommitState) {
    statuses::create_commit_status(
        w.ctx(),
        who,
        CreateCommitStatus {
            repo: w.repo.clone(),
            revision: sha.to_owned(),
            context: Some(context.to_owned()),
            state,
            target_url: None,
            description: None,
        },
    )
    .await
    .unwrap();
}

async fn review(w: &World, who: &Actor, number: i64, verdict: ReviewVerdict) {
    pulls::submit_review(
        w.ctx(),
        who,
        SubmitReview {
            pull: IssueRef::new(w.repo.clone(), number),
            review: None,
            verdict,
            body: "see comments".into(),
        },
    )
    .await
    .unwrap();
}

async fn blockers(w: &World, who: &Actor, number: i64) -> Vec<MergeBlocker> {
    pulls::get_pull_request(w.ctx(), who, IssueRef::new(w.repo.clone(), number))
        .await
        .unwrap()
        .blockers
}

// ---------------------------------------------------------------------------------------------------
// The rules

#[tokio::test]
async fn rules_are_managed_by_admins_and_validated() {
    let w = World::new().await;
    let (bob, _) = bob(&w, Role::Write).await;
    let created = rule(&w, RuleKind::Branch, "main", |r| r.restrict_push = true).await;
    assert!(created.restrict_push && created.block_on_changes_requested && !created.allow_force_push);

    // A writer cannot manage them or read them; a stranger sees nothing.
    let denied = protection::create_protection_rule(
        w.ctx(),
        &bob,
        CreateProtectionRule::new(w.repo.clone(), RuleKind::Branch, "dev"),
    )
    .await
    .unwrap_err();
    assert_eq!(denied, Error::Forbidden);
    let listing = protection::list_protection_rules(
        w.ctx(),
        &bob,
        ListProtectionRules {
            repo: w.repo.clone(),
            kind: None,
            page: PageRequest::first(),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(listing, Error::Forbidden);

    // Validation and uniqueness.
    let mut bad = CreateProtectionRule::new(w.repo.clone(), RuleKind::Branch, " ");
    bad.required_approvals = 99;
    bad.push_allow.users.push("nobody".into());
    match protection::create_protection_rule(w.ctx(), &w.alice, bad)
        .await
        .unwrap_err()
    {
        Error::Invalid { fields } => {
            let names: Vec<_> = fields.iter().map(|f| f.field.as_ref()).collect();
            assert!(
                names.contains(&"pattern") && names.contains(&"required_approvals"),
                "{names:?}"
            );
        }
        other => panic!("{other:?}"),
    }
    let mut unknown = CreateProtectionRule::new(w.repo.clone(), RuleKind::Branch, "dev");
    unknown.push_allow.users.push("nobody".into());
    assert!(matches!(
        protection::create_protection_rule(w.ctx(), &w.alice, unknown)
            .await
            .unwrap_err(),
        Error::Invalid { .. }
    ));
    let twice = CreateProtectionRule::new(w.repo.clone(), RuleKind::Branch, "main");
    assert_eq!(
        protection::create_protection_rule(w.ctx(), &w.alice, twice)
            .await
            .unwrap_err(),
        conflict(pc::RULE_EXISTS)
    );
    let mut tag = CreateProtectionRule::new(w.repo.clone(), RuleKind::Tag, "v*");
    tag.require_pull_request = true;
    assert!(matches!(
        protection::create_protection_rule(w.ctx(), &w.alice, tag)
            .await
            .unwrap_err(),
        Error::Invalid { .. }
    ));
    // The same pattern may exist for a tag.
    rule(&w, RuleKind::Tag, "main", |_| {}).await;

    // Update and delete.
    let mut change = UpdateProtectionRule {
        repo: Some(w.repo.clone()),
        rule: Some(created.id),
        ..UpdateProtectionRule::default()
    };
    change.required_approvals = Some(2);
    change.push_allow = Some(AllowList {
        users: vec!["bob".into()],
        ..AllowList::default()
    });
    let updated = protection::update_protection_rule(w.ctx(), &w.alice, change)
        .await
        .unwrap();
    assert_eq!(updated.required_approvals, 2);
    assert!(updated.restrict_push, "what is not given stays");
    assert_eq!(updated.push_allow.users[0].name, "bob");
    let page = protection::list_protection_rules(
        w.ctx(),
        &w.alice,
        ListProtectionRules {
            repo: w.repo.clone(),
            kind: Some(RuleKind::Branch),
            page: PageRequest::first(),
        },
    )
    .await
    .unwrap();
    assert_eq!(page.items.len(), 1);
    protection::delete_protection_rule(w.ctx(), &w.alice, w.repo.clone(), created.id)
        .await
        .unwrap();
    assert_eq!(
        protection::get_protection_rule(w.ctx(), &w.alice, w.repo.clone(), created.id)
            .await
            .unwrap_err(),
        Error::NotFound
    );
}

#[tokio::test]
async fn the_most_specific_rule_governs() {
    let w = World::new().await;
    let (bob, _) = bob(&w, Role::Write).await;
    rule(&w, RuleKind::Branch, "release/**", |r| r.restrict_push = true).await;
    rule(&w, RuleKind::Branch, "release/*", |r| r.allow_deletion = true).await;
    rule(&w, RuleKind::Branch, "release/1.0", |_| {}).await;
    let explain = |name: &'static str, action| {
        let (ctx, repo, actor) = (w.ctx(), w.repo.clone(), bob.clone());
        async move {
            protection::explain_ref_change(ctx, &actor, repo, &format!("refs/heads/{name}"), action)
                .await
                .unwrap()
        }
    };
    // The exact rule has nothing restricted: bob may push, not delete.
    let e = explain("release/1.0", PushAction::Update).await;
    assert!(e.protected && e.allowed);
    assert_eq!(
        explain("release/1.0", PushAction::Delete)
            .await
            .refusal
            .unwrap()
            .code,
        pc::DELETION_BLOCKED
    );
    // `release/*` beats `release/**`: deletion allowed, no push restriction.
    assert!(explain("release/2.0", PushAction::Delete).await.allowed);
    // Only `release/**` matches deeper names.
    assert_eq!(
        explain("release/2/rc", PushAction::Update)
            .await
            .refusal
            .unwrap()
            .code,
        pc::PUSH_RESTRICTED
    );
    assert!(!explain("feature", PushAction::Update).await.protected);
}

// ---------------------------------------------------------------------------------------------------
// Direct changes

#[tokio::test]
async fn pushes_to_a_restricted_branch_need_the_list_and_admins_are_exempt_unless_enforced() {
    let w = World::new().await;
    let (bob, _) = bob(&w, Role::Write).await;
    let carol = make_user(&w.f, "carol").await;
    collaborate(&w.f, w.repo_id, carol, Role::Write).await;
    let carol = user(carol, false);
    let r = rule(&w, RuleKind::Branch, "main", |r| {
        r.restrict_push = true;
        r.push_allow.users.push("carol".into());
    })
    .await;

    assert_eq!(
        try_commit(&w, &bob, "main", None, "b.txt").await.unwrap_err(),
        conflict(pc::PUSH_RESTRICTED)
    );
    try_commit(&w, &carol, "main", None, "c.txt").await.unwrap();
    // The owner is an administrator: exempt.
    try_commit(&w, &w.alice, "main", None, "a2.txt").await.unwrap();
    // Not protected: other branches.
    try_commit(&w, &bob, "topic", Some("main"), "t.txt")
        .await
        .unwrap();

    // A role entry for everyone who writes.
    let mut open = UpdateProtectionRule {
        repo: Some(w.repo.clone()),
        rule: Some(r.id),
        ..UpdateProtectionRule::default()
    };
    open.push_allow = Some(AllowList {
        roles: vec![AllowRole::Write],
        ..AllowList::default()
    });
    protection::update_protection_rule(w.ctx(), &w.alice, open)
        .await
        .unwrap();
    try_commit(&w, &bob, "main", None, "b.txt").await.unwrap();

    // Enforced for administrators: the owner is bound by the list too.
    let mut enforce = UpdateProtectionRule {
        repo: Some(w.repo.clone()),
        rule: Some(r.id),
        ..UpdateProtectionRule::default()
    };
    enforce.enforce_admins = Some(true);
    enforce.push_allow = Some(AllowList {
        users: vec!["carol".into()],
        ..AllowList::default()
    });
    protection::update_protection_rule(w.ctx(), &w.alice, enforce)
        .await
        .unwrap();
    assert_eq!(
        try_commit(&w, &w.alice, "main", None, "a3.txt")
            .await
            .unwrap_err(),
        conflict(pc::PUSH_RESTRICTED)
    );
    // `System` is never bound.
    try_commit(&w, &Actor::System, "main", None, "s.txt")
        .await
        .unwrap();
}

#[tokio::test]
async fn a_pull_request_requirement_names_itself_and_deletion_and_force_are_blocked() {
    let w = World::new().await;
    let (bob, _) = bob(&w, Role::Write).await;
    w.branch("feature", "f.txt", "f\n", "Feature").await;
    rule(&w, RuleKind::Branch, "main", |r| r.require_pull_request = true).await;
    rule(&w, RuleKind::Branch, "feature", |_| {}).await;

    assert_eq!(
        try_commit(&w, &bob, "main", None, "b.txt").await.unwrap_err(),
        conflict(pc::PULL_REQUEST_REQUIRED)
    );
    // Deleting: refused by every rule that does not allow it, also for the list.
    let delete = code_write::delete_branch(
        w.ctx(),
        &bob,
        DeleteBranch {
            repo: w.repo.clone(),
            name: "feature".into(),
            expected_tip: None,
        },
    )
    .await;
    assert_eq!(delete.unwrap_err(), conflict(pc::DELETION_BLOCKED));
    // A force push is not something a service does; the check says so.
    assert_eq!(
        protection::check_ref_change(
            w.ctx(),
            &bob,
            w.repo_id,
            "refs/heads/feature",
            PushAction::ForceUpdate
        )
        .await
        .unwrap_err(),
        conflict(pc::FORCE_PUSH_BLOCKED)
    );
    // Creating a branch under a rule that requires pull requests is a direct change too.
    rule(&w, RuleKind::Branch, "locked/*", |r| r.restrict_push = true).await;
    let create = code_write::create_branch(
        w.ctx(),
        &bob,
        CreateBranch {
            repo: w.repo.clone(),
            name: "locked/x".into(),
            start: None,
        },
    )
    .await;
    assert_eq!(create.unwrap_err(), conflict(pc::PUSH_RESTRICTED));
}

#[tokio::test]
async fn protected_tags_can_be_created_and_moved_only_by_their_list_and_admins() {
    let w = World::new().await;
    let (bob, _) = bob(&w, Role::Write).await;
    let create = |who: Actor, name: &'static str| {
        let (ctx, repo) = (w.ctx(), w.repo.clone());
        async move {
            code_write::create_tag(
                ctx,
                &who,
                CreateTag {
                    repo,
                    name: name.into(),
                    target: None,
                    message: None,
                },
            )
            .await
        }
    };
    create(bob.clone(), "v0").await.unwrap();
    rule(&w, RuleKind::Tag, "v*", |_| {}).await;
    assert_eq!(
        create(bob.clone(), "v1").await.unwrap_err(),
        conflict(pc::PROTECTED_TAG)
    );
    create(bob.clone(), "nightly").await.unwrap();
    create(w.alice.clone(), "v1").await.unwrap();
    // Deleting a protected tag is refused as well.
    let delete = code_write::delete_tag(
        w.ctx(),
        &bob,
        DeleteTag {
            repo: w.repo.clone(),
            name: "v0".into(),
            expected: None,
        },
    )
    .await;
    assert_eq!(delete.unwrap_err(), conflict(pc::PROTECTED_TAG));
    // The list opens it.
    let list = protection::list_protection_rules(
        w.ctx(),
        &w.alice,
        ListProtectionRules {
            repo: w.repo.clone(),
            kind: Some(RuleKind::Tag),
            page: PageRequest::first(),
        },
    )
    .await
    .unwrap();
    let id = list.items[0].id;
    let mut open = UpdateProtectionRule {
        repo: Some(w.repo.clone()),
        rule: Some(id),
        ..UpdateProtectionRule::default()
    };
    open.push_allow = Some(AllowList {
        users: vec!["bob".into()],
        ..AllowList::default()
    });
    protection::update_protection_rule(w.ctx(), &w.alice, open)
        .await
        .unwrap();
    create(bob, "v2").await.unwrap();
}

// ---------------------------------------------------------------------------------------------------
// Merging

struct Mergeable {
    w: World,
    bob: Actor,
    number: i64,
}

async fn mergeable() -> Mergeable {
    let w = World::new().await;
    let (bob, _) = bob(&w, Role::Write).await;
    w.branch("feature", "f.txt", "f\n", "Feature").await;
    let number = w.open("feature").await.issue.number;
    Mergeable { w, bob, number }
}

#[tokio::test]
async fn required_approvals_count_reviewers_who_may_write_and_stale_ones_only_when_asked() {
    let m = mergeable().await;
    let w = &m.w;
    let r = rule(w, RuleKind::Branch, "main", |r| {
        r.required_approvals = 1;
        r.dismiss_stale_approvals = true;
    })
    .await;
    assert_eq!(
        blockers(w, &w.alice, m.number).await,
        vec![MergeBlocker::ApprovalsRequired { have: 0, need: 1 }]
    );
    assert_eq!(
        pulls::merge_pull_request(w.ctx(), &w.alice, merge_input(w, m.number))
            .await
            .unwrap_err(),
        conflict(pc::APPROVALS_REQUIRED)
    );
    // A read-only collaborator's approval does not count.
    let dave = make_user(&w.f, "dave").await;
    collaborate(&w.f, w.repo_id, dave, Role::Read).await;
    review(w, &user(dave, false), m.number, ReviewVerdict::Approve).await;
    assert_eq!(blockers(w, &w.alice, m.number).await.len(), 1);
    // A writer's does.
    review(w, &m.bob, m.number, ReviewVerdict::Approve).await;
    assert!(blockers(w, &w.alice, m.number).await.is_empty());

    // A push makes it stale: with the rule's flag it stops counting.
    w.push("feature", "g.txt", "g\n", "More").await;
    assert_eq!(
        blockers(w, &w.alice, m.number).await,
        vec![MergeBlocker::ApprovalsRequired { have: 0, need: 1 }]
    );
    let mut lenient = UpdateProtectionRule {
        repo: Some(w.repo.clone()),
        rule: Some(r.id),
        ..UpdateProtectionRule::default()
    };
    lenient.dismiss_stale_approvals = Some(false);
    protection::update_protection_rule(w.ctx(), &w.alice, lenient)
        .await
        .unwrap();
    assert!(blockers(w, &w.alice, m.number).await.is_empty());
}

#[tokio::test]
async fn a_change_request_blocks_until_it_is_dismissed_or_the_rule_stops_caring() {
    let m = mergeable().await;
    let w = &m.w;
    let r = rule(w, RuleKind::Branch, "main", |_| {}).await;
    assert!(blockers(w, &w.alice, m.number).await.is_empty());
    review(w, &m.bob, m.number, ReviewVerdict::RequestChanges).await;
    assert_eq!(
        blockers(w, &w.alice, m.number).await,
        vec![MergeBlocker::ChangesRequested { count: 1 }]
    );
    assert_eq!(
        pulls::merge_pull_request(w.ctx(), &w.alice, merge_input(w, m.number))
            .await
            .unwrap_err(),
        conflict(pc::CHANGES_REQUESTED)
    );
    let mut off = UpdateProtectionRule {
        repo: Some(w.repo.clone()),
        rule: Some(r.id),
        ..UpdateProtectionRule::default()
    };
    off.block_on_changes_requested = Some(false);
    protection::update_protection_rule(w.ctx(), &w.alice, off)
        .await
        .unwrap();
    assert!(blockers(w, &w.alice, m.number).await.is_empty());
}

#[tokio::test]
async fn only_the_merge_list_merges_and_admins_are_exempt() {
    let m = mergeable().await;
    let w = &m.w;
    let carol = make_user(&w.f, "carol").await;
    rule(w, RuleKind::Branch, "main", |r| {
        r.restrict_merge = true;
        r.merge_allow.users.push("carol".into());
    })
    .await;
    collaborate(&w.f, w.repo_id, carol, Role::Write).await;
    assert_eq!(
        pulls::merge_pull_request(w.ctx(), &m.bob, merge_input(w, m.number))
            .await
            .unwrap_err(),
        conflict(pc::MERGE_RESTRICTED)
    );
    assert_eq!(
        blockers(w, &m.bob, m.number).await,
        vec![MergeBlocker::MergeRestricted]
    );
    assert!(blockers(w, &w.alice, m.number).await.is_empty());
    match pulls::merge_pull_request(w.ctx(), &user(carol, false), merge_input(w, m.number))
        .await
        .unwrap()
    {
        MergeOutcome::Merged(done) => assert_eq!(done.pull.pull_state, pulls::PullState::Merged),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn required_status_checks_with_patterns_pending_failed_and_successful() {
    let m = mergeable().await;
    let w = &m.w;
    rule(w, RuleKind::Branch, "main", |r| {
        r.required_contexts = vec!["ci/*".into(), "lint".into()];
    })
    .await;
    let head = pulls::get_pull_request(w.ctx(), &w.alice, IssueRef::new(w.repo.clone(), m.number))
        .await
        .unwrap()
        .head_commit;
    let missing = |c: &str| MergeBlocker::StatusMissing { context: c.into() };
    assert_eq!(
        blockers(w, &w.alice, m.number).await,
        vec![missing("ci/*"), missing("lint")]
    );
    assert_eq!(
        pulls::merge_pull_request(w.ctx(), &w.alice, merge_input(w, m.number))
            .await
            .unwrap_err(),
        conflict(pc::STATUS_MISSING)
    );

    status(w, &w.alice, &head, "ci/build", CommitState::Pending).await;
    status(w, &w.alice, &head, "lint", CommitState::Success).await;
    assert_eq!(
        blockers(w, &w.alice, m.number).await,
        vec![MergeBlocker::StatusPending {
            context: "ci/build".into(),
            state: "pending".into()
        }]
    );
    status(w, &w.alice, &head, "ci/build", CommitState::Failure).await;
    assert_eq!(
        blockers(w, &w.alice, m.number).await,
        vec![MergeBlocker::StatusFailed {
            context: "ci/build".into(),
            state: "failure".into()
        }]
    );
    status(w, &w.alice, &head, "ci/build", CommitState::Success).await;
    assert!(blockers(w, &w.alice, m.number).await.is_empty());
    match pulls::merge_pull_request(w.ctx(), &w.alice, merge_input(w, m.number))
        .await
        .unwrap()
    {
        MergeOutcome::Merged(_) => {}
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn the_head_must_be_up_to_date_when_the_rule_says_so() {
    let m = mergeable().await;
    let w = &m.w;
    rule(w, RuleKind::Branch, "main", |r| r.require_up_to_date = true).await;
    assert!(blockers(w, &w.alice, m.number).await.is_empty());
    w.push("main", "m.txt", "m\n", "Main moves").await;
    assert_eq!(
        blockers(w, &w.alice, m.number).await,
        vec![MergeBlocker::NotUpToDate]
    );
    assert_eq!(
        pulls::merge_pull_request(w.ctx(), &w.alice, merge_input(w, m.number))
            .await
            .unwrap_err(),
        conflict(pc::NOT_UP_TO_DATE)
    );
}

#[tokio::test]
async fn an_administrator_may_override_and_it_is_recorded_but_not_when_enforced_or_for_writers() {
    let m = mergeable().await;
    let w = &m.w;
    let r = rule(w, RuleKind::Branch, "main", |r| {
        r.required_approvals = 1;
        r.required_contexts = vec!["ci".into()];
    })
    .await;
    // A writer cannot override.
    let mut asked = merge_input(w, m.number);
    asked.override_protection = true;
    assert_eq!(
        pulls::merge_pull_request(w.ctx(), &m.bob, asked.clone())
            .await
            .unwrap_err(),
        conflict(pc::OVERRIDE_NOT_ALLOWED)
    );
    // An administrator bound by the rule cannot either.
    let mut enforce = UpdateProtectionRule {
        repo: Some(w.repo.clone()),
        rule: Some(r.id),
        ..UpdateProtectionRule::default()
    };
    enforce.enforce_admins = Some(true);
    protection::update_protection_rule(w.ctx(), &w.alice, enforce.clone())
        .await
        .unwrap();
    assert_eq!(
        pulls::merge_pull_request(w.ctx(), &w.alice, asked.clone())
            .await
            .unwrap_err(),
        conflict(pc::OVERRIDE_NOT_ALLOWED)
    );
    enforce.enforce_admins = Some(false);
    protection::update_protection_rule(w.ctx(), &w.alice, enforce)
        .await
        .unwrap();
    // Without the flag the administrator is refused like anyone.
    assert_eq!(
        pulls::merge_pull_request(w.ctx(), &w.alice, merge_input(w, m.number))
            .await
            .unwrap_err(),
        conflict(pc::APPROVALS_REQUIRED)
    );
    match pulls::merge_pull_request(w.ctx(), &w.alice, asked).await.unwrap() {
        MergeOutcome::Merged(_) => {}
        other => panic!("{other:?}"),
    }
    let timeline = crate::issues::list_timeline(
        w.ctx(),
        &w.alice,
        IssueRef::new(w.repo.clone(), m.number),
        PageRequest::first(),
    )
    .await
    .unwrap();
    let overridden: Vec<_> = timeline
        .items
        .iter()
        .filter_map(|e| match &e.event {
            TimelineEvent::PullMergeOverridden { blockers } => Some(blockers.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        overridden,
        vec![vec!["approvals_required".to_owned(), "status_missing".to_owned()]]
    );
}

#[tokio::test]
async fn a_merge_is_not_a_direct_push_so_a_rule_that_requires_pull_requests_lets_it_through() {
    let m = mergeable().await;
    let w = &m.w;
    rule(w, RuleKind::Branch, "main", |r| {
        r.require_pull_request = true;
        r.restrict_push = true;
    })
    .await;
    assert_eq!(
        try_commit(w, &m.bob, "main", None, "x.txt").await.unwrap_err(),
        conflict(pc::PULL_REQUEST_REQUIRED)
    );
    match pulls::merge_pull_request(w.ctx(), &m.bob, merge_input(w, m.number))
        .await
        .unwrap()
    {
        MergeOutcome::Merged(_) => {}
        other => panic!("{other:?}"),
    }
    let _ = codes::INVALID;
}
