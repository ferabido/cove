//! Merging a pull request (E11.4; docs/dev/pulls.md).
//!
//! [`merge_pull_request`] puts the head of an open pull request into its base in one of four styles
//! ([`MergeStyle`]); which styles a repository allows and which one is the default are its settings
//! ([`get_merge_settings`], [`set_merge_settings`], migration 0071). The git work is
//! `cove_git::write::RepoStorage::merge_branches`: the library's in-memory tree merge, `commit_tree`
//! and the in-memory picks (`replay`); **no work tree, no index**. The mergeability cache is not trusted:
//! the merge itself is the check, so a conflict is reported with the files even when the cache said
//! `mergeable`.
//!
//! # Who may merge
//!
//! Write access to the repository's code (the decision a push gets: archived repositories, read-only
//! tokens and private repositories included) and read access to the pull requests unit; the protection
//! hook ([`RefProtection`](crate::code_write::RefProtection)) is asked for an update of the base
//! branch and, with `delete_branch`, a deletion of the head branch. The protection rules of the base branch
//! ([`crate::protection`], [`MergeBlocker`](super::MergeBlocker)) decide who may merge and what a merge needs;
//! `Conflict` with the code of the first blocker otherwise, or the merge goes through with
//! `override_protection` for an administrator the rule does not bind (recorded in the timeline). A draft cannot be merged.
//!
//! # Styles and identities
//!
//! | Style | Result | Author | Committer |
//! |---|---|---|---|
//! | `merge` | a merge commit, parents base tip and head tip | the merger | the merger |
//! | `squash` | one commit on the base tip with the combined changes | the **pull request's author** (the merger when that account is gone) | the merger |
//! | `rebase` | the head's commits replayed on the base tip, the base moves to the last one | each commit's own author | the merger |
//! | `fast_forward_only` | the base moves to the head tip; refused (`not_fast_forward`) unless the base is an ancestor of the head | unchanged | unchanged |
//!
//! Times are the context's clock (offset 0). A rebase drops commits that become empty (as `git rebase`)
//! and refuses a range with merge commits (`rebase_not_possible`).
//!
//! # Messages (Gitea's defaults)
//!
//! - `merge`: subject `Merge pull request '<title>' (#<n>) from <head> into <base>`, then the given body.
//! - `squash`: subject `<title> (#<n>)`, then the body, which defaults to one `* <summary>` line per commit
//!   (oldest first, at most 100) and always ends with `Co-authored-by:` trailers for every other author of
//!   the commits (not the squash author and not the merger, by e-mail address).
//! - `title` replaces the subject entirely, `message` the body; both are ignored by `rebase` and
//!   `fast_forward_only`, which write no message of their own.
//!
//! A repository can set its own default messages in a template file on its default branch
//! ([`merge_template`](super::merge_template), E11.34).
//!
//! # Atomicity
//!
//! The base moves (and the head branch is deleted, with `delete_branch`) in **one** reference transaction
//! whose expected old values are the tips the merge was built on. A push to the base between reading and
//! writing makes the merge fail with `Conflict branch_changed`, changing nothing; `expected_base` and
//! `expected_head` let the caller pin the tips it looked at (`branch_changed`, `head_changed`).
//!
//! # After the merge
//!
//! One transaction marks the pull request merged ([`state`](super::state): merge facts, `PullMerged` entry,
//! [`Event::PullRequestMerged`]); then the change is recorded like a push (the commit job of E10.8, tracking
//! of other pull requests), linked issues are closed and pull requests that had the deleted head branch as
//! their base are retargeted (see `state.rs`).

use super::merge_template::{self, Rendered, co_author_lines};
use cove_git::GitError;
use cove_git::code::LogQuery;
use cove_git::write::{self as git, WriteError};
use cove_store::pulls as store;
use cove_store::repos as repo_store;
use serde::{Deserialize, Serialize};

use super::{PullRequest, PullState, UNIT, blockers, codes as pull_codes, state};
use crate::actor::{Actor, UserActor};
use crate::code::{GIT_TIMEOUT, git_error};
use crate::code_write::{
    self, RefChange, authorize_write, commit_identity, protect, protect_hook, record_push,
};
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, Validation, codes};
use crate::events::{Event, IssueChange, RepositoryUpdated};
use crate::issues::IssueRef;
use crate::repos::access::{self, Db, Wanted};
use crate::repos::{RepoRef, Repository};

/// The most commits listed in a squash message.
const MAX_LISTED_COMMITS: usize = 100;
/// The most `Co-authored-by` trailers of a squash message.
pub(super) const MAX_CO_AUTHORS: usize = 50;
/// The longest subject line (title).
const MAX_TITLE: usize = 255;
/// The longest message body, in bytes.
const MAX_BODY: usize = 64 * 1024;

/// How the head goes into the base.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeStyle {
    /// A merge commit.
    Merge,
    /// One commit with the combined changes.
    Squash,
    /// The commits replayed on the base.
    Rebase,
    /// Move the base to the head; only when the base is an ancestor of the head.
    FastForwardOnly,
}

impl MergeStyle {
    /// Every style, in the order of the settings.
    pub const ALL: [MergeStyle; 4] = [
        MergeStyle::Merge,
        MergeStyle::Squash,
        MergeStyle::Rebase,
        MergeStyle::FastForwardOnly,
    ];

    /// The name in settings, events and the timeline.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Squash => "squash",
            Self::Rebase => "rebase",
            Self::FastForwardOnly => "fast_forward_only",
        }
    }

    /// The style named `text` (`merge`, `squash`, `rebase`, `fast_forward_only`).
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == text)
    }

    fn to_git(self) -> git::MergeStyle {
        match self {
            Self::Merge => git::MergeStyle::Merge,
            Self::Squash => git::MergeStyle::Squash,
            Self::Rebase => git::MergeStyle::Rebase,
            Self::FastForwardOnly => git::MergeStyle::FastForwardOnly,
        }
    }
}

/// The merge settings of a repository's pull requests unit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeSettings {
    /// The styles a merge may use (at least one), in the canonical order.
    pub allowed: Vec<MergeStyle>,
    /// The style used when a merge names none; one of `allowed`.
    pub default_style: MergeStyle,
}

fn decode(styles: &str, default_style: &str) -> MergeSettings {
    let allowed: Vec<MergeStyle> = MergeStyle::ALL
        .into_iter()
        .filter(|s| styles.split(',').any(|t| t == s.as_str()))
        .collect();
    let default_style = MergeStyle::parse(default_style).filter(|d| allowed.contains(d));
    match (allowed.is_empty(), default_style) {
        (false, Some(default_style)) => MergeSettings {
            allowed,
            default_style,
        },
        (false, None) => MergeSettings {
            default_style: allowed[0],
            allowed,
        },
        (true, _) => MergeSettings {
            allowed: MergeStyle::ALL.to_vec(),
            default_style: MergeStyle::Merge,
        },
    }
}

/// The merge settings of a repository (default: all four styles, `merge`). Whoever may read its pull
/// requests unit may ask.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (also when the unit is off).
pub async fn get_merge_settings(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<MergeSettings, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::read(UNIT))
        .await?;
    let id = granted.row().id;
    let (styles, default_style) = repo_store::get_pull_merge_settings(ctx.store().reader(), id)
        .await?
        .ok_or(Error::NotFound)?;
    Ok(decode(&styles, &default_style))
}

/// Stores the merge settings (admins of the repository, also while it is archived). `allowed` must name at
/// least one style and contain `default_style`.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `allowed` (`required`) and
/// `default_style` (`invalid`). Publishes [`Event::RepositoryUpdated`] with `pull_merge_settings` when
/// something changed.
pub async fn set_merge_settings(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    settings: MergeSettings,
) -> Result<MergeSettings, Error> {
    let mut v = Validation::new();
    v.check(
        "allowed",
        if settings.allowed.is_empty() {
            Err(codes::REQUIRED)
        } else {
            Ok(())
        },
    );
    v.check(
        "default_style",
        if settings.allowed.contains(&settings.default_style) {
            Ok(())
        } else {
            Err(codes::INVALID)
        },
    );
    v.finish()?;
    let wanted = decode(
        &MergeStyle::ALL
            .into_iter()
            .filter(|s| settings.allowed.contains(s))
            .map(MergeStyle::as_str)
            .collect::<Vec<_>>()
            .join(","),
        settings.default_style.as_str(),
    );
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Tx(uow.tx()), &repo).await?;
    let granted = resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::SETTINGS)
        .await?;
    let row = granted.into_row();
    let (styles, default_style) = repo_store::get_pull_merge_settings(uow.tx(), row.id)
        .await?
        .ok_or(Error::NotFound)?;
    if decode(&styles, &default_style) == wanted {
        return Ok(wanted);
    }
    let list = wanted
        .allowed
        .iter()
        .map(|s| s.as_str())
        .collect::<Vec<_>>()
        .join(",");
    let now = uow.now();
    repo_store::set_pull_merge_settings(uow.tx(), row.id, &list, wanted.default_style.as_str(), now).await?;
    uow.publish(Event::RepositoryUpdated(RepositoryUpdated::new(
        row.id,
        row.owner_id,
        row.name,
        None,
        vec!["pull_merge_settings"],
    )));
    uow.commit().await?;
    Ok(wanted)
}

/// Input of [`merge_pull_request`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct MergePullRequest {
    /// The pull request.
    pub pull: IssueRef,
    /// The style; default: the repository's default style.
    #[serde(default)]
    pub style: Option<MergeStyle>,
    /// Replaces the subject line of the merge or squash commit (default: Gitea's template).
    #[serde(default)]
    pub title: Option<String>,
    /// Replaces the body of the merge or squash commit (default: none for a merge, the commit list for a
    /// squash).
    #[serde(default)]
    pub message: Option<String>,
    /// Delete the head branch in the same transaction.
    #[serde(default)]
    pub delete_branch: bool,
    /// The head tip the caller looked at (hexadecimal); a head elsewhere is `Conflict head_changed`.
    #[serde(default)]
    pub expected_head: Option<String>,
    /// The base tip the caller looked at (hexadecimal); a base elsewhere is `Conflict branch_changed`.
    #[serde(default)]
    pub expected_base: Option<String>,
    /// Merge although the protection rules of the base branch name blockers (approvals, checks, ...). Only
    /// an administrator the rule does not bind may; the overridden blockers are recorded in the timeline.
    #[serde(default)]
    pub override_protection: bool,
}

/// A merge that happened.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct MergeResult {
    /// The pull request, merged now.
    pub pull: PullRequest,
    /// The style used.
    pub style: MergeStyle,
    /// The tip of the base branch now (the merge commit, the squash commit, the last replayed commit or the
    /// head).
    pub commit: String,
    /// The head branch was deleted.
    pub head_branch_deleted: bool,
    /// The numbers of the issues closed by closing keywords (in the repository of the pull request unless
    /// the keyword named another).
    pub closed_issues: Vec<i64>,
    /// Open pull requests whose base was the deleted head branch and that were moved to the base of this
    /// one.
    pub retargeted: Vec<i64>,
}

/// What [`merge_pull_request`] reports.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
#[non_exhaustive]
pub enum MergeOutcome {
    /// The pull request was merged.
    Merged(Box<MergeResult>),
    /// The merge conflicts; nothing was changed.
    Conflicts {
        /// The conflicting files (at most 1,000, sorted).
        files: Vec<String>,
        /// How many files conflict.
        total: u64,
    },
}

fn check_text(v: &mut Validation, input: &MergePullRequest) {
    check_title_message(v, input.title.as_deref(), input.message.as_deref());
}

/// Validates the `title` and `message` fields of a merge (also those a schedule keeps for later).
pub(super) fn check_title_message(v: &mut Validation, title: Option<&str>, message: Option<&str>) {
    if let Some(title) = title {
        let outcome = if title.trim().is_empty() {
            Err(codes::REQUIRED)
        } else if title.chars().count() > MAX_TITLE {
            Err(codes::TOO_LONG)
        } else if title.contains(['\n', '\r', '\0']) {
            Err(codes::INVALID)
        } else {
            Ok(())
        };
        v.check("title", outcome);
    }
    if let Some(message) = message {
        let outcome = if message.len() > MAX_BODY {
            Err(codes::TOO_LONG)
        } else if message.contains('\0') {
            Err(codes::INVALID)
        } else {
            Ok(())
        };
        v.check("message", outcome);
    }
}

/// One commit of the pull request, for the message.
pub(super) struct Listed {
    pub(super) summary: String,
    pub(super) author_name: String,
    pub(super) author_email: String,
    #[allow(dead_code, reason = "the full message is kept for the closing keywords")]
    pub(super) message: String,
}

/// The commit message of a merge or squash (see the module documentation). Pure, so the templates are
/// testable.
fn compose_message(
    style: MergeStyle,
    pull: &PullRequest,
    custom_title: Option<&str>,
    custom_body: Option<&str>,
    commits: &[Listed],
    (author_email, merger_email): (&str, &str),
    template: Option<&Rendered>,
) -> String {
    let number = pull.issue.number;
    let templated_subject = template.and_then(|t| t.subject.clone());
    let subject = match (custom_title, style) {
        (Some(title), _) => title.trim().to_owned(),
        (None, _) if templated_subject.is_some() => templated_subject.unwrap_or_default(),
        (None, MergeStyle::Squash) => format!("{} (#{number})", pull.issue.title.trim()),
        (None, _) => format!(
            "Merge pull request '{}' (#{number}) from {} into {}",
            pull.issue.title.trim(),
            match &pull.head_repository {
                Some(head) => format!("{}:{}", head.full_name, pull.head_branch),
                None => pull.head_branch.clone(),
            },
            pull.base_branch
        ),
    };
    // A template writes its trailers itself: nothing is appended to its body.
    let from_template = custom_body.is_none() && template.is_some();
    let mut body = match custom_body {
        Some(body) => body.trim().to_owned(),
        None if from_template => template.and_then(|t| t.body.clone()).unwrap_or_default(),
        None if style == MergeStyle::Squash => commits
            .iter()
            .map(|c| format!("* {}", c.summary))
            .collect::<Vec<_>>()
            .join("\n"),
        None => String::new(),
    };
    if style == MergeStyle::Squash && !from_template {
        let trailers = co_author_lines(commits, author_email, merger_email);
        if !trailers.is_empty() {
            if !body.is_empty() {
                body.push_str("\n\n");
            }
            body.push_str(&trailers.join("\n"));
        }
    }
    if body.is_empty() {
        subject
    } else {
        format!("{subject}\n\n{body}")
    }
}

fn write_failure(repo: crate::RepoId, error: WriteError) -> Result<MergeOutcome, Error> {
    Err(match error {
        WriteError::MergeConflicts { paths, total } => {
            return Ok(MergeOutcome::Conflicts {
                files: paths,
                total: total as u64,
            });
        }
        WriteError::TipChanged { .. } => Error::conflict(code_write::codes::BRANCH_CHANGED),
        WriteError::HeadChanged { .. } => Error::conflict(pull_codes::HEAD_CHANGED),
        WriteError::HeadNotFound => Error::conflict(pull_codes::HEAD_DELETED),
        WriteError::BranchNotFound => Error::conflict(pull_codes::BASE_MISSING),
        WriteError::NothingToMerge => Error::conflict(pull_codes::HEAD_IN_BASE),
        WriteError::Unrelated => Error::conflict(pull_codes::UNRELATED),
        WriteError::NotFastForward => Error::conflict(pull_codes::NOT_FAST_FORWARD),
        WriteError::RebaseNotPossible => Error::conflict(pull_codes::REBASE_NOT_POSSIBLE),
        WriteError::TooManyCommits => Error::conflict(pull_codes::TOO_MANY_COMMITS),
        WriteError::IsHead => Error::conflict(code_write::codes::DEFAULT_BRANCH),
        other => code_write_error(repo, other),
    })
}

fn code_write_error(repo: crate::RepoId, error: WriteError) -> Error {
    match error {
        WriteError::Git(e) => git_error(repo, "merge a pull request", e),
        WriteError::InvalidInput => Error::invalid("message", codes::INVALID),
        other => {
            tracing::error!(repo = %repo, error = %other, "a merge failed");
            Error::Internal
        }
    }
}

async fn branch_tip(ctx: &Ctx, repo: crate::RepoId, branch: &str) -> Result<Option<String>, Error> {
    branch_tip_of(ctx, repo, &format!("refs/heads/{branch}")).await
}

async fn branch_tip_of(ctx: &Ctx, repo: crate::RepoId, reference: &str) -> Result<Option<String>, Error> {
    match ctx
        .repos()
        .resolve_revision(repo.get(), reference, library_deadline(GIT_TIMEOUT))
        .await
    {
        Ok(rev) => Ok(Some(rev.commit.to_hex())),
        Err(GitError::RevisionNotFound) => Ok(None),
        Err(e) => Err(git_error(repo, "resolve a branch", e)),
    }
}

/// Merges an open pull request (rules in the module documentation).
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` `repository_archived`, `not_open`,
/// `draft`, `style_not_allowed`, `head_deleted`, `base_missing`, `head_in_base` (nothing to merge),
/// `unrelated`, `not_fast_forward`, `rebase_not_possible`, `too_many_commits`, `default_branch` (deleting
/// the head branch that is the default branch), `branch_changed` (the base moved), `head_changed`; `Invalid`
/// on `title` and `message`; whatever the protection hook returns. File conflicts are not an error but
/// [`MergeOutcome::Conflicts`]. Publishes [`Event::PullRequestMerged`] and records the change like a push.
pub async fn merge_pull_request(
    ctx: &Ctx,
    actor: &Actor,
    input: MergePullRequest,
) -> Result<MergeOutcome, Error> {
    let pull = super::get_pull_request(ctx, actor, input.pull.clone()).await?;
    let repo_id = pull.issue.repository;
    let (repository, merger): (Repository, _) = authorize_write(ctx, actor, RepoRef::Id(repo_id)).await?;
    let mut v = Validation::new();
    check_text(&mut v, &input);
    for (field, id) in [
        ("expected_head", input.expected_head.as_deref()),
        ("expected_base", input.expected_base.as_deref()),
    ] {
        if let Some(id) = id
            && !(id.len() >= 40 && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            v.check(field, Err(codes::INVALID));
        }
    }
    v.finish()?;
    if pull.pull_state != PullState::Open {
        return Err(Error::conflict(pull_codes::NOT_OPEN));
    }
    if pull.draft {
        return Err(Error::conflict(pull_codes::DRAFT));
    }
    let settings = get_merge_settings(ctx, actor, RepoRef::Id(repo_id)).await?;
    let style = input.style.unwrap_or(settings.default_style);
    if !settings.allowed.contains(&style) {
        return Err(Error::conflict(pull_codes::STYLE_NOT_ALLOWED));
    }
    // A head in another repository is merged from `refs/pull/<n>/head` of this repository, which follows
    // it (its objects are here); it works after the head repository was deleted. The branch of the fork
    // is not ours to delete.
    let cross = pull.is_cross_repository();
    let head_tip = if cross {
        // Bring the reference up to date with the fork once more.
        if let Some(row) = store::get(ctx.store().reader(), pull.issue.id).await? {
            let tracked = store::TrackedPull {
                pull: row,
                number: pull.issue.number,
            };
            if let Err(e) = super::track::sync_one(ctx, actor, repo_id, &tracked).await {
                tracing::warn!(repo = %repo_id, number = pull.issue.number, error = %e, "cannot look at the head before merging");
            }
        }
        branch_tip_of(ctx, repo_id, &pull.pull_ref()).await?
    } else {
        branch_tip(ctx, repo_id, &pull.head_branch).await?
    };
    let Some(head_tip) = head_tip else {
        return Err(Error::conflict(pull_codes::HEAD_DELETED));
    };
    let Some(base_tip) = branch_tip(ctx, repo_id, &pull.base_branch).await? else {
        return Err(Error::conflict(pull_codes::BASE_MISSING));
    };
    let base_ref = format!("refs/heads/{}", pull.base_branch);
    let head_ref = if cross {
        pull.pull_ref()
    } else {
        format!("refs/heads/{}", pull.head_branch)
    };
    let delete_branch = input.delete_branch && !cross;
    // The base is moved by a merge, not by a direct change: the rules of its branch judge that below.
    protect_hook(ctx, actor, repo_id, &base_ref, RefChange::Update, None, &[]).await?;
    let guarded = blockers::evaluate(
        ctx,
        actor,
        repo_id,
        pull.issue.id,
        &pull.base_branch,
        &base_tip,
        &head_tip,
    )
    .await?;
    let mut overridden: Vec<String> = Vec::new();
    if let Some(first) = guarded.blockers.first() {
        if !input.override_protection {
            return Err(Error::conflict(first.code()));
        }
        let who = crate::protection::standing(ctx, actor, repo_id).await?;
        if !guarded.may_override(&who) {
            return Err(Error::conflict(crate::protection::codes::OVERRIDE_NOT_ALLOWED));
        }
        overridden = guarded.blockers.iter().map(|b| b.code().to_owned()).collect();
        tracing::warn!(repo = %repo_id, pull = pull.issue.number, blockers = ?overridden, "a merge overrode the protection rules");
    }
    if delete_branch {
        protect(ctx, actor, repo_id, &head_ref, RefChange::Delete, None, &[]).await?;
    }

    // The commits the message and the closing keywords talk about, from the head tip the merge is pinned to.
    let pinned_head = input.expected_head.clone().unwrap_or_else(|| head_tip.clone());
    let commits = if style == MergeStyle::Squash || style == MergeStyle::Merge {
        let log = ctx
            .repos()
            .log(
                repo_id.get(),
                LogQuery {
                    rev: pinned_head.clone(),
                    exclude: vec![base_tip.clone()],
                    limit: MAX_LISTED_COMMITS,
                    ..LogQuery::default()
                },
                library_deadline(GIT_TIMEOUT),
            )
            .await
            .map_err(|e| git_error(repo_id, "list the commits of a pull request", e))?;
        // Oldest first.
        log.items
            .into_iter()
            .rev()
            .map(|c| Listed {
                summary: c.summary().to_owned(),
                author_name: c.author.name.clone(),
                author_email: c.author.email.clone(),
                message: c.message.clone(),
            })
            .collect()
    } else {
        Vec::new()
    };

    let committer = commit_identity(ctx, actor).await?;
    let author = match pull.issue.author.as_ref() {
        Some(user) if style == MergeStyle::Squash => {
            match commit_identity(ctx, &Actor::User(UserActor::new(user.id, false))).await {
                Ok(identity) => identity,
                Err(Error::NotFound) => committer.clone(),
                Err(e) => return Err(e),
            }
        }
        _ => committer.clone(),
    };
    let template = match merge_template::load(ctx, actor, repo_id, &repository.default_branch, style).await {
        Some(text) => {
            let vars = merge_template::variables(
                ctx,
                &pull,
                &repository.full_name,
                &commits,
                &author.email,
                &committer.email,
            )
            .await?;
            Some(merge_template::render(&text, &vars))
        }
        None => None,
    };
    let message = match style {
        MergeStyle::Merge | MergeStyle::Squash => compose_message(
            style,
            &pull,
            input.title.as_deref(),
            input.message.as_deref(),
            &commits,
            (&author.email, &committer.email),
            template.as_ref(),
        ),
        _ => String::new(),
    };

    let storage = crate::signing::signing_storage(ctx, actor).await;
    let merged = match storage
        .merge_branches(
            repo_id.get(),
            git::MergeBranches {
                base_branch: pull.base_branch.clone(),
                head_branch: pull.head_branch.clone(),
                head_ref: cross.then(|| head_ref.clone()),
                style: style.to_git(),
                expected_base: input.expected_base.clone(),
                expected_head: Some(pinned_head),
                message,
                author,
                committer,
                delete_head: delete_branch,
            },
            library_deadline(GIT_TIMEOUT),
        )
        .await
    {
        Ok(merged) => merged,
        Err(error) => return write_failure(repo_id, error),
    };
    let commit = merged.commit.to_hex();

    // The pull request is merged now, whatever follows.
    {
        let mut uow = ctx.write(actor).await?;
        let fresh = store::get(uow.tx(), pull.issue.id)
            .await?
            .ok_or(Error::Internal)?;
        if fresh.merged_at.is_none() {
            state::record_merged(
                &mut uow,
                pull.issue.id,
                IssueChange::new(repo_id, pull.issue.id, pull.issue.number),
                merger,
                &commit,
                style.as_str(),
            )
            .await?;
            if !overridden.is_empty() {
                state::record_override(&mut uow, pull.issue.id, merger, &overridden).await?;
            }
        }
        uow.commit().await?;
    }

    let mut updates = Vec::new();
    if merged.moved {
        updates.push(cove_git::receive::RefUpdate {
            name: base_ref.clone(),
            old: Some(merged.old_base),
            new: Some(merged.commit),
        });
    }
    if merged.head_deleted {
        updates.push(cove_git::receive::RefUpdate {
            name: head_ref.clone(),
            old: Some(merged.head),
            new: None,
        });
    }
    if !updates.is_empty() {
        record_push(ctx, actor, repo_id, updates).await;
    }

    // Closing keywords: only a merge into the default branch closes issues.
    let mut closed_issues = Vec::new();
    if pull.base_branch == repository.default_branch {
        let mut texts: Vec<&str> = vec![&pull.issue.title, &pull.issue.body];
        if style == MergeStyle::Squash {
            texts.extend(commits.iter().map(|c| c.message.as_str()));
        }
        closed_issues = state::close_linked(ctx, actor, repo_id, &texts).await;
    }

    // Retarget the open pull requests that were based on the deleted head branch.
    let mut retargeted = Vec::new();
    if merged.head_deleted {
        let touching = store::open_touching(
            ctx.store().reader(),
            repo_id,
            std::slice::from_ref(&pull.head_branch),
            super::track::MAX_PER_PUSH,
        )
        .await?;
        for other in touching
            .into_iter()
            .filter(|t| t.pull.base_branch == pull.head_branch)
        {
            let moved = super::update_pull_request(
                ctx,
                actor,
                super::UpdatePullRequest {
                    pull: IssueRef::new(RepoRef::Id(repo_id), other.number),
                    title: None,
                    body: None,
                    draft: None,
                    base: Some(pull.base_branch.clone()),
                },
            )
            .await;
            match moved {
                Ok(_) => retargeted.push(other.number),
                Err(e) => {
                    tracing::debug!(repo = %repo_id, number = other.number, error = %e, "not retargeted");
                }
            }
        }
    }

    let pull = super::get_pull_request(ctx, actor, input.pull).await?;
    Ok(MergeOutcome::Merged(Box::new(MergeResult {
        pull,
        style,
        commit,
        head_branch_deleted: merged.head_deleted,
        closed_issues,
        retargeted,
    })))
}

#[cfg(test)]
mod templates {
    use super::*;

    #[test]
    fn a_style_has_a_stable_name_and_settings_are_read_defensively() {
        for style in MergeStyle::ALL {
            assert_eq!(MergeStyle::parse(style.as_str()), Some(style));
        }
        let s = decode("squash,rebase", "merge");
        assert_eq!(s.allowed, vec![MergeStyle::Squash, MergeStyle::Rebase]);
        assert_eq!(
            s.default_style,
            MergeStyle::Squash,
            "a default that is not allowed falls back"
        );
        let s = decode("", "bogus");
        assert_eq!(s.allowed.len(), 4);
        assert_eq!(s.default_style, MergeStyle::Merge);
    }
}
