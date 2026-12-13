//! A small in-memory cache bounded by the bytes it holds, with least-recently-used eviction.

use std::collections::HashMap;
use std::sync::Mutex;

struct Entry<V> {
    value: V,
    size: usize,
    tick: u64,
}

struct Inner<V> {
    map: HashMap<String, Entry<V>>,
    bytes: usize,
    tick: u64,
}

/// A thread-safe cache of values keyed by a string, holding at most `capacity` bytes (as measured by the
/// caller on insert). A value larger than the whole capacity is not stored.
pub(crate) struct ByteCache<V> {
    capacity: usize,
    inner: Mutex<Inner<V>>,
}

impl<V: Clone> ByteCache<V> {
    pub(crate) fn new(capacity: usize) -> Self {
        ByteCache {
            capacity,
            inner: Mutex::new(Inner {
                map: HashMap::new(),
                bytes: 0,
                tick: 0,
            }),
        }
    }

    pub(crate) fn get(&self, key: &str) -> Option<V> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.tick += 1;
        let tick = inner.tick;
        let entry = inner.map.get_mut(key)?;
        entry.tick = tick;
        Some(entry.value.clone())
    }

    pub(crate) fn insert(&self, key: String, value: V, size: usize) {
        if size > self.capacity {
            return;
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.tick += 1;
        let tick = inner.tick;
        if let Some(old) = inner.map.insert(key, Entry { value, size, tick }) {
            inner.bytes -= old.size;
        }
        inner.bytes += size;
        if inner.bytes > self.capacity {
            // Evict the oldest entries until a quarter of the capacity is free again, so that a full cache
            // does not sort on every insert.
            let target = self.capacity - self.capacity / 4;
            let mut by_age: Vec<(u64, String)> = inner.map.iter().map(|(k, e)| (e.tick, k.clone())).collect();
            by_age.sort_unstable();
            for (_, key) in by_age {
                if inner.bytes <= target {
                    break;
                }
                if let Some(old) = inner.map.remove(&key) {
                    inner.bytes -= old.size;
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).map.len()
    }
}

#[cfg(test)]
mod tests {
    use super::ByteCache;

    #[test]
    fn evicts_the_least_recently_used() {
        let cache = ByteCache::new(100);
        cache.insert("a".into(), 1, 30);
        cache.insert("b".into(), 2, 30);
        cache.insert("c".into(), 3, 30);
        assert_eq!(cache.get("a"), Some(1));
        // 120 bytes: the oldest go until at most 75 are left.
        cache.insert("d".into(), 4, 30);
        assert_eq!(cache.get("b"), None);
        assert_eq!(cache.get("c"), None);
        assert_eq!(cache.get("a"), Some(1));
        assert_eq!(cache.get("d"), Some(4));
    }

    #[test]
    fn oversized_values_are_not_stored() {
        let cache = ByteCache::new(10);
        cache.insert("a".into(), 1, 11);
        assert_eq!(cache.len(), 0);
    }

    #[test]
    fn replacing_a_key_keeps_the_byte_count() {
        let cache = ByteCache::new(100);
        for _ in 0..10 {
            cache.insert("a".into(), 1, 60);
        }
        assert_eq!(cache.get("a"), Some(1));
    }
}
