//! Searching the text of a wiki (E17.4): a plain-text, case-insensitive search over the page files at
//! `HEAD`, one hit per page with the first matching lines.

use std::time::Duration;

use cove_git::code::{SearchCode, SearchMode, SearchPosition};
use serde::{Deserialize, Serialize};

use super::names;
use super::{authorize_read, git_error, key};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, codes as base_codes};
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::RepoRef;

const LIST: &str = "wiki_search";
/// The longest query, in bytes.
pub const MAX_QUERY_BYTES: usize = 256;
/// Matching lines shown per page.
const LINES_PER_PAGE: usize = 3;
/// The most matching lines the library looks at per result page (a page of results has at most as many
/// hits as `limit`).
const MATCHES_PER_HIT: usize = 20;
const BUDGET: Duration = Duration::from_secs(5);

/// Input of [`search_pages`].
#[derive(Clone, Debug)]
pub struct SearchPages {
    /// The repository.
    pub repo: RepoRef,
    /// The text to look for (not a pattern).
    pub query: String,
    /// The page of hits.
    pub page: PageRequest,
}

/// A line of a page that contains the query.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct WikiMatch {
    /// The line number, from 1.
    pub line: u64,
    /// The text of the line (user content), cut when very long.
    pub text: String,
}

/// A page that contains the query.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct WikiHit {
    /// The page name.
    pub name: String,
    /// The title.
    pub title: String,
    /// How many lines of the page match.
    pub matches: usize,
    /// The first matching lines.
    pub lines: Vec<WikiMatch>,
}

#[derive(Serialize, Deserialize)]
struct Resume {
    /// The query, so a cursor of another search is refused.
    q: String,
    p: String,
    l: u64,
}

/// Searches the pages of a wiki for `query`, one hit per page in name order of the files. The special
/// pages are searched like the others (they are part of the wiki's text) but only listed under their
/// own names. A wiki that does not exist has no hits.
///
/// Errors: as [`super::list_pages`]; `Invalid` on `query` (`required`, `too_long`) and `cursor`.
pub async fn search_pages(ctx: &Ctx, actor: &Actor, input: SearchPages) -> Result<Page<WikiHit>, Error> {
    let granted = authorize_read(ctx, actor, &input.repo).await?;
    let repo = granted.row().id;
    let query = input.query.trim().to_owned();
    if query.is_empty() {
        return Err(Error::invalid("query", base_codes::REQUIRED));
    }
    if query.len() > MAX_QUERY_BYTES {
        return Err(Error::invalid("query", base_codes::TOO_LONG));
    }
    let after_position = match &input.page.cursor {
        Some(cursor) => {
            let r: Resume = cursor.decode(LIST)?;
            if r.q != query || r.p.len() > 1024 {
                return Err(Error::invalid("cursor", base_codes::INVALID));
            }
            Some(SearchPosition { path: r.p, line: r.l })
        }
        None => None,
    };
    if !ctx.repos().exists(key(repo)) {
        return Ok(Page {
            items: Vec::new(),
            next_cursor: None,
        });
    }
    let limit = input.page.limit() as usize;
    let result = ctx
        .repos()
        .search_code(
            key(repo),
            SearchCode {
                rev: "HEAD".to_owned(),
                pattern: query.clone(),
                mode: SearchMode::Fixed,
                case_sensitive: false,
                whole_word: false,
                under: String::new(),
                include: vec!["*.md".to_owned()],
                exclude: Vec::new(),
                before: 0,
                after: 0,
                after_position,
                max_matches: limit * MATCHES_PER_HIT,
                max_files: limit,
                max_bytes: 256 * 1024,
                max_line_bytes: 300,
                budget: BUDGET,
            },
            library_deadline(super::GIT_TIMEOUT),
        )
        .await
        .map_err(|e| match e {
            cove_git::GitError::NotFound => Error::NotFound,
            other => git_error(repo, "search a wiki", other),
        })?;
    let items = result
        .files
        .into_iter()
        .filter_map(|file| {
            let name = names::name_of_path(&file.path)?;
            Some(WikiHit {
                title: names::title_of(&name),
                matches: file.matches,
                lines: file
                    .lines
                    .into_iter()
                    .filter(|l| l.is_match)
                    .take(LINES_PER_PAGE)
                    .map(|l| WikiMatch {
                        line: l.number,
                        text: l.text,
                    })
                    .collect(),
                name,
            })
        })
        .collect();
    let next_cursor = result.next.map(|next| {
        Cursor::encode(
            LIST,
            &Resume {
                q: query.clone(),
                p: next.path,
                l: next.line,
            },
        )
    });
    Ok(Page { items, next_cursor })
}
