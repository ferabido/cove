//! Receiving pushes: the callbacks of the library's `receive-pack` as a trait without ferabido types (E06.5).
//!
//! `ferabido::serve::receive_pack` calls [`ferabido::serve::ReceiveHooks`] at the places where git runs hook
//! scripts. The server never runs scripts; it implements [`PushHooks`] (in `cove-core`, where the rules
//! are) and [`RepoStorage::receive_pack`](crate::RepoStorage::receive_pack) adapts it to the library.
//!
//! The callbacks are **synchronous** and run on the blocking thread of the serving lane. An implementation
//! that needs async work (the database) bridges it with `tokio::runtime::Handle::block_on` on that
//! thread, which is allowed there and never blocks an async worker.

use std::sync::Arc;

use ferabido::serve::{
    HookContext, HookUpdate, HookVerdict, ProcReceiveOk, ProcReceiveOutcome, ReceiveHooks,
};

use crate::ObjectId;

/// One reference a push changes. `None` stands for "does not exist": `old` of a creation, `new` of a
/// deletion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefUpdate {
    /// The full reference name as the client sent it (`refs/heads/main`).
    pub name: String,
    /// The value before the push.
    pub old: Option<ObjectId>,
    /// The value after the push.
    pub new: Option<ObjectId>,
}

impl RefUpdate {
    fn from_hook(update: &HookUpdate) -> RefUpdate {
        let some = |id: ferabido::ObjectId| (!id.is_null()).then(|| ObjectId::from_ferabido(id));
        RefUpdate {
            name: update.name.clone(),
            old: some(update.old),
            new: some(update.new),
        }
    }

    /// The branch name for a name below `refs/heads/`.
    #[must_use]
    pub fn branch(&self) -> Option<&str> {
        self.name.strip_prefix("refs/heads/")
    }
}

/// What a callback can see and say.
pub struct PushContext<'a> {
    /// The push options the client sent (`git push -o`).
    pub push_options: &'a [String],
    hook: &'a HookContext<'a>,
    repo: &'a ferabido::Repository,
}

impl PushContext<'_> {
    /// The blobs the push brings that are larger than `limit` bytes, with their sizes (E14.14): objects in
    /// the quarantine that the repository did not have before, so a large file that was pushed under an
    /// earlier, higher limit does not block pushes that only build on it. At most `most` are returned.
    ///
    /// # Errors
    /// `GitError::Library` when the objects cannot be listed.
    pub fn new_blobs_larger_than(
        &self,
        limit: u64,
        most: usize,
    ) -> Result<Vec<(ObjectId, u64)>, crate::GitError> {
        let all = self
            .hook
            .objects
            .all_objects_unordered()
            .map_err(|e| crate::GitError::Library(e.to_string()))?;
        let mut found = Vec::new();
        for (id, header) in all {
            let header = match header {
                Some(header) => header,
                None => match self.hook.objects.header(&id) {
                    Ok(Some(header)) => header,
                    _ => continue,
                },
            };
            if header.size > limit && format!("{:?}", header.kind) == "Blob" && !self.repo.exists(&id) {
                found.push((ObjectId::from_ferabido(id), header.size));
                if found.len() >= most {
                    break;
                }
            }
        }
        Ok(found)
    }

    /// The paths of the files a push changes on the way to `new`: for every commit `old` does not reach (a
    /// commit the repository already had is not looked at), the files that differ from its first parent,
    /// as `a/b/c`, without duplicates. At most `max_commits` commits and `max_paths` paths are looked at;
    /// `truncated` says that the limit was hit (E19.3, locks).
    ///
    /// # Errors
    /// `GitError::Library` when an object cannot be read.
    pub fn changed_paths(
        &self,
        old: Option<&ObjectId>,
        new: &ObjectId,
        max_commits: usize,
        max_paths: usize,
    ) -> Result<ChangedPaths, crate::GitError> {
        let lib = |e: &dyn std::fmt::Display| crate::GitError::Library(e.to_string());
        let mut result = ChangedPaths::default();
        let mut paths = std::collections::BTreeSet::new();
        let mut seen = std::collections::HashSet::new();
        let mut queue = vec![new.0];
        let mut commits = 0;
        while let Some(id) = queue.pop() {
            if !seen.insert(id) || old.is_some_and(|o| o.0 == id) {
                continue;
            }
            // A commit the repository had before the push is history, not part of the push (the repository's
            // own objects do not include the quarantine).
            if self.repo.exists(&id) {
                continue;
            }
            if commits >= max_commits {
                result.truncated = true;
                break;
            }
            commits += 1;
            let Some(raw) = self.hook.objects.read(&id).map_err(|e| lib(&e))? else {
                continue;
            };
            let (tree, parents) = parse_commit(&raw.data);
            let Some(tree) = tree.and_then(|t| ferabido::ObjectId::from_hex_any(t.as_bytes()).ok()) else {
                continue;
            };
            let parent_tree = match parents
                .first()
                .and_then(|p| ferabido::ObjectId::from_hex_any(p.as_bytes()).ok())
            {
                Some(parent) => self
                    .hook
                    .objects
                    .read(&parent)
                    .map_err(|e| lib(&e))?
                    .and_then(|raw| parse_commit(&raw.data).0)
                    .and_then(|t| ferabido::ObjectId::from_hex_any(t.as_bytes()).ok()),
                None => None,
            };
            for parent in &parents {
                if let Ok(parent) = ferabido::ObjectId::from_hex_any(parent.as_bytes()) {
                    queue.push(parent);
                }
            }
            let mut budget = max_paths * 4 + 1000;
            self.diff_trees(parent_tree, Some(tree), "", &mut paths, max_paths, &mut budget, 0)?;
            if paths.len() >= max_paths || budget == 0 {
                result.truncated = true;
                break;
            }
        }
        result.paths = paths.into_iter().collect();
        Ok(result)
    }

    #[allow(clippy::too_many_arguments)]
    fn diff_trees(
        &self,
        a: Option<ferabido::ObjectId>,
        b: Option<ferabido::ObjectId>,
        prefix: &str,
        out: &mut std::collections::BTreeSet<String>,
        max_paths: usize,
        budget: &mut usize,
        depth: usize,
    ) -> Result<(), crate::GitError> {
        if a == b || depth > 64 || out.len() >= max_paths || *budget == 0 {
            return Ok(());
        }
        *budget -= 1;
        let lib = |e: &dyn std::fmt::Display| crate::GitError::Library(e.to_string());
        let read = |id: Option<ferabido::ObjectId>| -> Result<Vec<TreeEntry>, crate::GitError> {
            match id {
                Some(id) => Ok(self
                    .hook
                    .objects
                    .read(&id)
                    .map_err(|e| lib(&e))?
                    .map(|raw| parse_tree(&raw.data, id.as_bytes().len()))
                    .unwrap_or_default()),
                None => Ok(Vec::new()),
            }
        };
        let (left, right) = (read(a)?, read(b)?);
        let mut names: Vec<&[u8]> = left
            .iter()
            .chain(right.iter())
            .map(|e| e.name.as_slice())
            .collect();
        names.sort_unstable();
        names.dedup();
        for name in names {
            let l = left.iter().find(|e| e.name == name);
            let r = right.iter().find(|e| e.name == name);
            if l.map(|e| (&e.id, e.is_tree)) == r.map(|e| (&e.id, e.is_tree)) {
                continue;
            }
            let path = if prefix.is_empty() {
                String::from_utf8_lossy(name).into_owned()
            } else {
                format!("{prefix}/{}", String::from_utf8_lossy(name))
            };
            let tree_of = |e: Option<&TreeEntry>| {
                e.filter(|e| e.is_tree)
                    .and_then(|e| ferabido::ObjectId::from_bytes_any(&e.id).ok())
            };
            if l.is_some_and(|e| e.is_tree) || r.is_some_and(|e| e.is_tree) {
                self.diff_trees(tree_of(l), tree_of(r), &path, out, max_paths, budget, depth + 1)?;
            }
            // A file on either side (also where a directory replaced a file or the other way round).
            if l.is_some_and(|e| !e.is_tree) || r.is_some_and(|e| !e.is_tree) {
                out.insert(path);
            }
        }
        Ok(())
    }

    /// Whether `ancestor` is reachable from `descendant` in the objects of the push (the quarantine and the
    /// repository): `false` for a force push. A commit that is missing counts as not reachable.
    #[must_use]
    pub fn is_ancestor(&self, ancestor: &ObjectId, descendant: &ObjectId) -> bool {
        if ancestor == descendant {
            return true;
        }
        let shallow = std::collections::HashSet::new();
        ferabido_ingest::unreached(self.hook.objects, &[ancestor.0], &[descendant.0], &shallow)
            .is_ok_and(|unreached| unreached.is_empty())
    }

    /// The commits a push brings that are not reachable from `old` or from any other reference of the
    /// repository (newest first, at most `most`), with their signatures (E20.7). Read from the push's
    /// objects (still in quarantine). `truncated` is true when there are more.
    ///
    /// # Errors
    /// `GitError::Library` when the walk or a read fails.
    pub fn new_commit_signatures(
        &self,
        old: Option<&ObjectId>,
        new: &ObjectId,
        most: usize,
    ) -> Result<(Vec<crate::signature::SignedObject>, bool), crate::GitError> {
        let lib = |e: String| crate::GitError::Library(e);
        let mut known: Vec<ferabido::ObjectId> = old.map(|o| vec![o.0]).unwrap_or_default();
        if old.is_none() {
            // A new reference: everything the repository has is known; cap the list.
            let refs = self.repo.references("refs/").map_err(|e| lib(e.to_string()))?;
            for reference in refs.take(5000) {
                if let Some(id) = reference.id {
                    known.push(id);
                }
            }
        }
        let shallow = std::collections::HashSet::new();
        let mut ids = ferabido_ingest::unreached(self.hook.objects, &[new.0], &known, &shallow)
            .map_err(|e| lib(e.to_string()))?;
        let truncated = ids.len() > most;
        ids.truncate(most);
        let hash = self.repo.object_format();
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let Some(raw) = self.hook.objects.read(&id).map_err(|e| lib(e.to_string()))? else {
                continue;
            };
            let committer = header_email(&raw.data, b"committer ");
            let author = header_email(&raw.data, b"author ");
            out.push(crate::signature::SignedObject {
                id: id.to_string(),
                kind: crate::signature::SignedKind::Commit,
                signature: crate::signature::split_raw_commit(hash, &raw.data),
                committer_email: committer,
                author_email: author,
            });
        }
        Ok((out, truncated))
    }

    /// Sends a line to the pushing user; git shows it as `remote: <text>`.
    pub fn message(&self, text: &str) {
        self.hook.message(text);
    }
}

/// The address in the `author` or `committer` header of a raw commit (empty when there is none).
fn header_email(data: &[u8], name: &[u8]) -> String {
    for line in data.split(|&b| b == b'\n') {
        if line.is_empty() {
            break;
        }
        if let Some(rest) = line.strip_prefix(name) {
            let start = rest.iter().position(|&b| b == b'<').map_or(0, |i| i + 1);
            let end = rest.iter().rposition(|&b| b == b'>').unwrap_or(rest.len());
            if start <= end {
                return String::from_utf8_lossy(&rest[start..end]).into_owned();
            }
        }
    }
    String::new()
}

/// What [`PushContext::changed_paths`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChangedPaths {
    /// The paths, sorted.
    pub paths: Vec<String>,
    /// A limit was hit: there may be more.
    pub truncated: bool,
}

struct TreeEntry {
    name: Vec<u8>,
    id: Vec<u8>,
    is_tree: bool,
}

/// The tree and the parents (hex) of a raw commit.
fn parse_commit(data: &[u8]) -> (Option<String>, Vec<String>) {
    let mut tree = None;
    let mut parents = Vec::new();
    for line in data.split(|b| *b == b'\n') {
        if line.is_empty() {
            break;
        }
        if let Some(rest) = line.strip_prefix(b"tree ") {
            tree = Some(String::from_utf8_lossy(rest).into_owned());
        } else if let Some(rest) = line.strip_prefix(b"parent ") {
            parents.push(String::from_utf8_lossy(rest).into_owned());
        }
    }
    (tree, parents)
}

/// The entries of a raw tree: `<mode> <name>\0<id>` with ids of `hash_len` bytes.
fn parse_tree(data: &[u8], hash_len: usize) -> Vec<TreeEntry> {
    let mut entries = Vec::new();
    let mut rest = data;
    while let Some(space) = rest.iter().position(|b| *b == b' ') {
        let mode = &rest[..space];
        let after = &rest[space + 1..];
        let Some(nul) = after.iter().position(|b| *b == 0) else {
            break;
        };
        let name = &after[..nul];
        let id_start = nul + 1;
        if after.len() < id_start + hash_len {
            break;
        }
        entries.push(TreeEntry {
            name: name.to_vec(),
            id: after[id_start..id_start + hash_len].to_vec(),
            is_tree: mode == b"40000",
        });
        rest = &after[id_start + hash_len..];
    }
    entries
}

/// The verdict of `pre_receive`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushVerdict {
    /// Go on.
    Accept,
    /// Refuse the whole push; the text reaches the client (`remote: <text>`), nothing is stored.
    Refuse(String),
}

/// The callbacks of a push, for one request (the implementation knows who pushes and where). Every
/// method accepts by default.
pub trait PushHooks: Send + Sync + 'static {
    /// Before anything is stored permanently, with every reference of the push. A refusal refuses the
    /// whole push.
    fn pre_receive(&self, ctx: &PushContext<'_>, updates: &[RefUpdate]) -> PushVerdict {
        let _ = (ctx, updates);
        PushVerdict::Accept
    }

    /// After the references changed (only those that did); the status report to the client follows.
    fn post_receive(&self, ctx: &PushContext<'_>, updates: &[RefUpdate]) {
        let _ = (ctx, updates);
    }

    /// Whether this implementation takes the commands on references below `refs/for/` (the AGit flow,
    /// [`PushHooks::proc_receive`]). Without it a push to such a reference is refused.
    fn has_proc_receive(&self) -> bool {
        false
    }

    /// The commands on references below `refs/for/`, after `pre_receive` accepted and the objects were
    /// stored (they are readable through the repository); none of these references is stored by the
    /// library. One outcome per command, in order.
    fn proc_receive(&self, ctx: &PushContext<'_>, commands: &[RefUpdate]) -> Vec<ProcOutcome> {
        let _ = ctx;
        commands.iter().map(|_| ProcOutcome::FallThrough).collect()
    }
}

/// The answer of [`PushHooks::proc_receive`] for one command (E02.15, the AGit flow).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcOutcome {
    /// The command was handled: the reference named by the client is not stored, the hook did what it wants
    /// with it. The client is told `ok`, with the fields below as `report-status-v2` options.
    Handled(ProcHandled),
    /// The command is refused; the text is the reason the client reads (`ng <ref> <reason>`).
    Refused(String),
    /// Not handled: the reference is applied as an ordinary one.
    FallThrough,
}

/// What a handled command reports ([`ProcOutcome::Handled`]); object ids are hexadecimal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProcHandled {
    /// The reference the hook actually changed (`refs/pull/3/head`), shown to the client instead of the
    /// one it pushed.
    pub refname: Option<String>,
    /// Its old value.
    pub old: Option<String>,
    /// Its new value.
    pub new: Option<String>,
    /// The change was not a fast-forward.
    pub forced: bool,
}

/// Hooks that accept everything.
#[derive(Debug, Clone, Copy, Default)]
pub struct AcceptAll;

impl PushHooks for AcceptAll {}

/// Adapts [`PushHooks`] to the library's callbacks.
pub(crate) struct Adapter {
    pub(crate) hooks: Arc<dyn PushHooks>,
    pub(crate) repo: Arc<ferabido::Repository>,
}

fn convert(updates: &[HookUpdate]) -> Vec<RefUpdate> {
    updates.iter().map(RefUpdate::from_hook).collect()
}

impl ReceiveHooks for Adapter {
    fn pre_receive(&self, ctx: &HookContext<'_>, updates: &[HookUpdate]) -> HookVerdict {
        let context = PushContext {
            push_options: ctx.push_options,
            hook: ctx,
            repo: &self.repo,
        };
        match self.hooks.pre_receive(&context, &convert(updates)) {
            PushVerdict::Accept => HookVerdict::Accept,
            PushVerdict::Refuse(text) => {
                ctx.message(&text);
                HookVerdict::Refuse
            }
        }
    }

    fn has_proc_receive(&self) -> bool {
        self.hooks.has_proc_receive()
    }

    fn proc_receive(&self, ctx: &HookContext<'_>, commands: &[HookUpdate]) -> Vec<ProcReceiveOutcome> {
        let context = PushContext {
            push_options: ctx.push_options,
            hook: ctx,
            repo: &self.repo,
        };
        let parse = |hex: &str| ferabido::ObjectId::from_hex(self.repo.object_format(), hex.as_bytes()).ok();
        self.hooks
            .proc_receive(&context, &convert(commands))
            .into_iter()
            .map(|outcome| match outcome {
                ProcOutcome::Handled(handled) => {
                    let mut ok = ProcReceiveOk::new();
                    if let Some(name) = handled.refname {
                        ok = ok.refname(name);
                    }
                    if let Some(old) = handled.old.as_deref().and_then(parse) {
                        ok = ok.old(old);
                    }
                    if let Some(new) = handled.new.as_deref().and_then(parse) {
                        ok = ok.new_oid(new);
                    }
                    if handled.forced {
                        ok = ok.forced();
                    }
                    ProcReceiveOutcome::Ok(ok)
                }
                ProcOutcome::Refused(reason) => ProcReceiveOutcome::Ng(reason),
                ProcOutcome::FallThrough => ProcReceiveOutcome::FallThrough,
            })
            .collect()
    }

    fn post_receive(&self, ctx: &HookContext<'_>, updates: &[HookUpdate]) {
        let context = PushContext {
            push_options: ctx.push_options,
            hook: ctx,
            repo: &self.repo,
        };
        self.hooks.post_receive(&context, &convert(updates));
    }
}
