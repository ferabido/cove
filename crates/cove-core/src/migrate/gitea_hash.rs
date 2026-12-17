//! Gitea's password hashes (E18.9): verified when a migrated user signs in, then replaced by the instance's own
//! Argon2id hash (the rehash path of [`crate::users`]).
//!
//! A hash is stored as `gitea:<algorithm>:<salt>:<hex>` where the algorithm is Gitea's `passwd_hash_algo`.
//! Supported: PBKDF2-HMAC-SHA256 (`pbkdf2$<iterations>$<length>`, and the names `pbkdf2_v1`, `pbkdf2_v2`,
//! `pbkdf2_hi`, plain `pbkdf2`) and Argon2id (`argon2$<time>$<memory KiB>$<threads>$<length>`, plain
//! `argon2`). bcrypt and scrypt hashes are not supported: such users get no password and must reset it.
//! Ported from Gitea (MIT), modules/auth/password/hash/{pbkdf2,argon2}.go, see THIRD-PARTY-NOTICES.md.

use sha2::{Digest, Sha256};

/// The prefix of a stored Gitea hash.
pub(crate) const PREFIX: &str = "gitea:";

/// The most work a stored hash may ask for (a corrupt or hostile row must not stall a sign-in).
const MAX_ITERATIONS: u32 = 2_000_000;
const MAX_MEMORY_KIB: u32 = 1 << 20;

enum Algo {
    Pbkdf2 {
        iterations: u32,
        length: usize,
    },
    Argon2 {
        time: u32,
        memory: u32,
        threads: u32,
        length: usize,
    },
}

fn parse_algo(text: &str) -> Option<Algo> {
    let parts: Vec<&str> = text.split('$').collect();
    let num = |i: usize| parts.get(i).and_then(|p| p.parse::<u32>().ok());
    match parts.first().copied()? {
        "pbkdf2" => Some(match (num(1), num(2)) {
            (Some(iterations), Some(length)) => Algo::Pbkdf2 {
                iterations,
                length: length as usize,
            },
            _ => Algo::Pbkdf2 {
                iterations: 10_000,
                length: 50,
            },
        }),
        "pbkdf2_v1" => Some(Algo::Pbkdf2 {
            iterations: 10_000,
            length: 50,
        }),
        "pbkdf2_v2" => Some(Algo::Pbkdf2 {
            iterations: 50_000,
            length: 50,
        }),
        "pbkdf2_hi" => Some(Algo::Pbkdf2 {
            iterations: 320_000,
            length: 50,
        }),
        "argon2" => Some(match (num(1), num(2), num(3), num(4)) {
            (Some(time), Some(memory), Some(threads), Some(length)) => Algo::Argon2 {
                time,
                memory,
                threads,
                length: length as usize,
            },
            _ => Algo::Argon2 {
                time: 2,
                memory: 65_536,
                threads: 8,
                length: 50,
            },
        }),
        _ => None,
    }
}

/// The stored form of a Gitea hash, or `None` when the algorithm is not supported or the data is empty.
pub(crate) fn encode(algo: &str, salt: &str, hex_hash: &str) -> Option<String> {
    if hex_hash.is_empty() || salt.is_empty() || salt.contains(':') || parse_algo(algo).is_none() {
        return None;
    }
    Some(format!("{PREFIX}{algo}:{salt}:{}", hex_hash.to_ascii_lowercase()))
}

/// Whether `password` matches a stored Gitea hash.
pub(crate) fn verify(stored: &str, password: &str) -> bool {
    let Some(rest) = stored.strip_prefix(PREFIX) else {
        return false;
    };
    let mut parts = rest.splitn(3, ':');
    let (Some(algo), Some(salt), Some(expected)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let Some(algo) = parse_algo(algo) else {
        return false;
    };
    let Some(want) = unhex(expected) else {
        return false;
    };
    let got = match algo {
        Algo::Pbkdf2 { iterations, length } => {
            if iterations == 0 || iterations > MAX_ITERATIONS || length == 0 || length > 1024 {
                return false;
            }
            pbkdf2_sha256(password.as_bytes(), salt.as_bytes(), iterations, length)
        }
        Algo::Argon2 {
            time,
            memory,
            threads,
            length,
        } => {
            if time == 0 || time > 10 || memory > MAX_MEMORY_KIB || length == 0 || length > 1024 {
                return false;
            }
            let Ok(params) = argon2::Params::new(memory, time, threads, Some(length)) else {
                return false;
            };
            let mut out = vec![0u8; length];
            let argon = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
            if argon
                .hash_password_into(password.as_bytes(), salt.as_bytes(), &mut out)
                .is_err()
            {
                return false;
            }
            out
        }
    };
    got.len() == want.len() && got.iter().zip(&want).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
        .collect()
}

/// PBKDF2 with HMAC-SHA256 (RFC 8018).
pub(crate) fn pbkdf2_sha256(password: &[u8], salt: &[u8], iterations: u32, length: usize) -> Vec<u8> {
    let mac = Hmac::new(password);
    let mut out = Vec::with_capacity(length + 32);
    let mut block = 1u32;
    while out.len() < length {
        let mut input = salt.to_vec();
        input.extend_from_slice(&block.to_be_bytes());
        let mut u = mac.sum(&input);
        let mut t = u;
        for _ in 1..iterations {
            u = mac.sum(&u);
            for (a, b) in t.iter_mut().zip(u) {
                *a ^= b;
            }
        }
        out.extend_from_slice(&t);
        block += 1;
    }
    out.truncate(length);
    out
}

/// HMAC-SHA256 with the pad states computed once.
struct Hmac {
    inner: Sha256,
    outer: Sha256,
}

impl Hmac {
    fn new(key: &[u8]) -> Self {
        let mut block = [0u8; 64];
        if key.len() > 64 {
            block[..32].copy_from_slice(&Sha256::digest(key));
        } else {
            block[..key.len()].copy_from_slice(key);
        }
        let mut inner = Sha256::new();
        inner.update(block.map(|b| b ^ 0x36));
        let mut outer = Sha256::new();
        outer.update(block.map(|b| b ^ 0x5c));
        Self { inner, outer }
    }

    fn sum(&self, data: &[u8]) -> [u8; 32] {
        let mut inner = self.inner.clone();
        inner.update(data);
        let mut outer = self.outer.clone();
        outer.update(inner.finalize());
        outer.finalize().into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn pbkdf2_matches_the_rfc_7914_vectors() {
        // RFC 7914 section 11: PBKDF2-HMAC-SHA-256 ("passwd", "salt", 1 iteration, 64 bytes).
        assert_eq!(
            hex(&pbkdf2_sha256(b"passwd", b"salt", 1, 64)),
            "55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc\
             49ca9cccf179b645991664b39d77ef317c71b845b1e30bd509112041d3a19783"
        );
    }

    #[test]
    fn a_stored_pbkdf2_hash_verifies_only_its_password() {
        let derived = hex(&pbkdf2_sha256(b"correct horse", b"saltysalt1", 1000, 50));
        let stored = encode("pbkdf2$1000$50", "saltysalt1", &derived).unwrap();
        assert!(verify(&stored, "correct horse"));
        assert!(!verify(&stored, "wrong"));
        assert!(!verify("gitea:bcrypt:x:00", "wrong"));
        assert!(encode("bcrypt", "salt", "ab").is_none());
    }

    #[test]
    fn a_stored_argon2_hash_verifies_only_its_password() {
        let params = argon2::Params::new(64, 1, 1, Some(32)).unwrap();
        let mut out = [0u8; 32];
        argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
            .hash_password_into(b"pw", b"saltsalt12", &mut out)
            .unwrap();
        let stored = encode("argon2$1$64$1$32", "saltsalt12", &hex(&out)).unwrap();
        assert!(verify(&stored, "pw"));
        assert!(!verify(&stored, "px"));
    }
}
