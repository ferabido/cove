//! Atom and RSS feeds (E17.9) of users, organizations and repositories: the activity of a user or an
//! organization, and the commits, releases and issues of a repository. Developer documentation:
//! `docs/dev/activity.md`, section "Feeds".
//!
//! The services return a [`Feed`] of what the actor may see (the same permission checks as the lists they
//! are built from: private repositories and private activity stay out); [`render_atom`] and [`render_rss`]
//! turn it into XML. Feed texts are in English: feed readers show them without the site's language.

mod xml;

use cove_store::Timestamp;

use crate::actor::Actor;
use crate::code::{ListCommits, list_commits};
use crate::ctx::Ctx;
use crate::error::Error;
use crate::issues::{IssueQuery, StateFilter, list_issues};
use crate::orgs::OrgRef;
use crate::releases::{Drafts, ListReleases, list_releases};
use crate::repos::RepoRef;
use crate::users::UserRef;
use crate::{PageRequest, activity};

pub use xml::{render_atom, render_rss};

/// The most entries of a feed.
pub const ENTRIES: u32 = 30;

/// One entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// A stable unique id (an IRI).
    pub id: String,
    /// The title (user content in parts).
    pub title: String,
    /// The absolute URL of the page the entry is about.
    pub link: String,
    /// The author's name.
    pub author: Option<String>,
    /// When it happened or last changed.
    pub updated: Timestamp,
    /// Plain text (user content), empty when none.
    pub summary: String,
}

/// A feed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Feed {
    /// The title.
    pub title: String,
    /// A short description.
    pub subtitle: String,
    /// The absolute URL of the page the feed belongs to.
    pub link: String,
    /// The absolute URL of the feed itself.
    pub self_link: String,
    /// A stable unique id (an IRI).
    pub id: String,
    /// The newest entry's time, or the time of the request for an empty feed.
    pub updated: Timestamp,
    /// The entries, newest first.
    pub entries: Vec<Entry>,
}

fn first_page() -> PageRequest {
    PageRequest::first().with_limit(ENTRIES)
}

fn updated_of(ctx: &Ctx, entries: &[Entry]) -> Timestamp {
    entries
        .iter()
        .map(|e| e.updated)
        .max()
        .unwrap_or_else(|| ctx.now())
}

fn words(kind: &str) -> String {
    kind.replace('_', " ")
}

fn activity_entries(base: &str, items: Vec<activity::Activity>) -> Vec<Entry> {
    items
        .into_iter()
        .map(|a| {
            let repo = format!("{}/{}", a.repository.owner, a.repository.name);
            let (title, link) = match &a.thread {
                Some(t) => (
                    format!(
                        "{} {} in {repo}: #{} {}",
                        a.actor.name,
                        words(a.kind.as_str()),
                        t.number,
                        t.title
                    ),
                    format!("{base}/{repo}/issues/{}", t.number),
                ),
                None => (
                    format!("{} {} in {repo}", a.actor.name, words(a.kind.as_str())),
                    format!("{base}/{repo}"),
                ),
            };
            Entry {
                id: format!("tag:ferabido-cove,2026:activity:{}", a.id),
                title,
                link,
                author: Some(a.actor.name.clone()),
                updated: a.at,
                summary: a.ref_name.unwrap_or_default(),
            }
        })
        .collect()
}

/// The feed of the activity of a user or an organization called `name`, as the actor may see it.
///
/// Errors: `NotFound` when neither exists or the actor may not see it.
pub async fn account_feed(ctx: &Ctx, actor: &Actor, name: &str) -> Result<Feed, Error> {
    let base = ctx.base_url();
    let filter = activity::ActivityFilter::default();
    let items = match activity::list_user_activity(
        ctx,
        actor,
        UserRef::Name(name.to_owned()),
        filter.clone(),
        first_page(),
    )
    .await
    {
        Ok(page) => page.items,
        Err(Error::NotFound) => {
            activity::list_organization_activity(
                ctx,
                actor,
                OrgRef::Name(name.to_owned()),
                filter,
                first_page(),
            )
            .await?
            .items
        }
        Err(e) => return Err(e),
    };
    let entries = activity_entries(&base, items);
    Ok(Feed {
        title: format!("Activity of {name}"),
        subtitle: format!("What {name} did, as far as you may see it"),
        link: format!("{base}/{name}"),
        self_link: format!("{base}/-/feeds/{name}.atom"),
        id: format!("tag:ferabido-cove,2026:account:{}", name.to_lowercase()),
        updated: updated_of(ctx, &entries),
        entries,
    })
}

fn repo_feed(ctx: &Ctx, full: &str, what: &str, path: &str, entries: Vec<Entry>) -> Feed {
    let base = ctx.base_url();
    Feed {
        title: format!("{what} of {full}"),
        subtitle: format!("{what} of the repository {full}"),
        link: format!("{base}/{full}"),
        self_link: format!("{base}/{full}/feeds/{path}.atom"),
        id: format!("tag:ferabido-cove,2026:repository:{}:{path}", full.to_lowercase()),
        updated: updated_of(ctx, &entries),
        entries,
    }
}

fn full_name(repo: &RepoRef, fallback: &str) -> String {
    match repo {
        RepoRef::Name { owner, name } => format!("{owner}/{name}"),
        _ => fallback.to_owned(),
    }
}

/// The newest commits of the default branch (or of `branch`) of a repository the actor may read.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn commits_feed(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    branch: Option<String>,
) -> Result<Feed, Error> {
    let base = ctx.base_url();
    let full = full_name(&repo, "repository");
    let default_branch = branch.is_none();
    let mut input = ListCommits::new(repo, branch.map(|b| format!("refs/heads/{b}")));
    input.page = first_page();
    let list = match list_commits(ctx, actor, input).await {
        Ok(list) => list.commits.items,
        // A repository without commits has an empty feed (the read check passed).
        Err(Error::NotFound | Error::Invalid { .. })
            if default_branch && is_empty_history(ctx, actor, &full).await =>
        {
            Vec::new()
        }
        Err(e) => return Err(e),
    };
    let entries = list
        .into_iter()
        .map(|c| Entry {
            id: format!("tag:ferabido-cove,2026:commit:{}", c.id),
            title: c.summary.clone(),
            link: format!("{base}/{full}/commit/{}", c.id),
            author: Some(c.author.name.clone()),
            updated: Timestamp::from_unix_millis(c.committer.time.unwrap_or(0).saturating_mul(1000)),
            summary: c.message.clone().unwrap_or_default(),
        })
        .collect::<Vec<_>>();
    Ok(repo_feed(ctx, &full, "Commits", "commits", entries))
}

async fn is_empty_history(ctx: &Ctx, actor: &Actor, full: &str) -> bool {
    let Some((owner, name)) = full.split_once('/') else {
        return false;
    };
    crate::repos::get_repository(ctx, actor, RepoRef::name(owner, name))
        .await
        .is_ok()
}

/// The newest published releases of a repository the actor may read.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn releases_feed(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<Feed, Error> {
    let base = ctx.base_url();
    let full = full_name(&repo, "repository");
    let page = list_releases(
        ctx,
        actor,
        ListReleases {
            repo,
            drafts: Drafts::Hide,
            prerelease: None,
            page: first_page(),
        },
    )
    .await?;
    let entries = page
        .items
        .into_iter()
        .map(|r| Entry {
            id: format!("tag:ferabido-cove,2026:release:{}", r.id.get()),
            title: if r.title.is_empty() {
                r.tag_name.clone()
            } else {
                r.title.clone()
            },
            link: format!("{base}{}", r.page_path(&full)),
            author: r.author.as_ref().map(|a| a.name.clone()),
            updated: r.published_at.unwrap_or(r.created_at),
            summary: r.body.clone(),
        })
        .collect::<Vec<_>>();
    Ok(repo_feed(ctx, &full, "Releases", "releases", entries))
}

/// The newest issues (open and closed, by last change) of a repository the actor may read.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn issues_feed(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<Feed, Error> {
    let base = ctx.base_url();
    let full = full_name(&repo, "repository");
    let query = IssueQuery {
        repo: Some(repo),
        state: StateFilter::All,
        sort: crate::issues::IssueSort::Updated,
        ..Default::default()
    };
    let page = list_issues(ctx, actor, query, first_page()).await?;
    let entries = page
        .items
        .into_iter()
        .map(|l| Entry {
            id: format!("tag:ferabido-cove,2026:issue:{}", l.issue.id.get()),
            title: format!("#{} {}", l.issue.number, l.issue.title),
            link: format!("{base}/{full}/issues/{}", l.issue.number),
            author: l.issue.author.as_ref().map(|a| a.name.clone()),
            updated: l.issue.updated_at,
            summary: l.issue.body.clone(),
        })
        .collect::<Vec<_>>();
    Ok(repo_feed(ctx, &full, "Issues", "issues", entries))
}
