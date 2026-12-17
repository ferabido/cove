//! Code owners (E11.29; docs/dev/pulls.md): who is asked to review which files of a pull request, and the
//! protection rule "require review from code owners".
//!
//! # The file
//!
//! The file is read from the **base branch** of the pull request, the first that exists of `CODEOWNERS`,
//! `docs/CODEOWNERS` and `.gitea/CODEOWNERS` (at most 64 KiB, 500 rules). Syntax as in Gitea (MIT; the
//! behaviour is ported, there is no Gitea source in this repository):
//!
//! - one rule per line: a pattern, then the owners separated by white space; blank lines and lines
//!   starting with `#` are ignored; a `#` after an owner starts a comment;
//! - the pattern is a **regular expression** (the `regex` crate: no look-around, no back-references) that
//!   must match the **whole path**; a leading `!` negates the rule: it applies to every changed file the
//!   pattern does **not** match;
//! - an owner is `@user` or `@organization/team` (the organization must own the repository); anything
//!   else (an e-mail address) is ignored. A line with fewer than two tokens or a pattern that does not
//!   compile is reported as a problem and skipped.
//!
//! # Precedence
//!
//! The rules do **not** override each other: for every changed file, **every** rule that applies adds its
//! owners (Gitea's behaviour, unlike GitHub's "last match wins"). A rule that applies to at least one
//! changed file is a **group**: any one of its owners can answer for it. The first of the three file
//! locations that exists is used; the others are ignored.
//!
//! # Requests and the protection rule
//!
//! [`request_code_owner_reviews`] asks the owners of the groups to review (users who may read the pull
//! requests and are not its author, and the teams of the organization); it skips owners who reviewed or were
//! asked already. The same happens when a pull request is opened and when its head branch moves. A
//! branch rule with `require_code_owner_reviews` adds the blocker
//! [`MergeBlocker::CodeOwnerReviewRequired`](super::MergeBlocker) while a group has no approval from one
//! of its owners (an approval by someone who may write; a stale approval counts unless the rule dismisses
//! them). A group whose only owner is the author needs nothing: nobody could answer for it.

use std::collections::BTreeSet;

use cove_store::ids::{IssueId, RepoId, UserId};
use cove_store::repos as repo_store;
use cove_store::teams as team_store;
use cove_store::users as user_store;
use regex::{Regex, RegexBuilder};
use serde::Serialize;

use super::ReviewRequestChange;
use super::reviews::{ReviewerState, summary_of};
use crate::actor::Actor;
use crate::code::{DiffDetail, DiffView};
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::Error;
use crate::issues::IssueRef;
use crate::repos::access::{self, Db, Wanted};
use crate::repos::{RepoRef, Unit};
use crate::users::UserRef;

/// Where the file may be, in the order it is looked for.
pub const LOCATIONS: [&str; 3] = ["CODEOWNERS", "docs/CODEOWNERS", ".gitea/CODEOWNERS"];
/// The largest file read.
const FILE_MAX_BYTES: u64 = 64 * 1024;
/// The most rules used.
pub const RULES_MAX: usize = 500;
/// The most owners of one rule.
const OWNERS_MAX: usize = 50;
/// The longest line.
const LINE_MAX: usize = 1024;
/// The size a compiled pattern may reach.
const REGEX_BYTES: usize = 256 * 1024;
/// The most changed files looked at (the rest is not covered by any group).
const PATHS_MAX: usize = 3000;
/// The most files named with a group.
const FILES_SHOWN: usize = 20;

/// One rule of the file.
#[derive(Clone, Debug)]
pub struct Rule {
    /// The line of the file (from 1).
    pub line: usize,
    /// The pattern as written, without the `!`.
    pub pattern: String,
    /// The rule applies to the files the pattern does not match.
    pub negative: bool,
    /// The users (lower-case names).
    pub users: Vec<String>,
    /// The teams as `organization/team` (lower-case).
    pub teams: Vec<String>,
    regex: Regex,
}

impl Rule {
    /// Whether the rule applies to `path`.
    #[must_use]
    pub fn applies(&self, path: &str) -> bool {
        self.regex.is_match(path) != self.negative
    }
}

/// A line that was skipped.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Problem {
    /// The line of the file (from 1).
    pub line: usize,
    /// `no_owner` (fewer than two tokens), `invalid_pattern`, `too_long`, `too_many_rules`.
    pub code: &'static str,
}

/// The rules of a file.
#[derive(Clone, Debug, Default)]
pub struct Parsed {
    /// The rules, in file order.
    pub rules: Vec<Rule>,
    /// The lines that were skipped.
    pub problems: Vec<Problem>,
}

/// Splits a line into tokens; a `#` at the start of a token begins a comment.
fn tokens(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for token in line.split_whitespace() {
        if token.starts_with('#') {
            break;
        }
        out.push(token);
    }
    out
}

/// Parses the text of a CODEOWNERS file (rules in the module documentation).
#[must_use]
pub fn parse(text: &str) -> Parsed {
    let mut parsed = Parsed::default();
    for (index, line) in text.lines().enumerate() {
        let number = index + 1;
        let tokens = tokens(line);
        let Some(first) = tokens.first() else {
            continue;
        };
        if line.len() > LINE_MAX {
            parsed.problems.push(Problem {
                line: number,
                code: "too_long",
            });
            continue;
        }
        if tokens.len() < 2 {
            parsed.problems.push(Problem {
                line: number,
                code: "no_owner",
            });
            continue;
        }
        if parsed.rules.len() >= RULES_MAX {
            parsed.problems.push(Problem {
                line: number,
                code: "too_many_rules",
            });
            continue;
        }
        let (negative, pattern) = match first.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, *first),
        };
        let Ok(regex) = RegexBuilder::new(&format!("^(?:{pattern})$"))
            .size_limit(REGEX_BYTES)
            .build()
        else {
            parsed.problems.push(Problem {
                line: number,
                code: "invalid_pattern",
            });
            continue;
        };
        let mut users = Vec::new();
        let mut teams = Vec::new();
        for owner in tokens[1..].iter().take(OWNERS_MAX) {
            let Some(name) = owner.strip_prefix('@') else {
                continue;
            };
            let name = name.to_ascii_lowercase();
            if name.is_empty() {
                continue;
            }
            if name.contains('/') {
                if !teams.contains(&name) {
                    teams.push(name);
                }
            } else if !users.contains(&name) {
                users.push(name);
            }
        }
        parsed.rules.push(Rule {
            line: number,
            pattern: pattern.to_owned(),
            negative,
            users,
            teams,
            regex,
        });
    }
    parsed
}

/// Where a group stands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[non_exhaustive]
pub enum GroupState {
    /// One of the owners approved.
    Approved {
        /// Who (user name).
        by: String,
    },
    /// Nobody of the group approved yet.
    Waiting,
    /// Nobody could answer for it: the author is its only owner.
    Exempt,
}

/// The owners of the changed files one rule covers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct OwnerGroup {
    /// The line of the rule in the file.
    pub line: usize,
    /// The pattern (with its `!` for a negative rule).
    pub pattern: String,
    /// User names.
    pub users: Vec<String>,
    /// Teams as `organization/team`.
    pub teams: Vec<String>,
    /// The first changed files the rule covers.
    pub files: Vec<String>,
    /// How many changed files it covers.
    pub file_count: usize,
    /// Where it stands.
    pub state: GroupState,
}

/// The code owners of a pull request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct CodeOwners {
    /// The file the rules come from; `None` when the base branch has none.
    pub file: Option<String>,
    /// The groups, in file order (only rules that cover a changed file).
    pub groups: Vec<OwnerGroup>,
    /// The lines of the file that were skipped.
    pub problems: Vec<Problem>,
    /// The files the pull request changes (at most 3,000 are looked at).
    pub files_total: usize,
    /// How many of them some group covers.
    pub files_covered: usize,
}

impl CodeOwners {
    /// Whether the groups still waiting block a merge under the protection rule.
    #[must_use]
    pub fn waiting(&self) -> Vec<&OwnerGroup> {
        self.groups
            .iter()
            .filter(|g| g.state == GroupState::Waiting)
            .collect()
    }
}

/// The text of the file of a revision, if it has one.
async fn find_file(ctx: &Ctx, repo: RepoId, rev: &str) -> Result<Option<(String, String)>, Error> {
    for location in LOCATIONS {
        let found = ctx
            .repos()
            .read_file(
                repo.get(),
                cove_git::code::ReadFile {
                    rev: rev.to_owned(),
                    path: location.to_owned(),
                    offset: 0,
                    max_bytes: FILE_MAX_BYTES,
                },
                library_deadline(crate::code::GIT_TIMEOUT),
            )
            .await;
        match found {
            Ok(bytes) => {
                return Ok(Some((
                    location.to_owned(),
                    String::from_utf8_lossy(&bytes.data).into_owned(),
                )));
            }
            Err(
                cove_git::GitError::NotFound
                | cove_git::GitError::PathNotFound
                | cove_git::GitError::NotAFile
                | cove_git::GitError::RevisionNotFound,
            ) => {}
            Err(e) => return Err(crate::code::git_error(repo, "read the code owners file", e)),
        }
    }
    Ok(None)
}

/// The paths a pull request changes (the new and, for a rename, the old path), at most [`PATHS_MAX`]:
/// the three-dot comparison of the tracked tips, as the "whole" diff of the pull request.
async fn changed_paths(ctx: &Ctx, actor: &Actor, c: &Context) -> Result<Vec<String>, Error> {
    let mut paths = BTreeSet::new();
    let mut cursor = None;
    loop {
        let page = crate::code::compare(
            ctx,
            actor,
            crate::code::Compare {
                repo: RepoRef::Id(c.repo),
                base: c.base.clone(),
                head: Some(c.head.clone()),
                mode: crate::code::CompareMode::ThreeDot,
                view: DiffView {
                    detail: DiffDetail::Stats,
                    files: Some(300),
                    totals: false,
                    cursor: cursor.take(),
                    ..DiffView::default()
                },
                commits: Some(1),
                with_counts: false,
            },
        )
        .await?
        .diff;
        for file in page.files.items {
            paths.extend(file.old_path);
            paths.insert(file.path);
        }
        match page.files.next_cursor {
            Some(next) if paths.len() < PATHS_MAX => cursor = Some(next),
            _ => break,
        }
    }
    Ok(paths.into_iter().take(PATHS_MAX).collect())
}

/// The facts about a pull request the evaluation needs.
struct Context {
    repo: RepoId,
    owner_id: UserId,
    owner_name: String,
    author: Option<UserId>,
    issue: IssueId,
    base: String,
    head: String,
}

/// The context of the pull request `issue` with the tracked tips `base` and `head`.
async fn context_of(
    ctx: &Ctx,
    repo: RepoId,
    issue: IssueId,
    base: &str,
    head: &str,
) -> Result<Context, Error> {
    let repo_row = repo_store::get(ctx.store().reader(), repo)
        .await?
        .ok_or(Error::NotFound)?;
    let row = cove_store::issues::get_by_id(ctx.store().reader(), issue)
        .await?
        .ok_or(Error::NotFound)?;
    Ok(Context {
        repo,
        owner_id: repo_row.owner_id,
        owner_name: repo_row.owner_name,
        author: row.author_id,
        issue,
        base: base.to_owned(),
        head: head.to_owned(),
    })
}

/// Whether `user` (a name or any member of a team) is one of the `group`'s owners.
async fn is_owner(
    ctx: &Ctx,
    c: &Context,
    users: &[String],
    teams: &[String],
    name: &str,
    id: UserId,
) -> Result<bool, Error> {
    if users.iter().any(|u| u == &name.to_ascii_lowercase()) {
        return Ok(true);
    }
    for team in teams {
        let Some((org, team_name)) = team.split_once('/') else {
            continue;
        };
        if org != c.owner_name.to_ascii_lowercase() {
            continue;
        }
        if let Some(row) = team_store::get_by_lower_name(ctx.store().reader(), c.owner_id, team_name).await?
            && team_store::is_member(ctx.store().reader(), row.id, id).await?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn evaluate_groups(
    ctx: &Ctx,
    c: &Context,
    parsed: &Parsed,
    paths: &[String],
    dismiss_stale: bool,
) -> Result<(Vec<OwnerGroup>, usize), Error> {
    let repo_row = repo_store::get(ctx.store().reader(), c.repo)
        .await?
        .ok_or(Error::NotFound)?;
    let summary = summary_of(ctx, c.issue, &c.head).await?;
    let mut covered: BTreeSet<&str> = BTreeSet::new();
    let mut groups = Vec::new();
    for rule in &parsed.rules {
        let files: Vec<&String> = paths.iter().filter(|p| rule.applies(p)).collect();
        if files.is_empty() {
            continue;
        }
        covered.extend(files.iter().map(|f| f.as_str()));
        let author_name = match c.author {
            Some(id) => user_store::get(ctx.store().reader(), id)
                .await?
                .map(|u| u.lower_name),
            None => None,
        };
        let others: Vec<String> = rule
            .users
            .iter()
            .filter(|u| Some(*u) != author_name.as_ref())
            .cloned()
            .collect();
        let mut state = GroupState::Waiting;
        for reviewer in &summary.reviewers {
            if reviewer.state != ReviewerState::Approved || (dismiss_stale && reviewer.stale) {
                continue;
            }
            let Some(user) = reviewer.reviewer.as_ref() else {
                continue;
            };
            if Some(user.id) == c.author {
                continue;
            }
            if !is_owner(ctx, c, &others, &rule.teams, &user.name, user.id).await? {
                continue;
            }
            let is_admin = user_store::get(ctx.store().reader(), user.id)
                .await?
                .is_some_and(|row| row.is_admin);
            if access::user_may(
                Db::Reader(ctx.store()),
                &repo_row,
                user.id,
                is_admin,
                Wanted::write(Unit::Code),
            )
            .await?
            {
                state = GroupState::Approved {
                    by: user.name.clone(),
                };
                break;
            }
        }
        if state == GroupState::Waiting && others.is_empty() && rule.teams.is_empty() {
            state = GroupState::Exempt;
        }
        groups.push(OwnerGroup {
            line: rule.line,
            pattern: format!("{}{}", if rule.negative { "!" } else { "" }, rule.pattern),
            users: rule.users.clone(),
            teams: rule.teams.clone(),
            file_count: files.len(),
            files: files.iter().take(FILES_SHOWN).map(|f| (*f).clone()).collect(),
            state,
        });
    }
    Ok((groups, covered.len()))
}

async fn compute(ctx: &Ctx, actor: &Actor, c: &Context, dismiss_stale: bool) -> Result<CodeOwners, Error> {
    let Some((file, text)) = find_file(ctx, c.repo, &c.base).await? else {
        return Ok(CodeOwners {
            file: None,
            groups: Vec::new(),
            problems: Vec::new(),
            files_total: 0,
            files_covered: 0,
        });
    };
    let parsed = parse(&text);
    let paths = changed_paths(ctx, actor, c).await?;
    let (groups, covered) = evaluate_groups(ctx, c, &parsed, &paths, dismiss_stale).await?;
    Ok(CodeOwners {
        file: Some(file),
        groups,
        problems: parsed.problems,
        files_total: paths.len(),
        files_covered: covered,
    })
}

/// The code owners of a pull request: the groups with their files and where they stand. Whoever may read the
/// pull request may ask.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn get_code_owners(ctx: &Ctx, actor: &Actor, pull: IssueRef) -> Result<CodeOwners, Error> {
    let found = super::get_pull_request(ctx, actor, pull).await?;
    let c = context_of(
        ctx,
        found.issue.repository,
        found.issue.id,
        &found.base_commit,
        &found.head_commit,
    )
    .await?;
    compute(ctx, actor, &c, false).await
}

/// The groups of owners that still lack an approval, for the protection rule. No permission check (the
/// callers authorized the actor); it reads no pull request, so the rule can be evaluated while one is read.
pub(crate) async fn waiting_groups(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoId,
    issue: IssueId,
    base: &str,
    head: &str,
    dismiss_stale: bool,
) -> Result<Vec<OwnerGroup>, Error> {
    let c = context_of(ctx, repo, issue, base, head).await?;
    let owners = compute(ctx, actor, &c, dismiss_stale).await?;
    Ok(owners
        .groups
        .into_iter()
        .filter(|g| g.state == GroupState::Waiting)
        .collect())
}

/// What [`request_code_owner_reviews`] asked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct RequestedOwners {
    /// The users that were asked.
    pub users: Vec<String>,
    /// The teams that were asked (`organization/team`).
    pub teams: Vec<String>,
}

async fn request_owners(
    ctx: &Ctx,
    actor: &Actor,
    pull: &super::PullRequest,
    owners: &CodeOwners,
) -> Result<RequestedOwners, Error> {
    let reference = IssueRef::new(RepoRef::Id(pull.issue.repository), pull.issue.number);
    let summary = super::get_review_summary(ctx, actor, reference.clone()).await?;
    let mut known: BTreeSet<String> = BTreeSet::new();
    for r in &summary.reviewers {
        if let Some(user) = &r.reviewer {
            known.insert(user.name.to_ascii_lowercase());
        }
    }
    let mut known_teams: BTreeSet<String> = BTreeSet::new();
    for r in &summary.requested {
        if let Some(user) = &r.user {
            known.insert(user.name.to_ascii_lowercase());
        }
        if let Some(team) = &r.team {
            known_teams.insert(team.name.to_ascii_lowercase());
        }
    }
    let author = pull.issue.author.as_ref().map(|u| u.name.to_ascii_lowercase());
    let repo_row = repo_store::get(ctx.store().reader(), pull.issue.repository)
        .await?
        .ok_or(Error::NotFound)?;
    let org = repo_row.owner_name.to_ascii_lowercase();
    let mut asked = RequestedOwners {
        users: Vec::new(),
        teams: Vec::new(),
    };
    for group in &owners.groups {
        if group.state != GroupState::Waiting {
            continue;
        }
        for user in &group.users {
            if known.contains(user) || Some(user) == author.as_ref() || asked.users.contains(user) {
                continue;
            }
            let result = super::request_reviews(
                ctx,
                actor,
                ReviewRequestChange {
                    pull: reference.clone(),
                    users: vec![UserRef::Name(user.clone())],
                    teams: Vec::new(),
                },
            )
            .await;
            match result {
                Ok(_) => asked.users.push(user.clone()),
                Err(e) => tracing::debug!(user = %user, error = %e, "a code owner cannot be asked"),
            }
        }
        for team in &group.teams {
            let Some((team_org, name)) = team.split_once('/') else {
                continue;
            };
            if team_org != org || known_teams.contains(name) || asked.teams.contains(team) {
                continue;
            }
            let result = super::request_reviews(
                ctx,
                actor,
                ReviewRequestChange {
                    pull: reference.clone(),
                    users: Vec::new(),
                    teams: vec![name.to_owned()],
                },
            )
            .await;
            match result {
                Ok(_) => asked.teams.push(team.clone()),
                Err(e) => tracing::debug!(team = %team, error = %e, "a code owner team cannot be asked"),
            }
        }
    }
    Ok(asked)
}

/// Asks the code owners of the groups that still wait to review the pull request (see the module
/// documentation). Needs what `request_reviews` needs: the author or a writer.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` `repository_archived`, `not_open`.
pub async fn request_code_owner_reviews(
    ctx: &Ctx,
    actor: &Actor,
    pull: IssueRef,
) -> Result<RequestedOwners, Error> {
    let found = super::get_pull_request(ctx, actor, pull).await?;
    if found.pull_state != super::PullState::Open {
        return Err(Error::conflict(super::codes::NOT_OPEN));
    }
    let c = context_of(
        ctx,
        found.issue.repository,
        found.issue.id,
        &found.base_commit,
        &found.head_commit,
    )
    .await?;
    let owners = compute(ctx, actor, &c, false).await?;
    request_owners(ctx, actor, &found, &owners).await
}

/// Asks the code owners of a pull request that was opened or whose head moved. Never fails: problems are
/// logged.
pub(crate) async fn auto_request(ctx: &Ctx, repo: RepoId, number: i64) {
    let actor = Actor::System;
    let result = async {
        let found = super::get_pull_request(ctx, &actor, IssueRef::new(RepoRef::Id(repo), number)).await?;
        if found.pull_state != super::PullState::Open || found.draft {
            return Ok::<(), Error>(());
        }
        let c = context_of(ctx, repo, found.issue.id, &found.base_commit, &found.head_commit).await?;
        let owners = compute(ctx, &actor, &c, false).await?;
        if owners.groups.is_empty() {
            return Ok(());
        }
        request_owners(ctx, &actor, &found, &owners).await?;
        Ok(())
    }
    .await;
    if let Err(e) = result {
        tracing::warn!(repo = %repo, number, error = %e, "cannot ask the code owners to review");
    }
}
