//! The cache of open repository handles, keyed by repository id (docs/dev/git.md, "The cache").
//!
//! One `ferabido::Repository` per repository serves every thread: the handle is `Send + Sync`, keeps its
//! packs mapped and its caches warm. The cache is bounded and evicts the least recently used handle.
//! A handle in use by a running call stays alive until that call ends (it holds an `Arc`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use crate::{GitError, RepoKey, open_isolated};

/// A snapshot of the cache's counters ([`RepoCache::stats`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CacheStats {
    /// Lookups served by a handle that was already open.
    pub hits: u64,
    /// Lookups that opened the repository (successfully or not).
    pub misses: u64,
    /// Handles dropped from the cache: by [`RepoCache::evict`], [`RepoCache::clear`], the size bound or
    /// a changed path.
    pub evictions: u64,
    /// Handles in the cache now.
    pub entries: usize,
    /// The most handles the cache keeps.
    pub capacity: usize,
}

/// Open repository handles by repository id, bounded, least recently used out first.
///
/// Lookups happen inside the executor's blocking jobs (the typed operations of [`crate::RepoStorage`]);
/// from async code the cache is only told to forget a repository ([`RepoCache::evict`]) or asked for its
/// counters.
///
/// - **Open once.** Concurrent lookups of the same id wait for one open and share its handle.
/// - **Bound.** At most `capacity` handles; inserting one more drops the one used longest ago (a scan
///   over the entries, done only when a repository is opened, which costs far more).
/// - **Path check.** The entry remembers the path it was opened from; a lookup with another path (the
///   storage of the repository moved) drops the old handle and opens the new path.
/// - **Failures are not cached.** A failed open leaves no entry, so a repository created later is found.
pub struct RepoCache {
    capacity: usize,
    max_push_bytes: u64,
    state: Mutex<State>,
    hits: AtomicU64,
    misses: AtomicU64,
    evictions: AtomicU64,
}

#[derive(Default)]
struct State {
    entries: HashMap<RepoKey, Entry>,
    /// A logical clock: each lookup takes the next value, the entry keeps the value of its last use.
    clock: u64,
}

struct Entry {
    path: PathBuf,
    slot: Arc<Slot>,
    last_used: u64,
}

/// One repository's handle, opened by the first lookup; the others wait on `opening`.
#[derive(Default)]
struct Slot {
    repo: OnceLock<Arc<ferabido::Repository>>,
    opening: Mutex<()>,
}

impl std::fmt::Debug for RepoCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RepoCache")
            .field("stats", &self.stats())
            .finish_non_exhaustive()
    }
}

impl RepoCache {
    /// An empty cache for at most `capacity` handles (at least one).
    pub(crate) fn new(capacity: usize) -> RepoCache {
        RepoCache {
            capacity: capacity.max(1),
            max_push_bytes: 0,
            state: Mutex::new(State::default()),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            evictions: AtomicU64::new(0),
        }
    }

    /// Handles opened from now on refuse a push of more than `bytes` (`receive.maxInputSize`; 0: no limit).
    #[must_use]
    pub(crate) fn with_max_push_bytes(mut self, bytes: u64) -> RepoCache {
        self.max_push_bytes = bytes;
        self
    }

    /// The handle of repository `key` at `path`, opened isolated on a miss. Blocking (an open reads the
    /// repository's configuration): call it from a blocking job only.
    pub(crate) fn get(&self, key: RepoKey, path: &Path) -> Result<Arc<ferabido::Repository>, GitError> {
        let slot = self.slot(key, path);
        if let Some(repo) = slot.repo.get() {
            self.hits.fetch_add(1, Ordering::Relaxed);
            return Ok(Arc::clone(repo));
        }
        let _opening = slot.opening.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(repo) = slot.repo.get() {
            // Another lookup opened it while this one waited.
            self.hits.fetch_add(1, Ordering::Relaxed);
            return Ok(Arc::clone(repo));
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        match open_isolated(path, self.max_push_bytes) {
            Ok(repo) => Ok(Arc::clone(slot.repo.get_or_init(|| Arc::new(repo)))),
            Err(e) => {
                // Leave no entry behind, unless it was replaced meanwhile.
                let mut state = self.lock();
                if state
                    .entries
                    .get(&key)
                    .is_some_and(|entry| Arc::ptr_eq(&entry.slot, &slot))
                {
                    state.entries.remove(&key);
                }
                Err(e)
            }
        }
    }

    /// The slot of `key` for `path`, created (and the cache bounded) when there is none.
    fn slot(&self, key: RepoKey, path: &Path) -> Arc<Slot> {
        let mut state = self.lock();
        state.clock += 1;
        let now = state.clock;
        if let Some(entry) = state.entries.get_mut(&key) {
            if entry.path == path {
                entry.last_used = now;
                return Arc::clone(&entry.slot);
            }
            // The repository's storage moved: forget the handle of the old path.
            state.entries.remove(&key);
            self.evictions.fetch_add(1, Ordering::Relaxed);
        }
        while state.entries.len() >= self.capacity {
            let Some(oldest) = state
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| *key)
            else {
                break;
            };
            state.entries.remove(&oldest);
            self.evictions.fetch_add(1, Ordering::Relaxed);
        }
        let slot = Arc::new(Slot::default());
        state.entries.insert(
            key,
            Entry {
                path: path.to_path_buf(),
                slot: Arc::clone(&slot),
                last_used: now,
            },
        );
        slot
    }

    /// Forgets the handle of repository `key`; the next call opens the repository again. Call it when a
    /// repository is deleted, moved to the trash or its storage is replaced. Calls running with the old
    /// handle finish with it. Returns whether there was a handle.
    pub fn evict(&self, key: impl Into<RepoKey>) -> bool {
        let removed = self.lock().entries.remove(&key.into()).is_some();
        if removed {
            self.evictions.fetch_add(1, Ordering::Relaxed);
        }
        removed
    }

    /// Forgets every handle.
    pub fn clear(&self) {
        let removed = {
            let mut state = self.lock();
            let n = state.entries.len();
            state.entries.clear();
            n
        };
        self.evictions.fetch_add(removed as u64, Ordering::Relaxed);
    }

    /// Whether repository `key` has an entry.
    #[must_use]
    pub fn contains(&self, key: impl Into<RepoKey>) -> bool {
        self.lock().entries.contains_key(&key.into())
    }

    /// The number of entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.lock().entries.len()
    }

    /// Whether the cache holds no entry.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The most handles the cache keeps.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// The counters now.
    #[must_use]
    pub fn stats(&self) -> CacheStats {
        CacheStats {
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            evictions: self.evictions.load(Ordering::Relaxed),
            entries: self.len(),
            capacity: self.capacity,
        }
    }

    /// The state; a panic while it was held cannot leave it inconsistent (every change is one map
    /// operation), so a poisoned lock is used as it is.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GitRepo;

    fn repos(n: usize) -> (tempfile::TempDir, Vec<PathBuf>) {
        let dir = tempfile::tempdir().unwrap();
        let paths = (0..n)
            .map(|i| {
                let path = dir.path().join(format!("{i}.git"));
                GitRepo::init_bare(&path).unwrap();
                path
            })
            .collect();
        (dir, paths)
    }

    #[test]
    fn least_recently_used_handle_goes_first() {
        let (_dir, paths) = repos(3);
        let cache = RepoCache::new(2);
        cache.get(RepoKey(1), &paths[0]).unwrap();
        cache.get(RepoKey(2), &paths[1]).unwrap();
        // Use 1 again: 2 is now the oldest.
        cache.get(RepoKey(1), &paths[0]).unwrap();
        cache.get(RepoKey(3), &paths[2]).unwrap();
        assert!(cache.contains(1));
        assert!(!cache.contains(2));
        assert!(cache.contains(3));
        let stats = cache.stats();
        assert_eq!((stats.hits, stats.misses, stats.evictions), (1, 3, 1));
        assert_eq!((stats.entries, stats.capacity), (2, 2));
    }

    #[test]
    fn same_key_same_handle_until_evicted() {
        let (_dir, paths) = repos(1);
        let cache = RepoCache::new(4);
        let a = cache.get(RepoKey(7), &paths[0]).unwrap();
        let b = cache.get(RepoKey(7), &paths[0]).unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        assert!(cache.evict(7));
        assert!(!cache.evict(7), "a second eviction finds nothing");
        let c = cache.get(RepoKey(7), &paths[0]).unwrap();
        assert!(!Arc::ptr_eq(&a, &c), "an evicted handle is not reused");
    }

    #[test]
    fn a_changed_path_replaces_the_handle() {
        let (_dir, paths) = repos(2);
        let cache = RepoCache::new(4);
        let a = cache.get(RepoKey(1), &paths[0]).unwrap();
        let b = cache.get(RepoKey(1), &paths[1]).unwrap();
        assert!(!Arc::ptr_eq(&a, &b));
        assert_eq!(b.git_dir(), a.git_dir().parent().unwrap().join("1.git"));
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.stats().evictions, 1);
    }

    #[test]
    fn a_failed_open_leaves_no_entry() {
        let dir = tempfile::tempdir().unwrap();
        let cache = RepoCache::new(4);
        let missing = dir.path().join("missing.git");
        assert!(matches!(cache.get(RepoKey(1), &missing), Err(GitError::NotFound)));
        // A directory without a repository is not found either.
        assert!(matches!(
            cache.get(RepoKey(2), dir.path()),
            Err(GitError::NotFound)
        ));
        assert!(cache.is_empty());
        // Created later, it is found.
        GitRepo::init_bare(&missing).unwrap();
        cache.get(RepoKey(1), &missing).unwrap();
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn clear_forgets_everything() {
        let (_dir, paths) = repos(2);
        let cache = RepoCache::new(4);
        cache.get(RepoKey(1), &paths[0]).unwrap();
        cache.get(RepoKey(2), &paths[1]).unwrap();
        cache.clear();
        assert!(cache.is_empty());
        assert_eq!(cache.stats().evictions, 2);
    }
}
