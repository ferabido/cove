//! Branches and tags with their distance from the default branch (E07.1).

use crate::code::{check_cancel, lossy, rev};
use crate::executor::Deadline;
use crate::{GitError, ObjectId, RepoKey, RepoStorage};

/// Which references to list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RefKind {
    /// `refs/heads/`.
    Branch,
    /// `refs/tags/`.
    Tag,
}

impl RefKind {
    fn prefix(self) -> &'static str {
        match self {
            RefKind::Branch => "refs/heads/",
            RefKind::Tag => "refs/tags/",
        }
    }
}

/// How far a commit is from the base: commits it has that the base has not, and the other way round.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Divergence {
    /// Commits of the reference the base does not have.
    pub ahead: u64,
    /// Commits of the base the reference does not have.
    pub behind: u64,
}

/// A page request for [`RepoStorage::list_references`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListReferences {
    /// Branches or tags.
    pub kind: RefKind,
    /// Continue after this short name (the name of the last item of the previous page): names are listed
    /// in byte order, so this is a keyset cursor.
    pub after: Option<String>,
    /// Only names that contain this text (case-sensitive).
    pub contains: Option<String>,
    /// The page size (at least 1).
    pub limit: usize,
    /// Compute ahead/behind against the base branch for the items of the page.
    pub divergence: bool,
    /// The base branch (short name); `None`: the branch `HEAD` points at. Without a base (an unborn
    /// `HEAD`, an unknown name) no divergence is computed.
    pub base: Option<String>,
}

impl ListReferences {
    /// The first page of `kind` with `limit` items, no divergence.
    #[must_use]
    pub fn new(kind: RefKind, limit: usize) -> ListReferences {
        ListReferences {
            kind,
            after: None,
            contains: None,
            limit,
            divergence: false,
            base: None,
        }
    }
}

/// What an annotated tag says about itself (its tag object, one level).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagAnnotation {
    /// The message, without a trailing signature block, cut at [`TAG_MESSAGE_BYTES`].
    pub message: String,
    /// The message was cut.
    pub truncated: bool,
    /// The tagger's name; none for the tags of very old versions of git.
    pub tagger: Option<String>,
    /// The tagger's time, Unix seconds.
    pub tagger_time: Option<i64>,
}

/// The longest tag message returned in a list.
pub const TAG_MESSAGE_BYTES: usize = 2048;

/// One branch or tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceEntry {
    /// The short name (`feature/x`, `v1.0`).
    pub name: String,
    /// The full name (`refs/heads/feature/x`).
    pub full_name: String,
    /// The commit it leads to (an annotated tag is peeled).
    pub commit: ObjectId,
    /// The tag object of an annotated tag.
    pub tag_object: Option<ObjectId>,
    /// The message and tagger of an annotated tag.
    pub annotation: Option<TagAnnotation>,
    /// The committer time of the commit, Unix seconds.
    pub commit_time: Option<i64>,
    /// The first line of the commit message.
    pub summary: String,
    /// The author's name of the commit.
    pub author: String,
    /// Whether this is the base (default) branch.
    pub is_default: bool,
    /// The distance from the base, when asked for and a base exists.
    pub divergence: Option<Divergence>,
}

/// A page of references.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceList {
    /// The items in byte order of their names.
    pub items: Vec<ReferenceEntry>,
    /// There are more items after the last one.
    pub has_more: bool,
    /// The short name of the base branch the divergence was computed against, if any.
    pub base: Option<String>,
}

impl RepoStorage {
    /// Lists the branches or tags of repository `id`, a page at a time in byte order of the names, with
    /// the commit each leads to and, on request, ahead/behind against the default branch (one shared
    /// walk for the page: [`ferabido::Repository::ahead_behind_many`]). Tags that do not lead to a commit
    /// are left out.
    ///
    /// # Errors
    /// [`GitError::NotFound`], [`GitError::DeadlineExceeded`], [`GitError::Cancelled`],
    /// [`GitError::Closed`], [`GitError::Library`].
    pub async fn list_references(
        &self,
        id: impl Into<RepoKey>,
        request: ListReferences,
        deadline: impl Into<Deadline>,
    ) -> Result<ReferenceList, GitError> {
        let key = id.into();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "list_references",
                deadline,
                move |repo, cancel| list(repo, cancel, &request),
            )
            .await
    }
}

fn list(
    repo: &ferabido::Repository,
    cancel: &ferabido::Cancel,
    request: &ListReferences,
) -> Result<ReferenceList, GitError> {
    let prefix = request.kind.prefix();
    let limit = request.limit.max(1);
    let mut picked: Vec<(
        String,
        String,
        ferabido::ObjectId,
        Option<ferabido::ObjectId>,
        ferabido::ObjectId,
    )> = Vec::new();
    let mut has_more = false;
    let mut seen = 0u32;
    for reference in repo.references(prefix)? {
        seen = seen.wrapping_add(1);
        if seen.is_multiple_of(256) {
            check_cancel(cancel)?;
        }
        let full = lossy(&reference.name);
        let name = full.strip_prefix(prefix).unwrap_or(&full).to_owned();
        if let Some(after) = &request.after
            && name.as_bytes() <= after.as_bytes()
        {
            continue;
        }
        if let Some(text) = &request.contains
            && !name.contains(text.as_str())
        {
            continue;
        }
        let Some(target) = reference.id else { continue };
        let (commit, tag_object) = match repo.find_object(&target) {
            Ok(object) => match object.kind {
                ferabido::ObjectKind::Commit => (target, None),
                ferabido::ObjectKind::Tag => match peel_tag(repo, target)? {
                    Some(commit) => (commit, Some(target)),
                    None => continue,
                },
                _ => continue,
            },
            Err(ferabido::Error::ObjectNotFound { .. }) => continue,
            Err(e) => return Err(e.into()),
        };
        if picked.len() == limit {
            has_more = true;
            break;
        }
        picked.push((name, full, commit, tag_object, target));
    }
    check_cancel(cancel)?;

    let (base_name, base_commit) = if request.divergence {
        base_of(repo, request.base.as_deref())?
    } else {
        (None, None)
    };
    let divergences = match &base_commit {
        Some(base) if !picked.is_empty() => {
            let tips: Vec<String> = picked.iter().map(|p| p.2.to_hex()).collect();
            let counts = repo.ahead_behind_many(base.to_hex(), &tips, Some(cancel))?;
            counts
                .into_iter()
                .map(|d| {
                    Some(Divergence {
                        ahead: d.ahead,
                        behind: d.behind,
                    })
                })
                .collect()
        }
        _ => vec![None; picked.len()],
    };

    let mut items = Vec::with_capacity(picked.len());
    for ((name, full_name, commit, tag_object, _), divergence) in picked.into_iter().zip(divergences) {
        let parsed = repo.find_commit(&commit)?;
        let annotation = match tag_object {
            Some(id) => Some(annotation_of(repo, id)?),
            None => None,
        };
        let is_default = request.kind == RefKind::Branch && base_name.as_deref() == Some(name.as_str());
        items.push(ReferenceEntry {
            name,
            full_name,
            commit: ObjectId::from_ferabido(commit),
            tag_object: tag_object.map(ObjectId::from_ferabido),
            annotation,
            commit_time: parsed.committer.time.map(|t| t.seconds),
            summary: lossy(parsed.summary()),
            author: lossy(&parsed.author.name),
            is_default,
            divergence,
        });
    }
    Ok(ReferenceList {
        items,
        has_more,
        base: base_name,
    })
}

/// The message and tagger of the tag object `id`. A signature block at the end of the message (PGP or SSH)
/// is not part of the message.
fn annotation_of(repo: &ferabido::Repository, id: ferabido::ObjectId) -> Result<TagAnnotation, GitError> {
    let tag = repo.find_tag(&id)?;
    let mut message = lossy(&tag.message);
    for marker in ["-----BEGIN PGP SIGNATURE-----", "-----BEGIN SSH SIGNATURE-----"] {
        if let Some(at) = message.find(marker) {
            message.truncate(at);
        }
    }
    let mut message = message.trim_end().to_owned();
    let truncated = message.len() > TAG_MESSAGE_BYTES;
    if truncated {
        let mut end = TAG_MESSAGE_BYTES;
        while !message.is_char_boundary(end) {
            end -= 1;
        }
        message.truncate(end);
    }
    Ok(TagAnnotation {
        message,
        truncated,
        tagger: tag.tagger.as_ref().map(|t| lossy(&t.name)),
        tagger_time: tag.tagger.as_ref().and_then(|t| t.time.map(|t| t.seconds)),
    })
}

pub(super) fn peel_tag(
    repo: &ferabido::Repository,
    mut id: ferabido::ObjectId,
) -> Result<Option<ferabido::ObjectId>, GitError> {
    for _ in 0..16 {
        let tag = repo.find_tag(&id)?;
        match tag.target_kind {
            ferabido::ObjectKind::Commit => return Ok(Some(tag.target)),
            ferabido::ObjectKind::Tag => id = tag.target,
            _ => return Ok(None),
        }
    }
    Ok(None)
}

/// The base branch of a divergence: the named branch, or the one `HEAD` points at.
fn base_of(
    repo: &ferabido::Repository,
    name: Option<&str>,
) -> Result<(Option<String>, Option<ferabido::ObjectId>), GitError> {
    let short = match name {
        Some(name) => name.to_owned(),
        None => match repo.head()?.shorthand() {
            Some(short) => lossy(short),
            None => return Ok((None, None)),
        },
    };
    match rev::resolve(repo, &format!("refs/heads/{short}")) {
        Ok(found) => Ok((Some(short), Some(found.commit.0))),
        Err(GitError::RevisionNotFound) => Ok((None, None)),
        Err(e) => Err(e),
    }
}
