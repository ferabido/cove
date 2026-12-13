//! Throttling of failed sign-ins, per account and per client address, in memory.
//!
//! Every failed attempt is counted twice: under the login it named (lowercase, whether or not such a user
//! exists, so the throttle does not reveal accounts) and under the client's address (IPv6 by its /64
//! network, since one machine usually holds a whole one). The first [`ACCOUNT_FREE`] failures of an account
//! and [`ADDRESS_FREE`] of an address cost nothing; every further failure blocks that key for twice as long
//! as the one before, from [`BASE_DELAY`] up to [`MAX_DELAY`]. A key's failures are forgotten
//! [`WINDOW`] after its last failure; a successful sign-in forgets the account's failures (not the
//! address's, so signing in to one's own account between guesses gains nothing). While a key is blocked
//! the password is not checked at all, which also keeps blocked attackers from spending the server's
//! hashing time.
//!
//! The counters live in the process: a restart forgets them, and several processes would count apart.
//! The general limits (E20.1) are in [`ratelimit`](crate::ratelimit) and the HTTP layer; this throttle is the
//! per-account backoff and is configurable through [`SignInLimits`]. Behind a reverse proxy every client has
//! the proxy's address, so the per-address limit is generous.

use std::collections::HashMap;
use std::hash::Hash;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::Duration;

use cove_store::Timestamp;

use crate::ratelimit::address_key;

/// Failures of one account before it is blocked.
pub const ACCOUNT_FREE: u32 = 5;
/// Failures from one client address before it is blocked.
pub const ADDRESS_FREE: u32 = 20;
/// The block after the first failure beyond the free ones.
pub const BASE_DELAY: Duration = Duration::from_secs(2);
/// The longest block.
pub const MAX_DELAY: Duration = Duration::from_secs(15 * 60);
/// Failures are forgotten this long after a key's last failure.
pub const WINDOW: Duration = Duration::from_secs(60 * 60);
/// The most keys of each kind kept; beyond it the stalest are dropped.
const MAX_KEYS: usize = 10_000;

/// The limits of the sign-in throttle (settings `rate_limit.sign_in_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignInLimits {
    /// Failures of one account before it is blocked.
    pub account_free: u32,
    /// Failures from one client address before it is blocked.
    pub address_free: u32,
    /// The block after the first failure beyond the free ones; it doubles with every further failure.
    pub base_delay: Duration,
    /// The longest block.
    pub max_delay: Duration,
}

impl Default for SignInLimits {
    fn default() -> Self {
        Self {
            account_free: ACCOUNT_FREE,
            address_free: ADDRESS_FREE,
            base_delay: BASE_DELAY,
            max_delay: MAX_DELAY,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Entry {
    failures: u32,
    last_failure: i64,
    blocked_until: i64,
}

#[derive(Debug)]
struct Counters<K> {
    free: u32,
    base: Duration,
    max: Duration,
    entries: HashMap<K, Entry>,
}

impl<K: Hash + Eq + Clone> Counters<K> {
    fn new(free: u32, base: Duration, max: Duration) -> Self {
        Self {
            free,
            base,
            max,
            entries: HashMap::new(),
        }
    }

    /// How much longer `key` is blocked.
    fn blocked(&self, key: &K, now: i64) -> Option<i64> {
        self.entries
            .get(key)
            .map(|entry| entry.blocked_until - now)
            .filter(|left| *left > 0)
    }

    fn fail(&mut self, key: K, now: i64) {
        let window = millis(WINDOW);
        if !self.entries.contains_key(&key) && self.entries.len() >= MAX_KEYS {
            self.entries
                .retain(|_, entry| now - entry.last_failure < window && entry.blocked_until > now - window);
            if self.entries.len() >= MAX_KEYS
                && let Some(stalest) = self
                    .entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.last_failure)
                    .map(|(key, _)| key.clone())
            {
                self.entries.remove(&stalest);
            }
        }
        let entry = self.entries.entry(key).or_default();
        if now - entry.last_failure >= window {
            entry.failures = 0;
        }
        entry.failures = entry.failures.saturating_add(1);
        entry.last_failure = now;
        if entry.failures > self.free {
            let doublings = (entry.failures - self.free - 1).min(20);
            let delay = millis(self.base)
                .saturating_mul(1_i64 << doublings)
                .min(millis(self.max));
            entry.blocked_until = now + delay;
        }
    }

    fn forget(&mut self, key: &K) {
        self.entries.remove(key);
    }
}

fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// The failed sign-in counters of an instance; part of the [`Ctx`](crate::Ctx).
#[derive(Debug)]
pub(crate) struct SignInThrottle {
    state: Mutex<State>,
}

#[derive(Debug)]
struct State {
    accounts: Counters<String>,
    addresses: Counters<IpAddr>,
}

impl Default for SignInThrottle {
    fn default() -> Self {
        Self::new(SignInLimits::default())
    }
}

impl SignInThrottle {
    /// A throttle with these limits.
    pub(crate) fn new(limits: SignInLimits) -> Self {
        Self {
            state: Mutex::new(State {
                accounts: Counters::new(limits.account_free, limits.base_delay, limits.max_delay),
                addresses: Counters::new(limits.address_free, limits.base_delay, limits.max_delay),
            }),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `Err(wait)` while the account or the address is blocked.
    pub(crate) fn check(
        &self,
        account: &str,
        address: Option<IpAddr>,
        now: Timestamp,
    ) -> Result<(), Duration> {
        let now = now.as_unix_millis();
        let state = self.state();
        let account = state.accounts.blocked(&account.to_owned(), now);
        let address = address.and_then(|a| state.addresses.blocked(&address_key(a), now));
        match account.max(address) {
            // Whole seconds, rounded up, for `Retry-After`.
            Some(left) => Err(Duration::from_secs(
                u64::try_from((left + 999) / 1000).unwrap_or(1).max(1),
            )),
            None => Ok(()),
        }
    }

    /// Counts a failed attempt.
    pub(crate) fn failed(&self, account: &str, address: Option<IpAddr>, now: Timestamp) {
        let now = now.as_unix_millis();
        let mut state = self.state();
        state.accounts.fail(account.to_owned(), now);
        if let Some(address) = address {
            state.addresses.fail(address_key(address), now);
        }
    }

    /// Forgets the failures of an account after a successful sign-in.
    pub(crate) fn succeeded(&self, account: &str) {
        self.state().accounts.forget(&account.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_millis(1_000_000_000_000 + secs * 1000)
    }

    #[test]
    fn an_account_is_blocked_after_the_free_failures_with_growing_delays() {
        let t = SignInThrottle::default();
        for _ in 0..ACCOUNT_FREE {
            assert_eq!(t.check("alice", None, at(0)), Ok(()));
            t.failed("alice", None, at(0));
        }
        assert_eq!(t.check("alice", None, at(0)), Ok(()));
        t.failed("alice", None, at(0));
        assert_eq!(t.check("alice", None, at(0)), Err(Duration::from_secs(2)));
        assert_eq!(t.check("alice", None, at(2)), Ok(()));
        t.failed("alice", None, at(2));
        assert_eq!(t.check("alice", None, at(2)), Err(Duration::from_secs(4)));
        // Other accounts are not affected.
        assert_eq!(t.check("bob", None, at(2)), Ok(()));
        // The delay is capped.
        for i in 0..30 {
            t.failed("alice", None, at(10 + i));
        }
        assert_eq!(t.check("alice", None, at(39)), Err(MAX_DELAY));
        // Forgotten after the window.
        let later = at(39 + WINDOW.as_secs() as i64 + MAX_DELAY.as_secs() as i64);
        assert_eq!(t.check("alice", None, later), Ok(()));
        t.failed("alice", None, later);
        assert_eq!(t.check("alice", None, later), Ok(()));
    }

    #[test]
    fn success_forgets_the_account_but_not_the_address() {
        let t = SignInThrottle::default();
        let ip: IpAddr = "192.0.2.7".parse().unwrap();
        for i in 0..ADDRESS_FREE + 1 {
            t.failed(&format!("user{i}"), Some(ip), at(0));
        }
        assert_eq!(t.check("someone", Some(ip), at(0)), Err(Duration::from_secs(2)));
        t.succeeded("someone");
        assert!(t.check("someone", Some(ip), at(0)).is_err());
        assert_eq!(
            t.check("someone", Some("192.0.2.8".parse().unwrap()), at(0)),
            Ok(())
        );
    }
}
