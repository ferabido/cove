//! Limits of the mail that anonymous callers can make the server send (password reset, E13.5): per target
//! address and per client address, in memory (a restart forgets them; the general request limits of E20.1
//! stand in front).

use std::net::IpAddr;
use std::time::Duration;

use cove_store::Timestamp;

use crate::ratelimit::{Limiter, Quota, address_key};

/// Reset mails to one address per hour.
const PER_ADDRESS: u32 = 3;
/// Reset requests per client address per hour.
const PER_SOURCE: u32 = 10;
/// The window of both limits.
pub(crate) const WINDOW: Duration = Duration::from_secs(3600);

#[derive(Debug)]
pub(crate) struct MailThrottle {
    by_address: Limiter<String>,
    by_source: Limiter<IpAddr>,
}

impl Default for MailThrottle {
    fn default() -> Self {
        Self {
            by_address: Limiter::new(Quota::per_period(PER_ADDRESS, WINDOW), 10_000),
            by_source: Limiter::new(Quota::per_period(PER_SOURCE, WINDOW), 10_000),
        }
    }
}

impl MailThrottle {
    /// Counts one request for `address` from `source` and says whether it is within the limits. Both are
    /// counted even when one is over, and the address is counted whether or not an account has it, so
    /// nobody learns anything from being limited.
    pub(crate) fn admit(&self, address: &str, source: Option<IpAddr>, now: Timestamp) -> bool {
        let now = now.as_unix_millis();
        let address_ok = self.by_address.check(&address.to_owned(), now).allowed;
        let source_ok = source.is_none_or(|ip| self.by_source.check(&address_key(ip), now).allowed);
        address_ok && source_ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_gets_a_few_mails_per_hour_and_a_source_a_few_requests() {
        let throttle = MailThrottle::default();
        let at = Timestamp::from_unix_millis(0);
        for _ in 0..PER_ADDRESS {
            assert!(throttle.admit("a@example.org", None, at));
        }
        assert!(
            !throttle.admit("a@example.org", None, at),
            "the address is used up"
        );
        assert!(
            throttle.admit("b@example.org", None, at),
            "another address is not"
        );
        let later = Timestamp::from_unix_millis(i64::try_from(WINDOW.as_millis()).unwrap() + 1);
        assert!(throttle.admit("a@example.org", None, later), "the window passed");
        let ip: IpAddr = "192.0.2.7".parse().unwrap();
        for i in 0..PER_SOURCE {
            assert!(throttle.admit(&format!("u{i}@example.org"), Some(ip), at));
        }
        assert!(
            !throttle.admit("fresh@example.org", Some(ip), at),
            "the source is used up"
        );
    }
}
