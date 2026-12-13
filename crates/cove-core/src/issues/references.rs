//! References between issues (E10.7): the text of an issue body or comment that mentions `#123` or
//! `owner/repo#123` (see `refs.rs` for what counts) adds a `referenced` entry to the timeline of the
//! target ([`TimelineEvent::Referenced`](super::TimelineEvent)).
//!
//! # Rules
//!
//! - **Who creates a reference:** only if the author of the text may read the issues (or pull requests)
//!   of the target's repository; otherwise the mention stays plain text and nothing is recorded, so
//!   writing `secret/repo#1` neither reveals nor creates anything.
//! - **Who sees it:** [`list_timeline`](super::list_timeline) shows a `referenced` entry only to actors
//!   who may read the source's repository (checked per page, with the ordinary access check). A reference
//!   from a private repository is invisible to everyone else, in the timeline and in any count; the entry
//!   has no side effect on the target (its `updated_at` and comment count do not move), so nothing else
//!   reveals it either.
//! - **One entry per source and target:** a body or comment that mentions the same issue twice, or is
//!   edited without dropping the mention, adds nothing. The body and each comment are separate sources.
//! - **Edits:** a mention added by an edit adds an entry; a mention removed by an edit removes its entry
//!   (the target's timeline stays true; adding the mention again adds a new entry). A mention the editor
//!   may not read is kept as it was: editing someone else's text never deletes what the editor cannot see.
//! - **Deleting a comment** deletes the entries its mentions made (foreign key cascade).
//! - A mention of the issue itself, of a number that does not exist, of a repository that does not exist
//!   or of an issues unit that is switched off is ignored. At most [`MAX_REFERENCES`] per text.
//!
//! Ported in spirit from Gitea (MIT), `services/issue/issue.go` and `models/issues/comment.go`
//! (`CommentTypeIssueRef`), which also records one comment per referenced issue and hides nothing; the
//! visibility rule and the removal on edit are our own.

use std::collections::BTreeMap;

use cove_store::ids::{CommentId, IssueId, RepoId};
use cove_store::issues::{self as store, IssueRow, NewReference, TimelineRow};

use super::refs::parse_references;
use super::{IssueKind, IssueUser, ReferenceSource, TimelineEntry, TimelineEvent};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::repos::RepoRef;
use crate::repos::access::{Db, Resolver, Wanted};
use crate::uow::UnitOfWork;

/// Brings the `referenced` entries of the text of `source` (its body, or its comment `comment`) in line
/// with `text`, inside the command.
pub(super) async fn sync(
    uow: &mut UnitOfWork,
    resolver: &mut Resolver<'_>,
    actor: &Actor,
    source: &IssueRow,
    comment: Option<CommentId>,
    text: &str,
) -> Result<(), Error> {
    // The targets the text names and whether the author may read them.
    let mut named: Vec<(IssueId, bool)> = Vec::new();
    for reference in parse_references(text) {
        let repo = match &reference.repo {
            None => RepoRef::Id(source.repository_id),
            Some((owner, name)) => RepoRef::name(owner.clone(), name.clone()),
        };
        let Some(row) = resolver.load(Db::Tx(uow.tx()), &repo).await? else {
            continue;
        };
        let Some(target) = store::get_by_number(uow.tx(), row.id, reference.number).await? else {
            continue;
        };
        if target.id == source.id || named.iter().any(|(id, _)| *id == target.id) {
            continue;
        }
        let unit = IssueKind::from_db(&target.kind)?.unit();
        let readable = match resolver
            .authorize(Db::Tx(uow.tx()), Some(row), Wanted::read(unit))
            .await
        {
            Ok(_) => true,
            Err(Error::NotFound | Error::Forbidden | Error::Unauthenticated) => false,
            Err(other) => return Err(other),
        };
        named.push((target.id, readable));
    }

    let existing = store::list_references_of(uow.tx(), source.id, comment).await?;
    for (entry, target) in &existing {
        if !named.iter().any(|(id, _)| id == target) {
            store::delete_entry(uow.tx(), *entry).await?;
        }
    }
    let now = uow.now();
    for (target, readable) in named {
        if readable && !existing.iter().any(|(_, id)| *id == target) {
            store::insert_reference(
                uow.tx(),
                &NewReference {
                    target,
                    source: source.id,
                    comment,
                    actor_id: actor.user_id(),
                    now,
                },
            )
            .await?;
        }
    }
    Ok(())
}

/// The sources of the `referenced` entries among `rows` whose repository the actor may read.
pub(super) async fn visible_sources(
    ctx: &Ctx,
    resolver: &mut Resolver<'_>,
    rows: &[TimelineRow],
) -> Result<BTreeMap<IssueId, ReferenceSource>, Error> {
    let ids: Vec<IssueId> = rows.iter().filter_map(|row| row.ref_issue_id).collect();
    let mut visible = BTreeMap::new();
    if ids.is_empty() {
        return Ok(visible);
    }
    let mut allowed: BTreeMap<RepoId, bool> = BTreeMap::new();
    for source in store::sources(ctx.store().reader(), &ids).await? {
        let kind = IssueKind::from_db(&source.kind)?;
        let key = source.repository_id;
        let readable = match allowed.get(&key) {
            Some(readable) => *readable,
            None => {
                let repo = resolver
                    .load(Db::Reader(ctx.store()), &RepoRef::Id(source.repository_id))
                    .await?;
                let readable = match resolver
                    .authorize(Db::Reader(ctx.store()), repo, Wanted::read(kind.unit()))
                    .await
                {
                    Ok(_) => true,
                    Err(Error::NotFound | Error::Forbidden | Error::Unauthenticated) => false,
                    Err(other) => return Err(other),
                };
                // The unit of a pull request can differ from that of an issue: remember per kind.
                if kind == IssueKind::Issue {
                    allowed.insert(key, readable);
                }
                readable
            }
        };
        if readable {
            visible.insert(
                source.id,
                ReferenceSource {
                    issue: source.id,
                    owner: source.owner_name,
                    repository: source.repository_name,
                    number: source.number,
                    kind,
                    title: source.title,
                    comment: None,
                },
            );
        }
    }
    Ok(visible)
}

/// The entry of a `referenced` row, or `None` when the actor may not read its source.
pub(super) fn referenced_entry(
    row: TimelineRow,
    sources: &BTreeMap<IssueId, ReferenceSource>,
) -> Result<Option<TimelineEntry>, Error> {
    let Some(source) = row.ref_issue_id.and_then(|id| sources.get(&id)) else {
        return Ok(None);
    };
    Ok(Some(TimelineEntry {
        id: row.id,
        actor: IssueUser::of(row.actor_id, row.actor_name, row.actor_display_name),
        created_at: row.created_at,
        event: TimelineEvent::Referenced {
            source: ReferenceSource {
                comment: row.ref_comment_id,
                ..source.clone()
            },
        },
    }))
}
