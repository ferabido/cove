//! Release notes generation (E15.4): a draft of the notes from the merged pull requests and the commits
//! since the previous tag, for the writer to edit.
//!
//! - **The range** is the first-parent history of the target after the previous tag (`previous..target`,
//!   merges followed along the first parent only, so a merged branch shows as its merge and not as every
//!   commit of the branch). The previous tag is the one the caller names, else the tag with the newest
//!   commit time among the tags that are not the new tag and whose commit is older than the target's (a
//!   tag that does not exist yet has the target's commit as its own).
//! - **Entries.** A commit that is the merge commit of a merged pull request is listed as that pull
//!   request (`* Title by @author in #12`); every other commit by its first line and its author. Pull
//!   requests are left out (only commits are listed) when the actor may not read the pull requests unit.
//!   At most [`NOTES_MAX_ITEMS`] entries; the notes say when the list was cut.
//! - The text is Markdown in English (a draft the writer edits), ending with a link to the comparison of
//!   the two tags.

use cove_git::code::{GetCommit, LogQuery};

use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, codes};
use crate::repos::access::{Db, Resolver, Wanted};
use crate::repos::{RepoRef, Unit};

/// The most entries a generated list has.
pub const NOTES_MAX_ITEMS: usize = 200;

/// Input of [`generate_release_notes`].
#[derive(Clone, Debug)]
pub struct GenerateNotes {
    /// The repository.
    pub repo: RepoRef,
    /// The tag of the release to come (it need not exist yet).
    pub tag_name: String,
    /// Where the tag is or will be made; the tag itself when it exists, else the default branch.
    pub target: Option<String>,
    /// The tag to start after; the newest earlier tag when absent. An empty history before the first tag
    /// lists everything up to the target.
    pub previous_tag: Option<String>,
}

/// Generated notes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GeneratedNotes {
    /// A title: the tag name.
    pub title: String,
    /// The notes in Markdown.
    pub body: String,
    /// The tag the range starts after.
    pub previous_tag: Option<String>,
    /// How many entries the notes list.
    pub entries: usize,
    /// The list was cut at [`NOTES_MAX_ITEMS`] entries.
    pub truncated: bool,
}

/// Drafts the notes of a release. Whoever may write the releases of the repository.
///
/// Errors: as [`create_release`](super::create_release) for the access; `Invalid` on `tag_name`,
/// `target` (`unknown`), `previous_tag` (`unknown`); `DeadlineExceeded`.
pub async fn generate_release_notes(
    ctx: &Ctx,
    actor: &Actor,
    input: GenerateNotes,
) -> Result<GeneratedNotes, Error> {
    let granted = super::authorize_write(ctx, actor, &input.repo).await?;
    let repo = granted.row().id;
    let mut v = crate::error::Validation::new();
    super::check_tag(&mut v, &input.tag_name);
    v.finish()?;
    let deadline = || library_deadline(crate::code::GIT_TIMEOUT);
    let git = |what: &'static str| move |e| crate::code::git_error(repo, what, e);

    // The commit the new tag is, or will be, at.
    let existing = super::tag_commit(ctx, repo, &input.tag_name).await?;
    let target_spec = input
        .target
        .clone()
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| granted.row().default_branch.clone());
    let end = match &existing {
        Some(commit) => commit.clone(),
        None => ctx
            .repos()
            .resolve_revision(repo.get(), &target_spec, deadline())
            .await
            .map_err(|e| match e {
                cove_git::GitError::RevisionNotFound | cove_git::GitError::AmbiguousRevision => {
                    Error::invalid("target", codes::UNKNOWN)
                }
                e => crate::code::git_error(repo, "resolve the target of release notes", e),
            })?
            .commit
            .to_hex(),
    };
    let end_time = ctx
        .repos()
        .commit_details(
            repo.get(),
            GetCommit {
                rev: end.clone(),
                contain_limit: 0,
                contain_scan: 0,
            },
            deadline(),
        )
        .await
        .map_err(git("read the target commit"))?
        .commit
        .committer
        .time;

    // The previous tag.
    let previous = match input.previous_tag.clone().filter(|t| !t.is_empty()) {
        Some(name) => {
            let commit = super::tag_commit(ctx, repo, &name)
                .await?
                .ok_or_else(|| Error::invalid("previous_tag", codes::UNKNOWN))?;
            Some((name, commit))
        }
        None => newest_tag_before(ctx, repo, &input.tag_name, &end, end_time).await?,
    };

    let mut query = LogQuery {
        rev: end.clone(),
        first_parent: true,
        limit: NOTES_MAX_ITEMS + 1,
        ..LogQuery::default()
    };
    if let Some((_, commit)) = &previous {
        query.exclude = vec![commit.clone()];
    }
    let log = ctx
        .repos()
        .log(repo.get(), query, deadline())
        .await
        .map_err(git("list the commits of release notes"))?;
    let truncated = log.items.len() > NOTES_MAX_ITEMS;
    let commits: Vec<_> = log.items.into_iter().take(NOTES_MAX_ITEMS).collect();

    // Pull requests, when the actor may read them.
    let pulls = {
        let mut resolver = Resolver::new(ctx, actor);
        let row = resolver.load(Db::Reader(ctx.store()), &RepoRef::Id(repo)).await?;
        match resolver
            .authorize(Db::Reader(ctx.store()), row, Wanted::read(Unit::PullRequests))
            .await
        {
            Ok(_) => {
                let ids: Vec<String> = commits.iter().map(|c| c.id.to_hex()).collect();
                cove_store::releases::merged_pulls_of_commits(ctx.store().reader(), repo, &ids).await?
            }
            Err(Error::NotFound | Error::Forbidden | Error::Unauthenticated) => Vec::new(),
            Err(error) => return Err(error),
        }
    };

    let mut lines = Vec::new();
    for commit in &commits {
        let id = commit.id.to_hex();
        if let Some(pull) = pulls.iter().find(|p| p.merge_commit == id) {
            let by = pull
                .author_name
                .as_deref()
                .map(|n| format!(" by @{n}"))
                .unwrap_or_default();
            lines.push(format!("* {}{by} in #{}", pull.title.trim(), pull.number));
        } else {
            let summary = commit.message.lines().next().unwrap_or("").trim();
            if summary.is_empty() {
                continue;
            }
            lines.push(format!(
                "* {summary} ({}, {})",
                &id[..id.len().min(7)],
                commit.author.name.trim()
            ));
        }
    }
    let entries = lines.len();
    let mut body = String::from("## What's Changed\n\n");
    if lines.is_empty() {
        body.push_str("No changes since the previous release.\n");
    } else {
        body.push_str(&lines.join("\n"));
        body.push('\n');
    }
    if truncated {
        body.push_str(&format!(
            "\nThe list shows the newest {NOTES_MAX_ITEMS} entries only.\n"
        ));
    }
    if let Some((name, _)) = &previous {
        body.push_str(&format!(
            "\n**Full changelog**: compare {name}...{}\n",
            input.tag_name
        ));
    }
    Ok(GeneratedNotes {
        title: input.tag_name,
        body,
        previous_tag: previous.map(|(name, _)| name),
        entries,
        truncated,
    })
}

/// The tag with the newest commit time among those older than `end` (not `skip` itself, not at `end`).
async fn newest_tag_before(
    ctx: &Ctx,
    repo: crate::RepoId,
    skip: &str,
    end: &str,
    end_time: Option<i64>,
) -> Result<Option<(String, String)>, Error> {
    let mut best: Option<(i64, String, String)> = None;
    let mut cursor = None;
    for _ in 0..5 {
        let page = crate::code::list_tags(
            ctx,
            &Actor::System,
            crate::code::ListTags {
                repo: RepoRef::Id(repo),
                query: None,
                divergence: false,
                page: crate::page::PageRequest {
                    cursor: cursor.take(),
                    limit: Some(crate::page::PageRequest::MAX_LIMIT),
                },
            },
        )
        .await?;
        for tag in page.items {
            let time = tag.commit_time.unwrap_or(0);
            let older = end_time.is_none_or(|end| time <= end);
            if tag.name != skip
                && tag.commit != end
                && older
                && best.as_ref().is_none_or(|(t, _, _)| time > *t)
            {
                best = Some((time, tag.name, tag.commit));
            }
        }
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    Ok(best.map(|(_, name, commit)| (name, commit)))
}
