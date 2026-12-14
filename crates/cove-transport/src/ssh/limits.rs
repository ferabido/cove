//! Connection limits: the most connections at once, and the most from one client address.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

/// Counts open connections in total and per client address. IPv6 addresses count per `/64` network (a
/// client usually owns the whole of one), IPv4-mapped IPv6 addresses as the IPv4 address.
#[derive(Debug, Clone)]
pub(crate) struct Limiter {
    inner: Arc<Mutex<State>>,
    max_total: usize,
    max_per_address: usize,
}

#[derive(Debug, Default)]
struct State {
    total: usize,
    per_address: HashMap<IpAddr, usize>,
}

/// A held connection slot; dropping it frees the slot.
#[derive(Debug)]
pub(crate) struct Permit {
    limiter: Limiter,
    key: IpAddr,
}

/// Why a connection was not let in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refused {
    /// `max_connections` are open.
    Total,
    /// The client address has `max_connections_per_address` open.
    Address,
}

fn key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => {
            let mut octets = v6.octets();
            octets[8..].fill(0);
            IpAddr::V6(octets.into())
        }
        v4 => v4,
    }
}

impl Limiter {
    pub(crate) fn new(max_total: usize, max_per_address: usize) -> Self {
        Self {
            inner: Arc::default(),
            max_total,
            max_per_address,
        }
    }

    pub(crate) fn acquire(&self, ip: IpAddr) -> Result<Permit, Refused> {
        let key = key(ip);
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if state.total >= self.max_total {
            return Err(Refused::Total);
        }
        let count = state.per_address.entry(key).or_default();
        if *count >= self.max_per_address {
            return Err(Refused::Address);
        }
        *count += 1;
        state.total += 1;
        Ok(Permit {
            limiter: self.clone(),
            key,
        })
    }

    #[cfg(test)]
    pub(crate) fn open(&self) -> usize {
        self.inner.lock().unwrap().total
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut state = self.limiter.inner.lock().unwrap_or_else(|e| e.into_inner());
        state.total = state.total.saturating_sub(1);
        if let Some(count) = state.per_address.get_mut(&self.key) {
            *count -= 1;
            if *count == 0 {
                state.per_address.remove(&self.key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_apply_in_total_and_per_address_and_slots_are_freed() {
        let limiter = Limiter::new(3, 2);
        let a: IpAddr = "192.0.2.1".parse().unwrap();
        let b: IpAddr = "192.0.2.2".parse().unwrap();
        let a1 = limiter.acquire(a).unwrap();
        let _a2 = limiter.acquire(a).unwrap();
        assert_eq!(limiter.acquire(a).unwrap_err(), Refused::Address);
        let _b1 = limiter.acquire(b).unwrap();
        assert_eq!(limiter.acquire(b).unwrap_err(), Refused::Total);
        drop(a1);
        assert_eq!(limiter.open(), 2);
        let _b2 = limiter.acquire(b).unwrap();
    }

    #[test]
    fn an_ipv6_network_counts_as_one_client() {
        let limiter = Limiter::new(10, 1);
        let _p = limiter.acquire("2001:db8::1".parse().unwrap()).unwrap();
        assert_eq!(
            limiter.acquire("2001:db8::ffff".parse().unwrap()).unwrap_err(),
            Refused::Address
        );
        assert!(limiter.acquire("2001:db8:0:1::1".parse().unwrap()).is_ok());
        // An IPv4-mapped address is the IPv4 address.
        let _m = limiter.acquire("::ffff:192.0.2.9".parse().unwrap()).unwrap();
        assert_eq!(
            limiter.acquire("192.0.2.9".parse().unwrap()).unwrap_err(),
            Refused::Address
        );
    }
}
