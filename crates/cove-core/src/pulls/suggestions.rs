//! Suggested changes (E11.30): a review comment with a fenced block of the info string `suggestion` proposes
//! new text for the lines it is about; applying it commits the change to the head branch.
//!
//! # Syntax
//!
//! A comment body holds a block that starts with a line of three or more backticks followed by
//! `suggestion` and ends at a line of at least as many backticks (or at the end of the body):
//!
//! ````text
//! ```suggestion
//! let x = 1;
//! ```
//! ````
//!
//! The lines of the block replace the lines of the thread (`start_line` to `line` on the new side). An empty
//! block deletes them. Only the first block of a comment counts. [`suggestion_of`] reads it.
//!
//! # Applying
//!
//! [`apply_suggestions`] takes comments of one pull request, checks them all and then makes **one commit** on
//! the head branch (of the fork when the head lives there) by the actor, who needs write access to that
//! repository. A suggestion applies only when
//!
//! - the pull request is open and its head branch exists,
//! - the comment is published (not part of a pending review), has a suggestion block and its thread is on the
//!   new side,
//! - the thread is **not outdated** and its lines refer to the current head: the diff the suggester saw is
//!   the one that is there (`suggestion_outdated` otherwise),
//! - the suggestions of one call do not overlap (`suggestions_overlap`).
//!
//! The commit is made against the head the lines were checked on (`expected_tip`) and the blob of every file
//! read, so a push in between is a conflict (`head_changed`), never a lost update. The line endings of the
//! file are kept. Applying moves the head: the regular tracking then marks the threads of the changed lines
//! outdated, which is also how an applied suggestion is told from an open one.

use std::collections::BTreeMap;

use cove_store::ids::ReviewCommentId;
use cove_store::reviews as store;
use serde::{Deserialize, Serialize};

use super::codes as pull_codes;
use super::reviews::{read_pull, require_open};
use crate::actor::Actor;
use crate::code::{self, ContentKind, ReadFile, TextEncoding};
use crate::code_write::{self, CommitFiles, CommitOutcome, ExpectedFile, FileData, FileOp};
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::issues::IssueRef;
use crate::repos::RepoRef;
use crate::repos::access;

/// The most suggestions one call applies.
pub const MAX_SUGGESTIONS: usize = 100;

/// Codes of this module.
pub mod suggestion_codes {
    /// The comment holds no suggestion block, or its thread is not on the new side of the diff.
    pub const NO_SUGGESTION: &str = "no_suggestion";
    /// The lines of the thread changed since: the suggestion does not fit the head any more.
    pub const SUGGESTION_OUTDATED: &str = "suggestion_outdated";
    /// Two of the suggestions are about the same lines.
    pub const SUGGESTIONS_OVERLAP: &str = "suggestions_overlap";
}

/// The text a comment suggests for the lines: the lines of its first `suggestion` block, `None` when it has
/// none. An empty block is `Some` of no lines (delete them).
#[must_use]
pub fn suggestion_of(body: &str) -> Option<Vec<String>> {
    let mut lines = body.lines();
    let mut fence = 0usize;
    for line in lines.by_ref() {
        let trimmed = line.trim_end();
        let ticks = trimmed.chars().take_while(|c| *c == '`').count();
        if ticks >= 3 && trimmed[ticks..].trim() == "suggestion" {
            fence = ticks;
            break;
        }
    }
    if fence == 0 {
        return None;
    }
    let mut block = Vec::new();
    for line in lines {
        let trimmed = line.trim();
        let ticks = trimmed.chars().take_while(|c| *c == '`').count();
        if ticks >= fence && ticks == trimmed.len() {
            break;
        }
        block.push(line.trim_end_matches('\r').to_owned());
    }
    Some(block)
}

/// Input of [`apply_suggestions`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ApplySuggestions {
    /// The pull request.
    pub pull: IssueRef,
    /// The comments whose suggestions are applied (at most [`MAX_SUGGESTIONS`]).
    pub comments: Vec<ReviewCommentId>,
    /// The commit message; default: `Apply suggestion` / `Apply suggestions from code review`.
    #[serde(default)]
    pub message: Option<String>,
}

/// What [`apply_suggestions`] did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct AppliedSuggestions {
    /// The new head commit.
    pub commit: String,
    /// How many suggestions were applied.
    pub applied: usize,
    /// The files that changed.
    pub files: Vec<String>,
}

struct Planned {
    start: usize,
    end: usize,
    text: Vec<String>,
}

/// Applies the suggestions of `input.comments` in one commit on the head branch.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (the pull request, the head repository);
/// `Invalid` on `comments` (`required`, `out_of_range` over [`MAX_SUGGESTIONS`], `unknown` for a comment
/// of another pull request, `no_suggestion`, `suggestion_outdated`, `suggestions_overlap`); `Conflict`
/// `not_open`, `head_deleted`, `head_changed` (the head moved while it was read) and what the commit
/// service refuses (protected branch).
pub async fn apply_suggestions(
    ctx: &Ctx,
    actor: &Actor,
    input: ApplySuggestions,
) -> Result<AppliedSuggestions, Error> {
    if input.comments.is_empty() {
        return Err(Error::invalid("comments", codes::REQUIRED));
    }
    if input.comments.len() > MAX_SUGGESTIONS {
        return Err(Error::invalid("comments", codes::OUT_OF_RANGE));
    }
    let mut resolver = access::Resolver::new(ctx, actor);
    let (_granted, row, pull) = read_pull(ctx, &mut resolver, &input.pull).await?;
    require_open(&row, &pull)?;
    if pull.head_deleted {
        return Err(Error::conflict(pull_codes::HEAD_DELETED));
    }
    let head_repo = pull.head_repository_id.unwrap_or(pull.repository_id);
    let head = pull.head_commit.clone();

    // Plan: the lines each comment replaces, per file.
    let mut plans: BTreeMap<String, Vec<Planned>> = BTreeMap::new();
    let mut seen = Vec::new();
    for id in &input.comments {
        if seen.contains(id) {
            continue;
        }
        seen.push(*id);
        let comment = store::get_comment(ctx.store().reader(), row.id, *id)
            .await?
            .filter(|c| !c.pending || Some(c.author_id) == Some(actor.user_id()))
            .ok_or_else(|| Error::invalid("comments", codes::UNKNOWN))?;
        if comment.pending {
            return Err(Error::invalid("comments", codes::UNKNOWN));
        }
        let text = suggestion_of(&comment.body)
            .ok_or_else(|| Error::invalid("comments", suggestion_codes::NO_SUGGESTION))?;
        let thread = store::get_thread(ctx.store().reader(), row.id, comment.thread_id)
            .await?
            .ok_or_else(|| Error::invalid("comments", codes::UNKNOWN))?;
        if thread.side != "new" {
            return Err(Error::invalid("comments", suggestion_codes::NO_SUGGESTION));
        }
        if thread.outdated || thread.anchor_commit != head {
            return Err(Error::invalid("comments", suggestion_codes::SUGGESTION_OUTDATED));
        }
        let start = usize::try_from(thread.start_line).unwrap_or(0);
        let end = usize::try_from(thread.end_line).unwrap_or(0);
        if start == 0 || end < start {
            return Err(Error::invalid("comments", suggestion_codes::SUGGESTION_OUTDATED));
        }
        plans
            .entry(thread.path.clone())
            .or_default()
            .push(Planned { start, end, text });
    }

    // Read every file once and rebuild it from the bottom up.
    let mut files = Vec::new();
    let mut names = Vec::new();
    for (path, mut list) in plans {
        list.sort_by_key(|p| p.start);
        if list.windows(2).any(|w| w[1].start <= w[0].end) {
            return Err(Error::invalid("comments", suggestion_codes::SUGGESTIONS_OVERLAP));
        }
        let file = code::read_file(
            ctx,
            actor,
            ReadFile {
                repo: RepoRef::Id(head_repo),
                rev: Some(head.clone()),
                path: path.clone(),
                lines: None,
                max_bytes: Some(code::MAX_TEXT_BYTES),
            },
        )
        .await?;
        let text = match (&file.kind, &file.encoding, file.truncated, file.text) {
            (ContentKind::Text, Some(TextEncoding::Utf8), false, Some(text)) => text,
            _ => return Err(Error::invalid("comments", suggestion_codes::SUGGESTION_OUTDATED)),
        };
        let mut parts: Vec<String> = text.split_inclusive('\n').map(str::to_owned).collect();
        if list.last().is_some_and(|p| p.end > parts.len()) {
            return Err(Error::invalid("comments", suggestion_codes::SUGGESTION_OUTDATED));
        }
        for plan in list.iter().rev() {
            let last = &parts[plan.end - 1];
            let crlf = last.ends_with("\r\n");
            let had_newline = last.ends_with('\n');
            let eol = if crlf { "\r\n" } else { "\n" };
            let mut replacement: Vec<String> = plan.text.iter().map(|l| format!("{l}{eol}")).collect();
            if !had_newline && let Some(l) = replacement.last_mut() {
                // The replaced range ended the file without a newline: the new text does as well.
                l.truncate(l.len() - eol.len());
            }
            parts.splice(plan.start - 1..plan.end, replacement);
        }
        names.push(path.clone());
        files.push(FileOp::Write {
            path,
            content: FileData::Text(parts.concat()),
            mode: None,
            expect: ExpectedFile::Blob(file.id),
        });
    }

    let applied = input
        .comments
        .iter()
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    let message = input.message.filter(|m| !m.trim().is_empty()).unwrap_or_else(|| {
        if applied == 1 {
            "Apply suggestion".to_owned()
        } else {
            "Apply suggestions from code review".to_owned()
        }
    });
    let outcome = code_write::commit_files(
        ctx,
        actor,
        CommitFiles {
            repo: RepoRef::Id(head_repo),
            branch: pull.head_branch.clone(),
            create_branch: false,
            start: None,
            expected_tip: Some(head),
            files,
            message,
            signoff: false,
            allow_empty: false,
        },
    )
    .await?;
    match outcome {
        CommitOutcome::Committed(done) => Ok(AppliedSuggestions {
            commit: done.commit,
            applied,
            files: names,
        }),
        CommitOutcome::Conflicts(_) => Err(Error::conflict(pull_codes::HEAD_CHANGED)),
    }
}

#[cfg(test)]
mod tests {
    use super::suggestion_of;

    #[test]
    fn the_first_suggestion_block_is_read() {
        let body = "Use this:\n```suggestion\nlet x = 1;\n  y\n```\nand\n```suggestion\nno\n```";
        assert_eq!(
            suggestion_of(body),
            Some(vec!["let x = 1;".to_owned(), "  y".to_owned()])
        );
        assert_eq!(suggestion_of("```suggestion\n```"), Some(Vec::new()));
        assert_eq!(
            suggestion_of("````suggestion\n```\ninner\n```\n````"),
            Some(vec!["```".to_owned(), "inner".to_owned(), "```".to_owned()])
        );
        assert_eq!(suggestion_of("```rust\nx\n```"), None);
        assert_eq!(suggestion_of("plain"), None);
        assert_eq!(
            suggestion_of("```suggestion\nopen"),
            Some(vec!["open".to_owned()])
        );
    }
}
