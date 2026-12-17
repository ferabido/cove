//! The history of a wiki page (E17.3): its revisions, the comparison of two of them, and the revert.
//!
//! The wiki is a git repository, so a revision is a commit that changed the page's file; the log follows
//! renames. A revert does not rewrite anything: it commits the old text of the page as a new commit.

use cove_git::code::{DiffBase, DiffDetail, DiffRequest, LogQuery, LogResume, Whitespace};
use cove_git::write::FileChange;
use serde::{Deserialize, Serialize};

use super::names;
use super::read::read_page;
use super::write::{WriteFailure, commit, expect_of, publish};
use super::{
    WikiRevision, WriteResult, authorize_read, authorize_write, git_error, is_commit_id, key, message_or,
    revision_arg,
};
use crate::actor::Actor;
use crate::code::DiffFile;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, codes as base_codes};
use crate::events::WikiChangeKind;
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::RepoRef;

const LIST: &str = "wiki_history";
/// The most files, diff lines and lines of one hunk a comparison returns.
const MAX_FILES: usize = 4;
const MAX_LINES: usize = 5000;
const MAX_HUNK_LINES: usize = 2000;
/// The longest list of commit ids a cursor may carry.
const MAX_IDS: usize = 256;

/// Input of [`history`].
#[derive(Clone, Debug)]
pub struct ListRevisions {
    /// The repository.
    pub repo: RepoRef,
    /// The page name as typed.
    pub name: String,
    /// The page of revisions.
    pub page: PageRequest,
}

/// Input of [`compare_revisions`].
#[derive(Clone, Debug)]
pub struct CompareRevisions {
    /// The repository.
    pub repo: RepoRef,
    /// The page name as typed.
    pub name: String,
    /// The older commit; the parent of `to` when absent (a first revision compares with nothing).
    pub from: Option<String>,
    /// The newer commit; `HEAD` when absent.
    pub to: Option<String>,
}

/// The difference of a page between two revisions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct WikiComparison {
    /// The page name.
    pub name: String,
    /// The older commit (hexadecimal); `None` for the empty tree.
    pub from: Option<String>,
    /// The newer commit.
    pub to: String,
    /// The change of the page's file (renames included); `None` when the page is the same in both.
    pub file: Option<DiffFile>,
}

impl WikiComparison {
    /// The change as unified diff text (the hunks of the page's file), empty when nothing changed.
    pub fn unified(&self) -> String {
        use crate::code::LineKind;
        let mut out = String::new();
        for hunk in self.file.iter().filter_map(|f| f.hunks.as_ref()).flatten() {
            let heading = if hunk.heading.is_empty() {
                String::new()
            } else {
                format!(" {}", hunk.heading)
            };
            out.push_str(&format!(
                "@@ -{},{} +{},{} @@{heading}\n",
                hunk.old_start, hunk.old_lines, hunk.new_start, hunk.new_lines
            ));
            for line in &hunk.lines {
                match line.kind {
                    LineKind::Context => out.push(' '),
                    LineKind::Addition => out.push('+'),
                    LineKind::Deletion => out.push('-'),
                    LineKind::NoNewline => out.push('\\'),
                }
                out.push_str(&line.text);
                out.push('\n');
            }
        }
        out
    }
}

/// Input of [`revert_page`].
#[derive(Clone, Debug)]
pub struct RevertPage {
    /// The repository.
    pub repo: RepoRef,
    /// The page name as typed.
    pub name: String,
    /// The commit whose text of the page is restored.
    pub revision: String,
    /// The commit message; `Revert page 'x' to abc1234` when absent.
    pub message: Option<String>,
    /// The `sha` of the current page the caller saw: the revert is refused (`page_changed`) when the page
    /// is another blob now.
    pub expected_sha: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Resume {
    /// The page, so a cursor of another page is refused.
    n: String,
    fr: Vec<String>,
    ex: Vec<String>,
    se: Vec<String>,
    p: Option<String>,
}

fn hex_list(list: &[String]) -> bool {
    list.len() <= MAX_IDS && list.iter().all(|id| is_commit_id(id))
}

/// The revisions of a page, newest first, one page at a time. The page may be deleted by now: its
/// revisions are still listed.
///
/// Errors: as [`super::list_pages`]; `NotFound` when the wiki never had such a page; `Invalid` on `name`
/// and `cursor`.
pub async fn history(ctx: &Ctx, actor: &Actor, input: ListRevisions) -> Result<Page<WikiRevision>, Error> {
    let granted = authorize_read(ctx, actor, &input.repo).await?;
    let repo = granted.row().id;
    let name = names::canonical_name(&input.name).map_err(|code| Error::invalid("name", code))?;
    if !ctx.repos().exists(key(repo)) {
        return Err(Error::NotFound);
    }
    let first = input.page.cursor.is_none();
    let resume = match &input.page.cursor {
        Some(cursor) => {
            let r: Resume = cursor.decode(LIST)?;
            if r.n != name || !hex_list(&r.fr) || !hex_list(&r.ex) || !hex_list(&r.se) || r.fr.is_empty() {
                return Err(Error::invalid("cursor", base_codes::INVALID));
            }
            Some(LogResume {
                frontier: r.fr,
                exclude: r.ex,
                seen: r.se,
                path: r.p,
            })
        }
        None => None,
    };
    let log = ctx
        .repos()
        .log(
            key(repo),
            LogQuery {
                rev: "HEAD".to_owned(),
                resume,
                path: Some(names::file_path(&name)),
                follow: true,
                limit: input.page.limit() as usize,
                ..LogQuery::default()
            },
            library_deadline(super::GIT_TIMEOUT),
        )
        .await
        .map_err(|e| git_error(repo, "read the history of a wiki page", e))?;
    if first && log.items.is_empty() {
        return Err(Error::NotFound);
    }
    let next_cursor = log.next.map(|next| {
        Cursor::encode(
            LIST,
            &Resume {
                n: name.clone(),
                fr: next.frontier,
                ex: next.exclude,
                se: next.seen,
                p: next.path,
            },
        )
    });
    Ok(Page {
        items: log.items.iter().map(WikiRevision::of).collect(),
        next_cursor,
    })
}

/// A commit id the caller named: a hexadecimal id or `HEAD`, never a branch or a path.
fn commit_arg(value: Option<&str>, field: &'static str) -> Result<String, Error> {
    revision_arg(value).map_err(|_| Error::invalid(field, base_codes::INVALID))
}

/// Compares a page between two revisions of the wiki.
///
/// Errors: as [`history`]; `Invalid` on `from` and `to`; `NotFound` for a commit that does not exist.
pub async fn compare_revisions(
    ctx: &Ctx,
    actor: &Actor,
    input: CompareRevisions,
) -> Result<WikiComparison, Error> {
    let granted = authorize_read(ctx, actor, &input.repo).await?;
    let repo = granted.row().id;
    let name = names::canonical_name(&input.name).map_err(|code| Error::invalid("name", code))?;
    let to = commit_arg(input.to.as_deref(), "to")?;
    let old = match input.from.as_deref().map(str::trim).filter(|f| !f.is_empty()) {
        Some(from) => DiffBase::Revision(commit_arg(Some(from), "from")?),
        None => DiffBase::Parent(0),
    };
    if !ctx.repos().exists(key(repo)) {
        return Err(Error::NotFound);
    }
    let path = names::file_path(&name);
    let result = ctx
        .repos()
        .diff(
            key(repo),
            DiffRequest {
                old,
                new: to,
                paths: vec![path],
                renames: true,
                copies: false,
                whitespace: Whitespace::Exact,
                ignore_blank_lines: false,
                context: 3,
                detail: DiffDetail::Hunks,
                after: None,
                files: MAX_FILES,
                max_lines: MAX_LINES,
                max_hunk_lines: MAX_HUNK_LINES,
                totals: false,
                totals_budget: std::time::Duration::from_secs(1),
            },
            library_deadline(super::GIT_TIMEOUT),
        )
        .await
        .map_err(|e| git_error(repo, "compare a wiki page", e))?;
    Ok(WikiComparison {
        name,
        from: result.old.map(|o| o.to_hex()),
        to: result.new.to_hex(),
        file: result.files.into_iter().next().map(Into::into),
    })
}

/// Restores the text a page had at `revision` as a new commit (the history keeps everything). A page that
/// was deleted since is created again. When the text is the same already, nothing is committed (`commit`
/// is absent).
///
/// Errors: as [`super::write_page`]; `NotFound` when the page did not exist at `revision`; `Invalid` on
/// `revision` (it must be a commit id) and when the old text was cut because it is too large.
pub async fn revert_page(ctx: &Ctx, actor: &Actor, input: RevertPage) -> Result<WriteResult, Error> {
    let granted = authorize_write(ctx, actor, &input.repo).await?;
    let repo = granted.row().id;
    let name = names::canonical_name(&input.name).map_err(|code| Error::invalid("name", code))?;
    let revision = input.revision.trim().to_ascii_lowercase();
    if !is_commit_id(&revision) {
        return Err(Error::invalid("revision", base_codes::INVALID));
    }
    if let Some(sha) = &input.expected_sha {
        if !is_commit_id(sha) || sha.len() < 40 {
            return Err(Error::invalid("expected_sha", base_codes::INVALID));
        }
    }
    if !ctx.repos().exists(key(repo)) {
        return Err(Error::NotFound);
    }
    let old = read_page(ctx, repo, &name, &revision)
        .await?
        .ok_or(Error::NotFound)?;
    if old.truncated {
        return Err(Error::invalid("revision", base_codes::TOO_LARGE));
    }
    let current = read_page(ctx, repo, &name, "HEAD").await?;
    let expect = match &current {
        Some(_) => expect_of(&input.expected_sha),
        None => cove_git::write::Expect::Absent,
    };
    let short: String = revision.chars().take(7).collect();
    let message = message_or(
        input.message.as_deref(),
        format!("Revert page '{}' to {short}", names::display_name(&name)),
    )?;
    let done = commit(
        ctx,
        actor,
        repo,
        vec![FileChange::Write {
            path: names::file_path(&name),
            content: old.content.into_bytes(),
            mode: None,
            expect,
        }],
        message,
    )
    .await
    .map_err(WriteFailure::into_error)?;
    let commit_id = done.as_ref().map(|d| d.commit.to_hex());
    if let Some(id) = &commit_id {
        publish(
            ctx,
            actor,
            repo,
            WikiChangeKind::PageReverted,
            Some(&name),
            Some(&old.revision),
            Some(id),
        )
        .await;
    }
    let page = read_page(ctx, repo, &name, "HEAD")
        .await?
        .ok_or(Error::Internal)?;
    Ok(WriteResult {
        page,
        commit: commit_id,
    })
}
