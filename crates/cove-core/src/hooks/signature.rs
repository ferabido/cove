//! The signatures of webhook deliveries: HMAC of the body with the hook's secret, sent in the header
//! names of Gitea, Gogs and GitHub.

use ring::hmac;

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 15) as usize] as char);
    }
    out
}

/// The hexadecimal HMAC-SHA256 of `body` under `secret`.
pub fn sha256_hex(secret: &str, body: &[u8]) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    hex(hmac::sign(&key, body).as_ref())
}

/// The hexadecimal HMAC-SHA1 of `body` under `secret` (`X-Hub-Signature`, for old receivers).
pub fn sha1_hex(secret: &str, body: &[u8]) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, secret.as_bytes());
    hex(hmac::sign(&key, body).as_ref())
}

/// The signature headers for a delivery, as Gitea sends them (`deliver.go`, `addDefaultHeaders`): the
/// SHA-256 hex in `X-Gitea-Signature` and `X-Gogs-Signature`, `sha1=<hex>` in `X-Hub-Signature` and
/// `sha256=<hex>` in `X-Hub-Signature-256`. Without a secret the headers are there and empty (`sha1=`),
/// as Gitea does.
// Ported from Gitea (MIT), services/webhook/deliver.go, see THIRD-PARTY-NOTICES.md.
pub fn headers(secret: &str, body: &[u8]) -> Vec<(String, String)> {
    let (sha1, sha256) = if secret.is_empty() {
        (String::new(), String::new())
    } else {
        (sha1_hex(secret, body), sha256_hex(secret, body))
    };
    vec![
        ("X-Gitea-Signature".to_owned(), sha256.clone()),
        ("X-Gogs-Signature".to_owned(), sha256.clone()),
        ("X-Hub-Signature".to_owned(), format!("sha1={sha1}")),
        ("X-Hub-Signature-256".to_owned(), format!("sha256={sha256}")),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_known_test_vectors() {
        // RFC 4231 test case 2 (HMAC-SHA-256) and RFC 2202 test case 2 (HMAC-SHA-1).
        assert_eq!(
            sha256_hex("Jefe", b"what do ya want for nothing?"),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        assert_eq!(
            sha1_hex("Jefe", b"what do ya want for nothing?"),
            "effcdf6ae5eb2fa2d27416d5f184df9c259a7c79"
        );
    }

    #[test]
    fn the_headers_carry_the_signatures_of_gitea_gogs_and_github() {
        let headers = headers("Jefe", b"what do ya want for nothing?");
        let get = |name: &str| headers.iter().find(|(n, _)| n == name).unwrap().1.clone();
        let sha256 = "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843";
        assert_eq!(get("X-Gitea-Signature"), sha256);
        assert_eq!(get("X-Gogs-Signature"), sha256);
        assert_eq!(get("X-Hub-Signature-256"), format!("sha256={sha256}"));
        assert_eq!(
            get("X-Hub-Signature"),
            "sha1=effcdf6ae5eb2fa2d27416d5f184df9c259a7c79"
        );
    }

    #[test]
    fn no_secret_gives_empty_signatures() {
        let headers = headers("", b"body");
        let get = |name: &str| headers.iter().find(|(n, _)| n == name).unwrap().1.clone();
        assert_eq!(get("X-Gitea-Signature"), "");
        assert_eq!(get("X-Hub-Signature"), "sha1=");
        assert_eq!(get("X-Hub-Signature-256"), "sha256=");
    }
}
