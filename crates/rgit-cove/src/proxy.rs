//! Trusted reverse proxies and the client address (E20.1).
//!
//! `http.trusted_proxies` lists addresses and CIDR ranges. For a request whose socket peer is in the
//! list, the client is the nearest address in the forwarding headers that is not itself a trusted proxy
//! (read from the right: a client can put anything at the left of `X-Forwarded-For`, but the proxies
//! append the address they saw on the right). `Forwarded` (RFC 7239, `for=`) wins over
//! `X-Forwarded-For` when both are present. Any other peer is the client itself and its headers are
//! ignored.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use http::HeaderMap;

/// One address range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cidr {
    network: IpAddr,
    prefix: u8,
}

impl Cidr {
    /// Parses `192.0.2.7`, `10.0.0.0/8`, `fd00::/8`. Host bits may be set (`10.1.2.3/8` is `10.0.0.0/8`).
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let (address, prefix) = match text.split_once('/') {
            Some((address, prefix)) => (
                address,
                Some(
                    prefix
                        .parse::<u8>()
                        .map_err(|_| format!("`{text}`: the prefix length is not a number"))?,
                ),
            ),
            None => (text, None),
        };
        let address: IpAddr = address
            .parse()
            .map_err(|_| format!("`{text}` is not an IP address or CIDR range"))?;
        let max = if address.is_ipv4() { 32 } else { 128 };
        let prefix = prefix.unwrap_or(max);
        if prefix > max {
            return Err(format!("`{text}`: the prefix length is more than {max}"));
        }
        Ok(Self {
            network: mask(address, prefix),
            prefix,
        })
    }

    /// Whether `address` is in the range (IPv4-mapped IPv6 counts as IPv4).
    pub fn contains(&self, address: IpAddr) -> bool {
        let address = unmap(address);
        address.is_ipv4() == self.network.is_ipv4() && mask(address, self.prefix) == self.network
    }
}

fn unmap(address: IpAddr) -> IpAddr {
    match address {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(address, IpAddr::V4),
        v4 => v4,
    }
}

fn mask(address: IpAddr, prefix: u8) -> IpAddr {
    match address {
        IpAddr::V4(v4) => {
            let bits = u32::from(v4);
            let m = if prefix == 0 {
                0
            } else {
                u32::MAX << (32 - u32::from(prefix))
            };
            IpAddr::V4(Ipv4Addr::from(bits & m))
        }
        IpAddr::V6(v6) => {
            let bits = u128::from(v6);
            let m = if prefix == 0 {
                0
            } else {
                u128::MAX << (128 - u32::from(prefix))
            };
            IpAddr::V6(Ipv6Addr::from(bits & m))
        }
    }
}

/// The trusted proxies of an instance.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrustedProxies(Vec<Cidr>);

impl TrustedProxies {
    /// Parses the setting; the error names the offending entry.
    pub fn parse(entries: &[String]) -> Result<Self, String> {
        entries
            .iter()
            .map(|entry| Cidr::parse(entry))
            .collect::<Result<Vec<_>, _>>()
            .map(Self)
    }

    /// No proxy is trusted.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn trusts(&self, address: IpAddr) -> bool {
        self.0.iter().any(|cidr| cidr.contains(address))
    }

    /// The client address of a request from `peer` with these headers.
    pub fn client(&self, peer: IpAddr, headers: &HeaderMap) -> IpAddr {
        if !self.trusts(peer) {
            return unmap(peer);
        }
        let chain = forwarded_chain(headers);
        // From the right: the first address that is not a trusted proxy is the client.
        chain
            .iter()
            .rev()
            .find(|address| !self.trusts(**address))
            .or_else(|| chain.first())
            .copied()
            .map_or_else(|| unmap(peer), unmap)
    }
}

/// The addresses of the forwarding chain, leftmost (the original client) first.
fn forwarded_chain(headers: &HeaderMap) -> Vec<IpAddr> {
    let forwarded: Vec<IpAddr> = headers
        .get_all(http::header::FORWARDED)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|line| line.split(','))
        .filter_map(|element| {
            element.split(';').find_map(|pair| {
                let (name, value) = pair.split_once('=')?;
                name.trim()
                    .eq_ignore_ascii_case("for")
                    .then(|| parse_node(value))?
            })
        })
        .collect();
    if !forwarded.is_empty() {
        return forwarded;
    }
    headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|line| line.split(','))
        .filter_map(parse_node)
        .collect()
}

/// An address, optionally quoted, bracketed, with a port: `192.0.2.1`, `"[2001:db8::1]:4711"`,
/// `192.0.2.1:80`. Obfuscated nodes (`_hidden`, `unknown`) are no address.
fn parse_node(text: &str) -> Option<IpAddr> {
    let text = text.trim().trim_matches('"');
    if let Some(rest) = text.strip_prefix('[') {
        return rest.split(']').next()?.parse().ok();
    }
    if let Ok(address) = text.parse() {
        return Some(address);
    }
    // `a.b.c.d:port`
    let (host, port) = text.rsplit_once(':')?;
    port.parse::<u16>().ok()?;
    host.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    fn proxies(list: &[&str]) -> TrustedProxies {
        TrustedProxies::parse(&list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>()).unwrap()
    }

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(*name, HeaderValue::from_static(value));
        }
        map
    }

    #[test]
    fn cidr_ranges_match_by_prefix() {
        let c = Cidr::parse("10.0.0.0/8").unwrap();
        assert!(c.contains(ip("10.255.0.1")));
        assert!(!c.contains(ip("11.0.0.1")));
        assert!(!c.contains(ip("fd00::1")));
        assert!(Cidr::parse("10.1.2.3/8").unwrap().contains(ip("10.9.9.9")));
        assert!(Cidr::parse("192.0.2.7").unwrap().contains(ip("192.0.2.7")));
        assert!(!Cidr::parse("192.0.2.7").unwrap().contains(ip("192.0.2.8")));
        assert!(Cidr::parse("fd00::/8").unwrap().contains(ip("fd12::1")));
        assert!(Cidr::parse("0.0.0.0/0").unwrap().contains(ip("203.0.113.1")));
        assert!(Cidr::parse("10.0.0.0/8").unwrap().contains(ip("::ffff:10.1.1.1")));
        for bad in ["", "nonsense", "10.0.0.0/33", "10.0.0.0/x", "fd00::/129"] {
            assert!(Cidr::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn without_a_trusted_proxy_the_socket_is_the_client() {
        let h = headers(&[("x-forwarded-for", "203.0.113.9")]);
        assert_eq!(
            TrustedProxies::default().client(ip("198.51.100.1"), &h),
            ip("198.51.100.1")
        );
        // A peer outside the list cannot forge the header either.
        assert_eq!(
            proxies(&["10.0.0.0/8"]).client(ip("198.51.100.1"), &h),
            ip("198.51.100.1")
        );
    }

    #[test]
    fn a_trusted_proxy_names_the_client() {
        let p = proxies(&["10.0.0.0/8"]);
        let h = headers(&[("x-forwarded-for", "203.0.113.9")]);
        assert_eq!(p.client(ip("10.0.0.5"), &h), ip("203.0.113.9"));
        // Read from the right: a forged left entry is not believed; a chain of proxies is skipped.
        let h = headers(&[("x-forwarded-for", "1.2.3.4, 203.0.113.9, 10.0.0.7")]);
        assert_eq!(p.client(ip("10.0.0.5"), &h), ip("203.0.113.9"));
        // No header: the proxy itself.
        assert_eq!(p.client(ip("10.0.0.5"), &HeaderMap::new()), ip("10.0.0.5"));
        // Garbage is skipped.
        let h = headers(&[("x-forwarded-for", "unknown")]);
        assert_eq!(p.client(ip("10.0.0.5"), &h), ip("10.0.0.5"));
    }

    #[test]
    fn the_forwarded_header_is_understood() {
        let p = proxies(&["10.0.0.0/8"]);
        let h = headers(&[("forwarded", "for=192.0.2.60;proto=https;by=203.0.113.43")]);
        assert_eq!(p.client(ip("10.0.0.5"), &h), ip("192.0.2.60"));
        let h = headers(&[("forwarded", "for=\"[2001:db8:cafe::17]:4711\", for=10.0.0.9")]);
        assert_eq!(p.client(ip("10.0.0.5"), &h), ip("2001:db8:cafe::17"));
        let h = headers(&[("forwarded", "for=_hidden"), ("x-forwarded-for", "203.0.113.9")]);
        assert_eq!(p.client(ip("10.0.0.5"), &h), ip("203.0.113.9"));
        let h = headers(&[("forwarded", "for=192.0.2.60:8080")]);
        assert_eq!(p.client(ip("10.0.0.5"), &h), ip("192.0.2.60"));
    }
}
