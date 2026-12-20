//! Rate limiting (E20.1): a generic limiter in memory, used by the HTTP layer (`ferabido-cove`), the sign-in
//! throttle ([`sessions::throttle`](crate::sessions::throttle)) and the registration throttle of OAuth.
//!
//! The algorithm is GCRA (the generic cell rate algorithm, a token bucket stored as one number per key):
//! a [`Quota`] says how many requests per period a key may make on average and how many at once (the
//! burst). Each key costs one `i64` in a map that never grows beyond `max_keys`: when it is full, keys
//! whose bucket is full again are forgotten first (forgetting them changes nothing), then the quarter
//! with the oldest activity.
//!
//! The limiter reads no clock: callers pass the time in milliseconds, so tests are exact.
//!
//! # Keys
//!
//! [`address_key`] turns a client address into a key: IPv4 as it is, IPv6 by its /64 network (one machine
//! usually holds a whole /64), IPv4-mapped IPv6 as IPv4. Accounts and tokens are keyed by the caller
//! (a lowercase login, a hash of the token value; never the value itself).
//!
//! # Counters
//!
//! Every limiter counts the requests it allowed and refused ([`Limiter::stats`]); the HTTP layer logs
//! and reports them per class.

use std::collections::HashMap;
use std::hash::Hash;
use std::net::IpAddr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// How much a key may do: `count` requests per `period` on average, `burst` at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quota {
    /// Requests per period; at least 1.
    pub count: u32,
    /// The period.
    pub period: Duration,
    /// The most requests at once (the bucket's size); at least 1.
    pub burst: u32,
}

impl Quota {
    /// `count` requests per minute with a burst of `burst`.
    pub fn per_minute(count: u32, burst: u32) -> Self {
        Self {
            count: count.max(1),
            period: Duration::from_secs(60),
            burst: burst.max(1),
        }
    }

    /// `count` requests per `period`, all of them allowed at once.
    pub fn per_period(count: u32, period: Duration) -> Self {
        Self {
            count: count.max(1),
            period,
            burst: count.max(1),
        }
    }

    /// The time one request costs, in milliseconds (at least 1).
    fn interval_ms(&self) -> i64 {
        let period = i64::try_from(self.period.as_millis()).unwrap_or(i64::MAX);
        (period / i64::from(self.count.max(1))).max(1)
    }
}

/// The answer to one request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decision {
    /// The request is within the limit (and was counted).
    pub allowed: bool,
    /// The most requests at once (the burst), for `RateLimit-Limit`.
    pub limit: u32,
    /// Requests left before the key is limited, for `RateLimit-Remaining`.
    pub remaining: u32,
    /// How long until the bucket is full again, for `RateLimit-Reset`.
    pub reset: Duration,
    /// How long to wait for the next request to pass; zero when allowed. For `Retry-After`.
    pub retry_after: Duration,
}

/// Allowed and refused requests since the start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Requests that passed.
    pub allowed: u64,
    /// Requests that were refused.
    pub limited: u64,
}

/// A rate limiter over keys of type `K`. Safe to share between threads.
#[derive(Debug)]
pub struct Limiter<K> {
    quota: Quota,
    max_keys: usize,
    /// Per key: the theoretical arrival time of the next request, in milliseconds.
    state: Mutex<HashMap<K, i64>>,
    allowed: AtomicU64,
    limited: AtomicU64,
}

impl<K: Hash + Eq + Clone> Limiter<K> {
    /// A limiter keeping at most `max_keys` keys (at least 16).
    pub fn new(quota: Quota, max_keys: usize) -> Self {
        Self {
            quota,
            max_keys: max_keys.max(16),
            state: Mutex::new(HashMap::new()),
            allowed: AtomicU64::new(0),
            limited: AtomicU64::new(0),
        }
    }

    /// The quota.
    pub fn quota(&self) -> Quota {
        self.quota
    }

    /// The number of keys kept.
    pub fn len(&self) -> usize {
        self.map().len()
    }

    /// Whether no key is kept.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Allowed and refused requests since the start.
    pub fn stats(&self) -> Stats {
        Stats {
            allowed: self.allowed.load(Ordering::Relaxed),
            limited: self.limited.load(Ordering::Relaxed),
        }
    }

    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<K, i64>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Counts one request of `key` at `now_ms` (Unix milliseconds) and says whether it passes. A refused
    /// request is not counted against the key.
    pub fn check(&self, key: &K, now_ms: i64) -> Decision {
        let interval = self.quota.interval_ms();
        let burst = i64::from(self.quota.burst.max(1));
        let capacity = interval.saturating_mul(burst);
        let mut map = self.map();
        let tat = map.get(key).copied().unwrap_or(now_ms).max(now_ms);
        let next = tat.saturating_add(interval);
        let ahead = next - now_ms;
        let decision = if ahead > capacity {
            let wait = ahead - capacity;
            Decision {
                allowed: false,
                limit: self.quota.burst,
                remaining: 0,
                reset: millis(tat - now_ms),
                retry_after: millis(wait),
            }
        } else {
            if !map.contains_key(key) && map.len() >= self.max_keys {
                evict(&mut map, now_ms);
            }
            map.insert(key.clone(), next);
            let remaining = u32::try_from((capacity - ahead) / interval).unwrap_or(u32::MAX);
            Decision {
                allowed: true,
                limit: self.quota.burst,
                remaining,
                reset: millis(ahead),
                retry_after: Duration::ZERO,
            }
        };
        drop(map);
        if decision.allowed {
            self.allowed.fetch_add(1, Ordering::Relaxed);
        } else {
            self.limited.fetch_add(1, Ordering::Relaxed);
        }
        decision
    }

    /// Whether `key` would pass now, without counting anything.
    pub fn would_allow(&self, key: &K, now_ms: i64) -> bool {
        let interval = self.quota.interval_ms();
        let capacity = interval.saturating_mul(i64::from(self.quota.burst.max(1)));
        let tat = self.map().get(key).copied().unwrap_or(now_ms).max(now_ms);
        tat.saturating_add(interval) - now_ms <= capacity
    }

    /// Forgets every key.
    pub fn clear(&self) {
        self.map().clear();
    }
}

/// Makes room for one key: drops the keys whose bucket is empty again, and if the map is still full the
/// quarter that is furthest in the past.
fn evict<K: Hash + Eq + Clone>(map: &mut HashMap<K, i64>, now_ms: i64) {
    map.retain(|_, tat| *tat > now_ms);
    if map.len() < 16 {
        return;
    }
    let mut times: Vec<i64> = map.values().copied().collect();
    times.sort_unstable();
    // Drop a quarter: everything up to the 25th percentile (at least one key goes).
    let cut = times[(times.len() / 4).max(1) - 1];
    map.retain(|_, tat| *tat > cut);
}

fn millis(ms: i64) -> Duration {
    Duration::from_millis(u64::try_from(ms.max(0)).unwrap_or(0))
}

/// The key of a client address: IPv4 as it is, IPv6 by its /64 network, IPv4-mapped IPv6 as IPv4.
pub fn address_key(address: IpAddr) -> IpAddr {
    match address {
        IpAddr::V4(_) => address,
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => {
                let bits = u128::from(v6) & !((1u128 << 64) - 1);
                IpAddr::V6(bits.into())
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limiter(count: u32, burst: u32) -> Limiter<&'static str> {
        Limiter::new(Quota::per_minute(count, burst), 100)
    }

    #[test]
    fn the_burst_passes_then_requests_wait_for_the_rate() {
        let l = limiter(60, 3); // one per second, three at once
        for left in [2, 1, 0] {
            let d = l.check(&"a", 0);
            assert!(d.allowed);
            assert_eq!(d.remaining, left);
            assert_eq!(d.limit, 3);
        }
        let d = l.check(&"a", 0);
        assert!(!d.allowed);
        assert_eq!(d.remaining, 0);
        assert_eq!(d.retry_after, Duration::from_secs(1));
        // A refusal is not counted: the wait does not grow.
        assert_eq!(l.check(&"a", 500).retry_after, Duration::from_millis(500));
        assert!(l.check(&"a", 1000).allowed);
        assert!(!l.check(&"a", 1000).allowed);
        // Other keys are separate.
        assert!(l.check(&"b", 0).allowed);
        // After a long pause the bucket is full again, not fuller.
        let d = l.check(&"a", 3_600_000);
        assert_eq!(d.remaining, 2);
        let s = l.stats();
        assert_eq!((s.allowed, s.limited), (6, 3));
    }

    #[test]
    fn reset_is_the_time_until_the_bucket_is_full() {
        let l = limiter(60, 5);
        let d = l.check(&"a", 0);
        assert_eq!(d.reset, Duration::from_secs(1));
        let d = l.check(&"a", 0);
        assert_eq!(d.reset, Duration::from_secs(2));
    }

    #[test]
    fn memory_is_bounded() {
        let l: Limiter<u32> = Limiter::new(Quota::per_minute(1, 1), 64);
        for key in 0..10_000u32 {
            assert!(l.check(&key, i64::from(key)).allowed);
            assert!(l.len() <= 64, "{}", l.len());
        }
        // The newest keys are the ones that stay limited.
        assert!(!l.check(&9_999, 10_000).allowed);
        // Full buckets are forgotten first.
        let l: Limiter<u32> = Limiter::new(Quota::per_minute(60, 1), 16);
        for key in 0..16u32 {
            assert!(l.check(&key, 0).allowed);
        }
        assert!(l.check(&100, 5_000).allowed);
        assert_eq!(l.len(), 1);
    }

    #[test]
    fn would_allow_does_not_count() {
        let l = limiter(60, 1);
        assert!(l.would_allow(&"a", 0));
        assert!(l.would_allow(&"a", 0));
        assert!(l.check(&"a", 0).allowed);
        assert!(!l.would_allow(&"a", 0));
        assert_eq!(l.stats().allowed, 1);
    }

    #[test]
    fn ipv6_counts_by_network() {
        assert_eq!(
            address_key("2001:db8:1:2:3:4:5:6".parse().unwrap()),
            "2001:db8:1:2::".parse::<IpAddr>().unwrap()
        );
        assert_eq!(
            address_key("::ffff:192.0.2.1".parse().unwrap()),
            "192.0.2.1".parse::<IpAddr>().unwrap()
        );
        assert_eq!(
            address_key("192.0.2.9".parse().unwrap()),
            "192.0.2.9".parse::<IpAddr>().unwrap()
        );
    }
}
