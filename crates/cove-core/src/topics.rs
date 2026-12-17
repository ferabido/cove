//! Repository topics (E17.7): short lowercase words that describe a repository, and discovery by topic.
//! Developer documentation: `docs/dev/activity.md`.
//!
//! | Function | Who may |
//! |---|---|
//! | [`list_repository_topics`] | whoever may read the repository |
//! | [`set_repository_topics`] | whoever may change the repository's settings (admin access); replaces the whole list |
//! | [`add_repository_topic`], [`remove_repository_topic`] | the same; add and remove one |
//! | [`search_topics`] | whoever may list repositories; counts only the repositories the actor may see |
//!
//! A topic is lowercase letters, digits and `-`, starts with a letter or digit and has at most
//! [`TOPIC_MAX_LEN`] characters (Gitea's rule); a repository has at most [`TOPICS_MAX`]. Input is trimmed and
//! lowercased and duplicates are dropped. The list of repositories of a topic is
//! `discovery::search_repositories` with `topic`.

use cove_store::topics::{self as store, Search};
use serde::Serialize;

use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::RepoRef;
use crate::repos::access::{self, Db, Wanted};

/// The longest topic.
pub const TOPIC_MAX_LEN: usize = 35;
/// The most topics of a repository.
pub const TOPICS_MAX: usize = 25;
const SEARCH_LIST: &str = "topics";

/// A topic and how many repositories the actor may see with it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Topic {
    /// The topic.
    pub name: String,
    /// The repositories with it that the actor may see.
    pub repositories: u64,
}

/// Normalizes and checks topics: trimmed, lowercase, unique, in the order given.
///
/// Errors: `Invalid` on `topics` (`too_long`: more than [`TOPICS_MAX`]; `invalid`: a topic breaks the rule).
pub fn normalize(topics: &[String]) -> Result<Vec<String>, Error> {
    let mut out: Vec<String> = Vec::new();
    for topic in topics {
        let topic = topic.trim().to_lowercase();
        let mut chars = topic.chars();
        let valid = topic.len() <= TOPIC_MAX_LEN
            && chars
                .next()
                .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !valid {
            return Err(Error::invalid("topics", codes::INVALID));
        }
        if !out.contains(&topic) {
            out.push(topic);
        }
    }
    if out.len() > TOPICS_MAX {
        return Err(Error::invalid("topics", codes::TOO_LONG));
    }
    Ok(out)
}

/// The topics of a repository, by name.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` as for reading the repository.
pub async fn list_repository_topics(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<Vec<String>, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::REPOSITORY)
        .await?;
    Ok(store::list(ctx.store().reader(), granted.row().id).await?)
}

/// Replaces the topics of a repository.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` as [`normalize`].
pub async fn set_repository_topics(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    topics: Vec<String>,
) -> Result<Vec<String>, Error> {
    let mut topics = normalize(&topics)?;
    topics.sort();
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Tx(uow.tx()), &repo).await?;
    let granted = resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::SETTINGS)
        .await?;
    let now = uow.now();
    store::replace(uow.tx(), granted.row().id, &topics, now).await?;
    uow.commit().await?;
    Ok(topics)
}

/// Adds one topic (nothing changes when the repository has it).
///
/// Errors: as [`set_repository_topics`]; `Invalid` on `topics` (`too_long`) when the list would be too long.
pub async fn add_repository_topic(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    topic: &str,
) -> Result<Vec<String>, Error> {
    let mut topics = list_repository_topics(ctx, actor, repo.clone()).await?;
    topics.push(topic.to_owned());
    set_repository_topics(ctx, actor, repo, topics).await
}

/// Removes one topic (nothing changes when the repository does not have it).
///
/// Errors: as [`set_repository_topics`].
pub async fn remove_repository_topic(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    topic: &str,
) -> Result<Vec<String>, Error> {
    let wanted = topic.trim().to_lowercase();
    let mut topics = list_repository_topics(ctx, actor, repo.clone()).await?;
    topics.retain(|t| *t != wanted);
    set_repository_topics(ctx, actor, repo, topics).await
}

/// The topics of the repositories the actor may see, by name, optionally those containing `text`.
///
/// Errors: `Unauthenticated`, `Forbidden`; `Invalid` on `text` (`too_long`) or `cursor`.
pub async fn search_topics(
    ctx: &Ctx,
    actor: &Actor,
    text: Option<&str>,
    page: PageRequest,
) -> Result<Page<Topic>, Error> {
    let resolver = access::Resolver::new(ctx, actor);
    let listing = resolver.listing()?;
    let text = text.map(|t| t.trim().to_lowercase()).filter(|t| !t.is_empty());
    if text.as_ref().is_some_and(|t| t.len() > TOPIC_MAX_LEN) {
        return Err(Error::invalid("text", codes::TOO_LONG));
    }
    let after: Option<String> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(SEARCH_LIST))
        .transpose()?;
    let limit = page.limit();
    let rows = store::search(
        ctx.store().reader(),
        &Search {
            visible: listing.visible,
            only: listing.only.as_deref(),
            text: text.as_deref(),
            after: after.as_deref(),
            limit: limit + 1,
        },
    )
    .await?;
    let items = rows
        .into_iter()
        .map(|row| {
            (
                row.topic.clone(),
                Topic {
                    name: row.topic,
                    repositories: u64::try_from(row.repositories).unwrap_or(0),
                },
            )
        })
        .collect::<Vec<_>>();
    Ok(Page::from_probe(
        items,
        limit,
        |(key, _)| Cursor::encode(SEARCH_LIST, key),
        |(_, item)| item,
    ))
}
