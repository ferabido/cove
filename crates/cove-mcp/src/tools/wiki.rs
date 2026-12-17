//! The `wiki` toolset (E17.1): the pages of a repository's wiki, over `cove_core::wiki`. The rules (who
//! may read and write, names, concurrency checks, commits) are in the service; the tools translate.
//! Page texts, titles and commit messages are user content and come back as delimited data.

use cove_core::repos::RepoRef;
use cove_core::wiki::{
    self, CompareRevisions, DeletePage, GetPage, ListPages, ListRevisions, RenamePage, RevertPage,
    SearchPages, WikiHit, WikiPage, WikiPageSummary, WikiRevision, WriteMode, WritePage, WriteResult,
};
use cove_core::{Access, PageRequest, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::shared::{RepositoryArg, check_confirm};

const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Repository)];
const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Repository)];

/// The most bytes of a page text a result carries.
const CONTENT_BYTES: usize = 16 * 1024;

/// `list_wiki_pages`.
pub const LIST_WIKI_PAGES: ToolSpec = ToolSpec {
    name: "list_wiki_pages",
    title: "List wiki pages",
    description: "List the pages of a repository's wiki by name, one page at a time, without their text. A wiki nobody wrote to has no pages. Names use dashes for spaces and slashes for folders; the sidebar and footer are not listed. Read a page with get_wiki_page.",
    toolset: "wiki",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `get_wiki_page`.
pub const GET_WIKI_PAGE: ToolSpec = ToolSpec {
    name: "get_wiki_page",
    title: "Get a wiki page",
    description: "Read one wiki page: its Markdown text, the sha to pass as expected_sha when you change it, and its last commit. Give revision (a commit id of the wiki) for an older text. Use name _Sidebar or _Footer for those pages. Long texts are cut (size tells the whole); clone the wiki with git for all of it.",
    toolset: "wiki",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `write_wiki_page`.
pub const WRITE_WIKI_PAGE: ToolSpec = ToolSpec {
    name: "write_wiki_page",
    title: "Write a wiki page",
    description: "Create a wiki page or replace its whole text, as one commit by you. Pass expected_sha (from get_wiki_page) to refuse the write when the page changed since you read it (conflict page_changed); create_only refuses an existing page (conflict page_exists). Link pages with [[Page]] or [[Text|Page]]. Needs write access to the wiki; a token needs write:repository.",
    toolset: "wiki",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `rename_wiki_page`.
pub const RENAME_WIKI_PAGE: ToolSpec = ToolSpec {
    name: "rename_wiki_page",
    title: "Rename a wiki page",
    description: "Rename or move a wiki page (a new name with a folder moves it), as one commit. Links to the old name in other pages are not changed. The new name must be free (conflict page_exists).",
    toolset: "wiki",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `delete_wiki_page`.
pub const DELETE_WIKI_PAGE: ToolSpec = ToolSpec {
    name: "delete_wiki_page",
    title: "Delete a wiki page",
    description: "Delete a wiki page as one commit. The page stays in the wiki's history. confirm must be the repository and page name as owner/name:Page-name.",
    toolset: "wiki",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `list_wiki_revisions`.
pub const LIST_WIKI_REVISIONS: ToolSpec = ToolSpec {
    name: "list_wiki_revisions",
    title: "List the revisions of a wiki page",
    description: "List the commits that changed a wiki page, newest first, one page at a time (renames are followed; a deleted page still has its revisions). Pass a commit as revision to get_wiki_page for its text, compare two with compare_wiki_revisions, restore one with revert_wiki_page.",
    toolset: "wiki",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `compare_wiki_revisions`.
pub const COMPARE_WIKI_REVISIONS: ToolSpec = ToolSpec {
    name: "compare_wiki_revisions",
    title: "Compare two revisions of a wiki page",
    description: "Show what changed in a wiki page between two commits as unified diff text. from defaults to the parent of to (a page's first revision compares with nothing), to to the current wiki. Commits come from list_wiki_revisions.",
    toolset: "wiki",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `revert_wiki_page`.
pub const REVERT_WIKI_PAGE: ToolSpec = ToolSpec {
    name: "revert_wiki_page",
    title: "Revert a wiki page",
    description: "Restore the text a wiki page had at an older commit, as a new commit by you (nothing is rewritten). A page deleted since is created again. Pass expected_sha (from get_wiki_page) to refuse when the page changed meanwhile. The same text commits nothing.",
    toolset: "wiki",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `search_wiki`.
pub const SEARCH_WIKI: ToolSpec = ToolSpec {
    name: "search_wiki",
    title: "Search a wiki",
    description: "Search the text of a repository's wiki for a phrase (plain text, not case sensitive). Returns one hit per page with its first matching lines and the line numbers, in file order, one page at a time. Read a hit with get_wiki_page.",
    toolset: "wiki",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(LIST_WIKI_PAGES, list_wiki_pages)
        .add(GET_WIKI_PAGE, get_wiki_page)
        .add(WRITE_WIKI_PAGE, write_wiki_page)
        .add(RENAME_WIKI_PAGE, rename_wiki_page)
        .add(DELETE_WIKI_PAGE, delete_wiki_page)
        .add(LIST_WIKI_REVISIONS, list_wiki_revisions)
        .add(COMPARE_WIKI_REVISIONS, compare_wiki_revisions)
        .add(REVERT_WIKI_PAGE, revert_wiki_page)
        .add(SEARCH_WIKI, search_wiki);
}

/// A page in a list.
#[derive(Debug, Serialize, JsonSchema)]
pub struct WikiPageItem {
    /// The name: the path without `.md`, dashes for spaces, slashes for folders. Pass it to the other
    /// tools.
    pub name: String,
    /// The title: the last part of the name with spaces (user content).
    pub title: Untrusted,
    /// The blob id of the text.
    pub sha: String,
    /// The size of the text in bytes.
    pub size: u64,
}

impl From<WikiPageSummary> for WikiPageItem {
    fn from(page: WikiPageSummary) -> Self {
        WikiPageItem {
            name: page.name,
            title: Untrusted::new(page.title),
            sha: page.sha,
            size: page.size,
        }
    }
}

/// The commit that last changed a page.
#[derive(Debug, Serialize, JsonSchema)]
pub struct RevisionView {
    /// The commit of the wiki (hexadecimal).
    pub commit: String,
    /// The first line of the message (user content).
    pub summary: Untrusted,
    /// The author's name (user content).
    pub author: Untrusted,
    /// When it was made (RFC 3339, UTC).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time: Option<String>,
}

impl From<WikiRevision> for RevisionView {
    fn from(r: WikiRevision) -> Self {
        RevisionView {
            commit: r.commit,
            summary: Untrusted::new(r.summary),
            author: Untrusted::new(r.author_name),
            time: r.time.map(|t| t.to_string()),
        }
    }
}

/// A wiki page.
#[derive(Debug, Serialize, JsonSchema)]
pub struct WikiPageView {
    /// The name.
    pub name: String,
    /// The title (user content).
    pub title: Untrusted,
    /// The Markdown text (user content), cut when long.
    pub content: Untrusted,
    /// The blob id of the text: pass it as expected_sha to change the page safely.
    pub sha: String,
    /// The size of the whole text in bytes.
    pub size: u64,
    /// The commit of the wiki the page was read at.
    pub revision: String,
    /// The last commit that changed the page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_revision: Option<RevisionView>,
    /// The path of the page on the instance.
    pub path: String,
}

impl ToolOutput for WikiPageView {}

fn page_view(page: WikiPage, full_name: &str) -> WikiPageView {
    WikiPageView {
        path: format!("/{full_name}/wiki/{}", page.name),
        title: Untrusted::new(page.title),
        content: Untrusted::bounded(&page.content, CONTENT_BYTES),
        sha: page.sha,
        size: page.size,
        revision: page.revision,
        last_revision: page.last_revision.map(RevisionView::from),
        name: page.name,
    }
}

async fn full_name(call: &ToolCall, repo: &RepoRef) -> Result<String, ToolError> {
    Ok(
        cove_core::repos::get_repository(call.ctx(), call.actor(), repo.clone())
            .await?
            .full_name,
    )
}

/// Input of `list_wiki_pages`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListWikiPagesInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most pages on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

async fn list_wiki_pages(
    call: ToolCall,
    input: ListWikiPagesInput,
) -> Result<Listing<WikiPageItem>, ToolError> {
    let repo = RepoRef::from(input.repository);
    call.page(
        input.cursor,
        input.limit,
        |page: PageRequest| {
            let repo = repo.clone();
            async {
                wiki::list_pages(call.ctx(), call.actor(), ListPages { repo, page })
                    .await
                    .map(|list| list.pages)
            }
        },
        WikiPageItem::from,
    )
    .await
}

/// Input of `get_wiki_page`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetWikiPageInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The page name from list_wiki_pages; spaces are read as dashes.
    pub name: String,
    /// A commit id of the wiki, for an older text of the page; the current one when omitted.
    #[serde(default)]
    pub revision: Option<String>,
}

async fn get_wiki_page(call: ToolCall, input: GetWikiPageInput) -> Result<WikiPageView, ToolError> {
    let repo = RepoRef::from(input.repository);
    let name = full_name(&call, &repo).await?;
    let page = wiki::get_page(
        call.ctx(),
        call.actor(),
        GetPage {
            repo,
            name: input.name,
            revision: input.revision,
        },
    )
    .await?;
    Ok(page_view(page, &name))
}

/// What a write tool did.
#[derive(Debug, Serialize, JsonSchema)]
pub struct WikiWriteOutput {
    /// The page as it is now (for a delete: as it was).
    pub page: WikiPageView,
    /// The commit that was made; absent when the text was the same and nothing was committed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
}

impl ToolOutput for WikiWriteOutput {}

fn write_output(done: WriteResult, full_name: &str) -> WikiWriteOutput {
    WikiWriteOutput {
        page: page_view(done.page, full_name),
        commit: done.commit,
    }
}

/// Input of `write_wiki_page`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WriteWikiPageInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The page name; a slash makes a folder, spaces are written as dashes.
    pub name: String,
    /// The whole Markdown text of the page.
    pub content: String,
    /// The commit message; a default is used when omitted.
    #[serde(default)]
    pub message: Option<String>,
    /// The sha from get_wiki_page the text is based on; the write is refused when the page changed since.
    #[serde(default)]
    pub expected_sha: Option<String>,
    /// Refuse when the page exists already.
    #[serde(default)]
    pub create_only: bool,
}

async fn write_wiki_page(call: ToolCall, input: WriteWikiPageInput) -> Result<WikiWriteOutput, ToolError> {
    let repo = RepoRef::from(input.repository);
    let done = wiki::write_page(
        call.ctx(),
        call.actor(),
        WritePage {
            repo: repo.clone(),
            name: input.name,
            content: input.content,
            message: input.message,
            expected_sha: input.expected_sha,
            mode: if input.create_only {
                WriteMode::Create
            } else {
                WriteMode::Upsert
            },
        },
    )
    .await?;
    Ok(write_output(done, &full_name(&call, &repo).await?))
}

/// Input of `rename_wiki_page`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RenameWikiPageInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The page name now.
    pub name: String,
    /// The new name.
    pub new_name: String,
    /// The commit message; a default is used when omitted.
    #[serde(default)]
    pub message: Option<String>,
    /// The sha from get_wiki_page; the rename is refused when the page changed since.
    #[serde(default)]
    pub expected_sha: Option<String>,
}

async fn rename_wiki_page(call: ToolCall, input: RenameWikiPageInput) -> Result<WikiWriteOutput, ToolError> {
    let repo = RepoRef::from(input.repository);
    let done = wiki::rename_page(
        call.ctx(),
        call.actor(),
        RenamePage {
            repo: repo.clone(),
            name: input.name,
            new_name: input.new_name,
            message: input.message,
            expected_sha: input.expected_sha,
        },
    )
    .await?;
    Ok(write_output(done, &full_name(&call, &repo).await?))
}

/// Input of `delete_wiki_page`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteWikiPageInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The page name.
    pub name: String,
    /// The repository and page name as owner/name:Page-name, to confirm what is deleted. A wrong value
    /// changes nothing.
    pub confirm: String,
    /// The commit message; a default is used when omitted.
    #[serde(default)]
    pub message: Option<String>,
    /// The sha from get_wiki_page; the delete is refused when the page changed since.
    #[serde(default)]
    pub expected_sha: Option<String>,
}

async fn delete_wiki_page(call: ToolCall, input: DeleteWikiPageInput) -> Result<WikiWriteOutput, ToolError> {
    let repo = RepoRef::from(input.repository);
    let full = full_name(&call, &repo).await?;
    let canonical = wiki::canonical_name(&input.name).map_err(|code| ToolError::invalid("name", code))?;
    let wanted = format!("{full}:{canonical}");
    // The name as the person typed it is accepted, spaces and dashes alike.
    let typed = input.confirm.trim().replace(' ', "-");
    check_confirm(&typed, &wanted)?;
    let done = wiki::delete_page(
        call.ctx(),
        call.actor(),
        DeletePage {
            repo,
            name: input.name,
            message: input.message,
            expected_sha: input.expected_sha,
        },
    )
    .await?;
    Ok(write_output(done, &full))
}

/// A revision in a list.
#[derive(Debug, Serialize, JsonSchema)]
pub struct RevisionItem {
    /// The commit of the wiki (hexadecimal).
    pub commit: String,
    /// The first line of the commit message (user content).
    pub summary: Untrusted,
    /// The author's name (user content).
    pub author: Untrusted,
    /// When it was made (RFC 3339, UTC).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time: Option<String>,
}

impl From<WikiRevision> for RevisionItem {
    fn from(r: WikiRevision) -> Self {
        RevisionItem {
            commit: r.commit,
            summary: Untrusted::new(r.summary),
            author: Untrusted::new(r.author_name),
            time: r.time.map(|t| t.to_string()),
        }
    }
}

/// Input of `list_wiki_revisions`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListWikiRevisionsInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The page name.
    pub name: String,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most revisions on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

async fn list_wiki_revisions(
    call: ToolCall,
    input: ListWikiRevisionsInput,
) -> Result<Listing<RevisionItem>, ToolError> {
    let repo = RepoRef::from(input.repository);
    let name = input.name;
    call.page(
        input.cursor,
        input.limit,
        |page: PageRequest| {
            let repo = repo.clone();
            let name = name.clone();
            async { wiki::history(call.ctx(), call.actor(), ListRevisions { repo, name, page }).await }
        },
        RevisionItem::from,
    )
    .await
}

/// Input of `compare_wiki_revisions`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompareWikiRevisionsInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The page name.
    pub name: String,
    /// The older commit; the parent of `to` when omitted.
    #[serde(default)]
    pub from: Option<String>,
    /// The newer commit; the current wiki (HEAD) when omitted.
    #[serde(default)]
    pub to: Option<String>,
}

/// What changed in a page.
#[derive(Debug, Serialize, JsonSchema)]
pub struct WikiComparisonView {
    /// The page name.
    pub name: String,
    /// The older commit; absent when the page is compared with nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// The newer commit.
    pub to: String,
    /// Lines added.
    pub insertions: usize,
    /// Lines removed.
    pub deletions: usize,
    /// The change as unified diff text (user content); empty when the page is the same in both.
    pub diff: Untrusted,
}

impl ToolOutput for WikiComparisonView {}

async fn compare_wiki_revisions(
    call: ToolCall,
    input: CompareWikiRevisionsInput,
) -> Result<WikiComparisonView, ToolError> {
    let compared = wiki::compare_revisions(
        call.ctx(),
        call.actor(),
        CompareRevisions {
            repo: RepoRef::from(input.repository),
            name: input.name,
            from: input.from,
            to: input.to,
        },
    )
    .await?;
    let (insertions, deletions) = compared
        .file
        .as_ref()
        .map_or((0, 0), |f| (f.insertions.unwrap_or(0), f.deletions.unwrap_or(0)));
    Ok(WikiComparisonView {
        diff: Untrusted::bounded(&compared.unified(), CONTENT_BYTES),
        name: compared.name,
        from: compared.from,
        to: compared.to,
        insertions,
        deletions,
    })
}

/// Input of `revert_wiki_page`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevertWikiPageInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The page name.
    pub name: String,
    /// The commit (from list_wiki_revisions) whose text of the page is restored.
    pub revision: String,
    /// The commit message; a default is used when omitted.
    #[serde(default)]
    pub message: Option<String>,
    /// The sha from get_wiki_page; the revert is refused when the page changed since.
    #[serde(default)]
    pub expected_sha: Option<String>,
}

async fn revert_wiki_page(call: ToolCall, input: RevertWikiPageInput) -> Result<WikiWriteOutput, ToolError> {
    let repo = RepoRef::from(input.repository);
    let done = wiki::revert_page(
        call.ctx(),
        call.actor(),
        RevertPage {
            repo: repo.clone(),
            name: input.name,
            revision: input.revision,
            message: input.message,
            expected_sha: input.expected_sha,
        },
    )
    .await?;
    Ok(write_output(done, &full_name(&call, &repo).await?))
}

/// A matching line.
#[derive(Debug, Serialize, JsonSchema)]
pub struct WikiMatchItem {
    /// The line number, from 1.
    pub line: u64,
    /// The text of the line (user content).
    pub text: Untrusted,
}

/// A page that contains the search text.
#[derive(Debug, Serialize, JsonSchema)]
pub struct WikiHitItem {
    /// The page name; pass it to get_wiki_page.
    pub name: String,
    /// The title (user content).
    pub title: Untrusted,
    /// How many lines of the page match.
    pub matches: usize,
    /// The first matching lines.
    pub lines: Vec<WikiMatchItem>,
}

impl From<WikiHit> for WikiHitItem {
    fn from(hit: WikiHit) -> Self {
        WikiHitItem {
            name: hit.name,
            title: Untrusted::new(hit.title),
            matches: hit.matches,
            lines: hit
                .lines
                .into_iter()
                .map(|l| WikiMatchItem {
                    line: l.line,
                    text: Untrusted::new(l.text),
                })
                .collect(),
        }
    }
}

/// Input of `search_wiki`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchWikiInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The text to look for, at most 256 bytes.
    pub query: String,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most pages on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

async fn search_wiki(call: ToolCall, input: SearchWikiInput) -> Result<Listing<WikiHitItem>, ToolError> {
    let repo = RepoRef::from(input.repository);
    let query = input.query;
    call.page(
        input.cursor,
        input.limit,
        |page: PageRequest| {
            let repo = repo.clone();
            let query = query.clone();
            async { wiki::search_pages(call.ctx(), call.actor(), SearchPages { repo, query, page }).await }
        },
        WikiHitItem::from,
    )
    .await
}
