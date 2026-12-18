//! Random values for the interfaces.

use base64ct::{Base64UrlUnpadded, Encoding};

use crate::error::Error;

/// A fresh value for a content security policy nonce: 16 random bytes from the system's random source, as
/// URL-safe base64 without padding. Use it once per response.
pub fn csp_nonce() -> Result<String, Error> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| {
        tracing::error!(%error, "no randomness for a CSP nonce");
        Error::Internal
    })?;
    Ok(Base64UrlUnpadded::encode_string(&bytes))
}

#[cfg(test)]
mod tests {
    use super::csp_nonce;

    #[test]
    fn nonces_are_unpadded_base64_and_differ() {
        let (a, b) = (csp_nonce().unwrap(), csp_nonce().unwrap());
        assert_eq!(a.len(), 22);
        assert_ne!(a, b);
        assert!(
            a.bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        );
    }
}
