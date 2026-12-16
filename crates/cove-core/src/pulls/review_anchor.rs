//! Placement of inline comments across pushes (E11.8).
//!
//! A thread is anchored to lines of one file at one commit: for the **new** side the head commit of
//! the pull request, for the **old** side its merge base. When the head (or the merge base) moves, every
//! thread that is not outdated is moved along:
//!
//! 1. The thread's own anchor commit is the starting point, not the previous head of the pull request,
//!    so a push whose tracking failed (or whose objects were collected meanwhile) does not lose anything:
//!    the next push maps from where the thread really is.
//! 2. One tree diff per pair `(anchor commit, new commit)` and 20 paths (`DiffBase::Revision`, no
//!    renames, no context, white space exact) gives, per file, the hunks as `(old_start, old_lines,
//!    new_start, new_lines)`. A tree diff does not care how the new head came to be: a normal push, a
//!    force push and a rebase all map the same way (a rebase onto a new base moves lines by the base's
//!    changes too, and the diff accounts for that).
//! 3. A line `L` of the old file maps through the hunks in order: lines before a hunk keep the offset so
//!    far; a line inside the old range of a hunk with `old_lines > 0` is **gone** (changed or deleted); a
//!    pure insertion (`old_lines = 0`, `old_start` the line it follows) shifts every line after
//!    `old_start`. The new line is `L` plus the sum of `new_lines - old_lines` of the hunks before it.
//! 4. A range `start..end` maps when **no** hunk with old lines touches it; the mapped range is
//!    `map(start)..map(end)` (lines inserted inside the range grow it). A single changed line inside
//!    the range makes the whole thread outdated.
//! 5. A file that is deleted, turned into a link or binary, or renamed (no rename detection: the old
//!    path shows as deleted) makes its threads outdated. A file the diff does not list is unchanged.
//! 6. An **outdated** thread keeps its last place (`start_line`, `end_line`, `anchor_commit`) and is not
//!    moved again; its code snapshot in the thread still shows what was commented.
//! 7. A commit that is not in the repository any more (force-pushed away and collected) makes the thread
//!    outdated; other errors (a deadline) leave the thread where it is, to be mapped by the next push.
//!
//! The moves are stored in the transaction that records the new tips (`reviews::on_head_moved`), each
//! guarded by the anchor commit it was computed from.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use cove_git::GitError;
use cove_git::code as git;
use cove_store::ids::{IssueId, RepoId, ReviewThreadId};
use cove_store::reviews::{self as store, ThreadRow};

use crate::code::GIT_TIMEOUT;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::Error;

/// The most threads of one pull request moved by one push; the rest keep their place until the next.
pub(crate) const MAX_MOVED: u32 = 1000;
/// Paths per diff call.
const PATHS_PER_DIFF: usize = 20;
/// Pages of one diff call followed.
const MAX_PAGES: usize = 50;

/// The line numbers of one hunk of a diff without context.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LineHunk {
    pub(crate) old_start: u32,
    pub(crate) old_lines: u32,
    pub(crate) new_start: u32,
    pub(crate) new_lines: u32,
}

/// Maps a line of the old file to the new file; `None`: the line is gone.
pub(crate) fn map_line(hunks: &[LineHunk], line: u32) -> Option<u32> {
    let mut delta: i64 = 0;
    for hunk in hunks {
        if hunk.old_lines == 0 {
            // A pure insertion after line `old_start`.
            if line <= hunk.old_start {
                break;
            }
            delta += i64::from(hunk.new_lines);
        } else {
            if line < hunk.old_start {
                break;
            }
            if line < hunk.old_start + hunk.old_lines {
                return None;
            }
            delta += i64::from(hunk.new_lines) - i64::from(hunk.old_lines);
        }
    }
    u32::try_from(i64::from(line) + delta).ok().filter(|n| *n >= 1)
}

/// Maps a range of lines; `None` when any line of it is gone.
pub(crate) fn map_range(hunks: &[LineHunk], start: u32, end: u32) -> Option<(u32, u32)> {
    let touched = hunks
        .iter()
        .any(|h| h.old_lines > 0 && h.old_start <= end && h.old_start + h.old_lines > start);
    if touched {
        return None;
    }
    Some((map_line(hunks, start)?, map_line(hunks, end)?))
}

/// What happened to one file between two commits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FileChange {
    /// Not in the diff.
    Unchanged,
    /// Changed: the hunks.
    Hunks(Vec<LineHunk>),
    /// Deleted, binary, a link or a submodule now.
    Gone,
}

/// Where a thread goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Moved {
    pub(crate) thread: ReviewThreadId,
    /// The anchor commit the move was computed from.
    pub(crate) expected: String,
    /// The commit the lines refer to now.
    pub(crate) commit: String,
    pub(crate) start: u32,
    pub(crate) end: u32,
    pub(crate) outdated: bool,
}

/// The changes of `paths` between the commits `old` and `new`.
pub(crate) async fn file_changes(
    ctx: &Ctx,
    repo: RepoId,
    old: &str,
    new: &str,
    paths: &[String],
) -> Result<HashMap<String, FileChange>, GitError> {
    let mut found: HashMap<String, FileChange> = HashMap::new();
    for chunk in paths.chunks(PATHS_PER_DIFF) {
        let mut after: Option<git::DiffPosition> = None;
        for _ in 0..MAX_PAGES {
            let result = ctx
                .repos()
                .diff(
                    repo.get(),
                    git::DiffRequest {
                        old: git::DiffBase::Revision(old.to_owned()),
                        new: new.to_owned(),
                        paths: chunk.to_vec(),
                        renames: false,
                        copies: false,
                        whitespace: git::Whitespace::Exact,
                        ignore_blank_lines: false,
                        context: 0,
                        detail: git::DiffDetail::Hunks,
                        after: after.take(),
                        files: 300,
                        max_lines: 20_000,
                        max_hunk_lines: 1,
                        totals: false,
                        totals_budget: std::time::Duration::ZERO,
                    },
                    library_deadline(GIT_TIMEOUT),
                )
                .await?;
            for file in result.files {
                let gone = file.binary
                    || matches!(
                        file.status,
                        git::FileStatus::Deleted | git::FileStatus::TypeChanged
                    );
                let entry = found
                    .entry(file.path.clone())
                    .or_insert_with(|| FileChange::Hunks(Vec::new()));
                if gone {
                    *entry = FileChange::Gone;
                    continue;
                }
                if let FileChange::Hunks(list) = entry {
                    for hunk in file.hunks.unwrap_or_default() {
                        list.push(LineHunk {
                            old_start: hunk.old_start,
                            old_lines: hunk.old_lines,
                            new_start: hunk.new_start,
                            new_lines: hunk.new_lines,
                        });
                    }
                }
            }
            match result.next {
                Some(next) => after = Some(next),
                None => break,
            }
        }
    }
    for change in found.values_mut() {
        if let FileChange::Hunks(list) = change {
            list.sort_by_key(|h| (h.old_start, h.old_lines));
        }
    }
    Ok(found)
}

/// Moves one thread by the changes of its file.
fn moved(thread: &ThreadRow, commit: &str, change: &FileChange) -> Moved {
    let (start, end) = (
        u32::try_from(thread.start_line).unwrap_or(1),
        u32::try_from(thread.end_line).unwrap_or(1),
    );
    let mapped = match change {
        FileChange::Unchanged => Some((start, end)),
        FileChange::Hunks(hunks) => map_range(hunks, start, end),
        FileChange::Gone => None,
    };
    Moved {
        thread: thread.id,
        expected: thread.anchor_commit.clone(),
        commit: commit.to_owned(),
        start: mapped.map_or(start, |m| m.0),
        end: mapped.map_or(end, |m| m.1),
        outdated: mapped.is_none(),
    }
}

/// Where the threads of a pull request go when its head is `head` and its merge base `merge_base`.
/// Never fails: a group it cannot compute stays where it is (and is logged), except a commit that is gone,
/// which makes the threads outdated.
pub(crate) async fn plan(
    ctx: &Ctx,
    repo: RepoId,
    issue: IssueId,
    head: &str,
    merge_base: Option<&str>,
) -> Vec<Moved> {
    let threads = match store::active_threads(ctx.store().reader(), issue, MAX_MOVED).await {
        Ok(threads) => threads,
        Err(e) => {
            tracing::error!(repo = %repo, error = %e, "cannot read the threads of a pull request");
            return Vec::new();
        }
    };
    // Groups by (from, to).
    let mut groups: BTreeMap<(String, String), Vec<&ThreadRow>> = BTreeMap::new();
    let mut plan = Vec::new();
    for thread in &threads {
        let target = if thread.side == "new" {
            Some(head)
        } else {
            merge_base
        };
        match target {
            Some(target) if target == thread.anchor_commit => {}
            Some(target) => groups
                .entry((thread.anchor_commit.clone(), target.to_owned()))
                .or_default()
                .push(thread),
            // No merge base: the old side has nothing to refer to.
            None => plan.push(Moved {
                thread: thread.id,
                expected: thread.anchor_commit.clone(),
                commit: thread.anchor_commit.clone(),
                start: u32::try_from(thread.start_line).unwrap_or(1),
                end: u32::try_from(thread.end_line).unwrap_or(1),
                outdated: true,
            }),
        }
    }
    for ((from, to), members) in groups {
        let paths: Vec<String> = members
            .iter()
            .map(|t| t.path.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        match file_changes(ctx, repo, &from, &to, &paths).await {
            Ok(changes) => {
                for thread in members {
                    let change = changes.get(&thread.path).unwrap_or(&FileChange::Unchanged);
                    plan.push(moved(thread, &to, change));
                }
            }
            Err(GitError::RevisionNotFound) => {
                for thread in members {
                    plan.push(moved(thread, &to, &FileChange::Gone));
                }
            }
            Err(e) => {
                tracing::warn!(repo = %repo, error = %e, "cannot move the threads of a pull request");
            }
        }
    }
    plan
}

/// Stores a plan; returns how many threads moved.
pub(crate) async fn apply(tx: &mut cove_store::WriteTx, plan: &[Moved]) -> Result<usize, Error> {
    let mut count = 0;
    for m in plan {
        if store::move_anchor(tx, m.thread, &m.expected, &m.commit, m.start, m.end, m.outdated).await? {
            count += 1;
        }
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(old_start: u32, old_lines: u32, new_start: u32, new_lines: u32) -> LineHunk {
        LineHunk {
            old_start,
            old_lines,
            new_start,
            new_lines,
        }
    }

    #[test]
    fn lines_before_and_after_a_change() {
        // Lines 3..=4 replaced by 3 lines.
        let hunks = [h(3, 2, 3, 3)];
        assert_eq!(map_line(&hunks, 1), Some(1));
        assert_eq!(map_line(&hunks, 2), Some(2));
        assert_eq!(map_line(&hunks, 3), None);
        assert_eq!(map_line(&hunks, 4), None);
        assert_eq!(map_line(&hunks, 5), Some(6));
    }

    #[test]
    fn insertion_shifts_the_lines_after_it() {
        // Two lines inserted after line 2.
        let hunks = [h(2, 0, 3, 2)];
        assert_eq!(map_line(&hunks, 2), Some(2));
        assert_eq!(map_line(&hunks, 3), Some(5));
        // At the start of the file.
        let hunks = [h(0, 0, 1, 1)];
        assert_eq!(map_line(&hunks, 1), Some(2));
    }

    #[test]
    fn deletion_and_several_hunks() {
        let hunks = [h(2, 1, 1, 0), h(6, 0, 6, 3), h(9, 2, 12, 1)];
        assert_eq!(map_line(&hunks, 1), Some(1));
        assert_eq!(map_line(&hunks, 2), None);
        assert_eq!(map_line(&hunks, 3), Some(2));
        assert_eq!(map_line(&hunks, 6), Some(5));
        assert_eq!(map_line(&hunks, 7), Some(9));
        assert_eq!(map_line(&hunks, 9), None);
        assert_eq!(map_line(&hunks, 11), Some(12));
    }

    #[test]
    fn ranges_need_every_line() {
        let hunks = [h(5, 1, 5, 1), h(10, 0, 11, 2)];
        assert_eq!(map_range(&hunks, 1, 4), Some((1, 4)));
        assert_eq!(map_range(&hunks, 4, 6), None);
        assert_eq!(map_range(&hunks, 6, 9), Some((6, 9)));
        // An insertion inside the range grows it.
        assert_eq!(map_range(&hunks, 8, 12), Some((8, 14)));
        assert_eq!(map_range(&[], 2, 3), Some((2, 3)));
    }
}
