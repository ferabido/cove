//! Time-based one-time passwords (RFC 6238 on RFC 4226): HMAC-SHA1, six digits, 30-second steps. These are
//! the parameters every authenticator app supports.

use ring::hmac;
use subtle::ConstantTimeEq;

/// Seconds per time step.
pub(crate) const STEP_SECONDS: i64 = 30;
/// Digits of a code.
pub(crate) const DIGITS: usize = 6;
/// Bytes of a secret (160 bits, the length of the SHA-1 output, as RFC 4226 recommends).
pub(crate) const SECRET_BYTES: usize = 20;
/// Steps before and after the current one that are accepted (clock skew).
const SKEW_STEPS: i64 = 1;

/// The time step of a time in unix milliseconds.
pub(crate) fn step_of(unix_millis: i64) -> i64 {
    unix_millis.div_euclid(1000).div_euclid(STEP_SECONDS)
}

/// The code of `secret` for time step `step`.
pub(crate) fn code_at(secret: &[u8], step: i64) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, secret);
    let counter = u64::try_from(step).unwrap_or(0).to_be_bytes();
    let tag = hmac::sign(&key, &counter);
    let digest = tag.as_ref();
    let offset = usize::from(digest[digest.len() - 1] & 0x0f);
    let truncated = u32::from_be_bytes([
        digest[offset] & 0x7f,
        digest[offset + 1],
        digest[offset + 2],
        digest[offset + 3],
    ]);
    let code = truncated % 10u32.pow(DIGITS as u32);
    format!("{code:0width$}", width = DIGITS)
}

/// Whether `text` has the form of a code: six ASCII digits (spaces are ignored by [`normalize`]).
pub(crate) fn looks_like_code(text: &str) -> bool {
    text.len() == DIGITS && text.bytes().all(|b| b.is_ascii_digit())
}

/// `text` without spaces and dashes.
pub(crate) fn normalize(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace() && *c != '-').collect()
}

/// The time step `code` is valid for around `now_step` (up to one step early or late), if it is newer than
/// `last_step`, the newest step a code was accepted for (replay protection: a code is accepted once, and
/// never an older one after a newer one). The comparison takes the same time for every candidate.
pub(crate) fn matching_step(secret: &[u8], code: &str, now_step: i64, last_step: i64) -> Option<i64> {
    if !looks_like_code(code) {
        return None;
    }
    let mut found = None;
    for step in now_step.saturating_sub(SKEW_STEPS)..=now_step.saturating_add(SKEW_STEPS) {
        let expected = code_at(secret, step);
        let equal: bool = expected.as_bytes().ct_eq(code.as_bytes()).into();
        if equal && step > last_step {
            found = Some(found.map_or(step, |old: i64| old.max(step)));
        }
    }
    found
}

/// Base32 (RFC 4648, upper case, no padding): the form authenticator apps take secrets in.
pub(crate) fn base32(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::with_capacity(bytes.len() * 8 / 5 + 1);
    let mut buffer = 0u32;
    let mut bits = 0;
    for byte in bytes {
        buffer = (buffer << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            out.push(char::from(ALPHABET[((buffer >> (bits - 5)) & 31) as usize]));
            bits -= 5;
        }
    }
    if bits > 0 {
        out.push(char::from(ALPHABET[((buffer << (5 - bits)) & 31) as usize]));
    }
    out
}

/// The `otpauth://` URI of the Key URI Format that authenticator apps read from a QR code.
pub(crate) fn otpauth_uri(issuer: &str, account: &str, secret: &[u8]) -> String {
    let label = format!("{}:{}", encode(issuer), encode(account));
    format!(
        "otpauth://totp/{label}?secret={secret}&issuer={issuer}&algorithm=SHA1&digits={DIGITS}&period={STEP_SECONDS}",
        secret = base32(secret),
        issuer = encode(issuer),
    )
}

/// Percent-encodes everything but unreserved characters.
fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // RFC 6238 appendix B, SHA-1, secret "12345678901234567890", eight digits there: the last six match.
    const SECRET: &[u8] = b"12345678901234567890";

    #[test]
    fn rfc_6238_vectors() {
        for (time, expected) in [
            (59, "287082"),
            (1_111_111_109, "081804"),
            (1_111_111_111, "050471"),
            (1_234_567_890, "005924"),
            (2_000_000_000, "279037"),
        ] {
            assert_eq!(code_at(SECRET, step_of(time * 1000)), expected, "time {time}");
        }
    }

    #[test]
    fn skew_and_replay() {
        let step = 1_000_000;
        let code = code_at(SECRET, step);
        assert_eq!(matching_step(SECRET, &code, step, 0), Some(step));
        assert_eq!(matching_step(SECRET, &code, step + 1, 0), Some(step));
        assert_eq!(matching_step(SECRET, &code, step - 1, 0), Some(step));
        assert_eq!(matching_step(SECRET, &code, step + 2, 0), None);
        assert_eq!(matching_step(SECRET, &code, step, step), None, "replay");
        assert_eq!(
            matching_step(SECRET, &code, step, step + 1),
            None,
            "older than the last"
        );
        assert_eq!(matching_step(SECRET, "12345", step, 0), None);
        assert_eq!(matching_step(SECRET, "abcdef", step, 0), None);
    }

    #[test]
    fn base32_and_uri() {
        assert_eq!(base32(b"foobar"), "MZXW6YTBOI");
        assert_eq!(base32(b"fooba"), "MZXW6YTB");
        let uri = otpauth_uri("ferabido cove", "alice@example.com", SECRET);
        assert_eq!(
            uri,
            "otpauth://totp/ferabido%20cove:alice%40example.com?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&issuer=ferabido%20cove&algorithm=SHA1&digits=6&period=30"
        );
    }
}
