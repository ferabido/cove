//! Parsing and checking of OpenSSH public keys (E06.8): the one-line form `<type> <base64> [comment]` of
//! `authorized_keys` and `.pub` files, and the SSH wire format (RFC 4253 section 6.6, RFC 5656,
//! PROTOCOL.u2f) inside the base64 text. A small hand-written parser: no dependency, no panics on any
//! input (every read is bounds-checked), and everything it does not know is refused.
//!
//! Accepted: `ssh-ed25519`, `ecdsa-sha2-nistp256/384/521`, `ssh-rsa` with a modulus of at least
//! [`MIN_RSA_BITS`] bits, `sk-ssh-ed25519@openssh.com` and `sk-ecdsa-sha2-nistp256@openssh.com`.
//! `ssh-dss` and shorter RSA keys are weak, certificates and other types are unsupported.

use base64ct::{Base64, Base64Unpadded, Encoding};
use sha2::{Digest, Sha256};

/// The smallest accepted RSA modulus, in bits.
pub const MIN_RSA_BITS: u32 = 3072;
/// The largest accepted RSA modulus, in bits (larger keys only slow every handshake down).
pub const MAX_RSA_BITS: u32 = 16384;
/// The longest accepted key line, in bytes.
pub const MAX_KEY_LINE_BYTES: usize = 16 * 1024;

/// Why a key was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// Not a public key line, or damaged.
    Malformed,
    /// A key type this server does not accept: certificates and unknown names.
    Unsupported,
    /// DSA or an RSA key that is too short.
    Weak,
}

/// A checked public key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParsedKey {
    /// The type as OpenSSH names it.
    pub(crate) key_type: &'static str,
    /// The size in bits.
    pub(crate) bits: u32,
    /// The wire-format blob (what the SSH server sees).
    pub(crate) blob: Vec<u8>,
    /// The comment at the end of the line; empty when there is none.
    pub(crate) comment: String,
}

impl ParsedKey {
    /// The canonical `<type> <base64>` text, without the comment.
    pub(crate) fn canonical(&self) -> String {
        format!("{} {}", self.key_type, Base64::encode_string(&self.blob))
    }

    /// The SHA-256 fingerprint as OpenSSH prints it.
    pub(crate) fn fingerprint(&self) -> String {
        fingerprint(&self.blob)
    }
}

/// The SHA-256 fingerprint of a key blob, as `ssh-keygen -l` prints it: `SHA256:` and the digest in
/// base64 without padding.
pub fn fingerprint(blob: &[u8]) -> String {
    format!("SHA256:{}", Base64Unpadded::encode_string(&Sha256::digest(blob)))
}

const TYPES: &[&str] = &[
    "ssh-ed25519",
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "ssh-rsa",
    "sk-ssh-ed25519@openssh.com",
    "sk-ecdsa-sha2-nistp256@openssh.com",
];

/// Parses one public key line.
pub(crate) fn parse_line(line: &str) -> Result<ParsedKey, Refusal> {
    let line = line.trim();
    if line.is_empty() || line.len() > MAX_KEY_LINE_BYTES || line.contains(['\n', '\r', '\0']) {
        return Err(Refusal::Malformed);
    }
    let mut parts = line.splitn(3, [' ', '\t']);
    let type_name = parts.next().unwrap_or_default();
    let encoded = parts.next().ok_or(Refusal::Malformed)?;
    let comment = parts.next().unwrap_or_default().trim().to_owned();

    if type_name == "ssh-dss" {
        return Err(Refusal::Weak);
    }
    let Some(key_type) = TYPES.iter().copied().find(|known| *known == type_name) else {
        // Something that looks like a type name (a certificate, `ssh-ed448`) is unsupported; anything else
        // (options in front, prose) is not a key line.
        let looks_like_type = !type_name.is_empty()
            && type_name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'@' | b'.'))
            && (type_name.starts_with("ssh-")
                || type_name.starts_with("ecdsa-")
                || type_name.starts_with("sk-"));
        return Err(if looks_like_type {
            Refusal::Unsupported
        } else {
            Refusal::Malformed
        });
    };
    let blob = Base64::decode_vec(encoded).map_err(|_| Refusal::Malformed)?;
    let bits = check_blob(key_type, &blob)?;
    Ok(ParsedKey {
        key_type,
        bits,
        blob,
        comment,
    })
}

/// Checks the wire format of `blob` against the type named in the text and returns the size in bits.
fn check_blob(key_type: &str, blob: &[u8]) -> Result<u32, Refusal> {
    let mut reader = Reader(blob);
    if reader.string()? != key_type.as_bytes() {
        return Err(Refusal::Malformed);
    }
    let bits = match key_type {
        "ssh-ed25519" => {
            ed25519_point(reader.string()?)?;
            256
        }
        "ssh-rsa" => {
            let exponent = reader.string()?;
            let modulus = reader.string()?;
            rsa_bits(exponent, modulus)?
        }
        "ecdsa-sha2-nistp256" | "ecdsa-sha2-nistp384" | "ecdsa-sha2-nistp521" => {
            let curve = key_type.trim_start_matches("ecdsa-sha2-");
            ecdsa_point(&mut reader, curve)?
        }
        "sk-ssh-ed25519@openssh.com" => {
            ed25519_point(reader.string()?)?;
            application(reader.string()?)?;
            256
        }
        "sk-ecdsa-sha2-nistp256@openssh.com" => {
            let bits = ecdsa_point(&mut reader, "nistp256")?;
            application(reader.string()?)?;
            bits
        }
        _ => return Err(Refusal::Unsupported),
    };
    if !reader.0.is_empty() {
        return Err(Refusal::Malformed);
    }
    Ok(bits)
}

fn ed25519_point(point: &[u8]) -> Result<(), Refusal> {
    if point.len() == 32 {
        Ok(())
    } else {
        Err(Refusal::Malformed)
    }
}

/// The curve name and the uncompressed point of an ECDSA key; returns the bits of the curve.
fn ecdsa_point(reader: &mut Reader<'_>, curve: &str) -> Result<u32, Refusal> {
    if reader.string()? != curve.as_bytes() {
        return Err(Refusal::Malformed);
    }
    let (bits, length) = match curve {
        "nistp256" => (256, 65),
        "nistp384" => (384, 97),
        "nistp521" => (521, 133),
        _ => return Err(Refusal::Malformed),
    };
    let point = reader.string()?;
    if point.len() != length || point[0] != 4 {
        return Err(Refusal::Malformed);
    }
    Ok(bits)
}

/// The application string of a security key: text, at most 1 KiB.
fn application(value: &[u8]) -> Result<(), Refusal> {
    if value.len() <= 1024 && std::str::from_utf8(value).is_ok() {
        Ok(())
    } else {
        Err(Refusal::Malformed)
    }
}

/// The size of an RSA modulus in bits, after checking both numbers (SSH `mpint`, big-endian, a leading
/// zero byte only where the top bit would otherwise mark the number negative).
fn rsa_bits(exponent: &[u8], modulus: &[u8]) -> Result<u32, Refusal> {
    let exponent = mpint(exponent)?;
    let modulus = mpint(modulus)?;
    // The exponent is odd and larger than one; the modulus is odd.
    if exponent.last().is_none_or(|last| last & 1 == 0) || exponent == [1] {
        return Err(Refusal::Malformed);
    }
    if modulus.last().is_none_or(|last| last & 1 == 0) {
        return Err(Refusal::Malformed);
    }
    let top = modulus[0];
    let bits = u32::try_from(modulus.len()).map_err(|_| Refusal::Malformed)? * 8 - top.leading_zeros();
    if bits < MIN_RSA_BITS {
        Err(Refusal::Weak)
    } else if bits > MAX_RSA_BITS {
        Err(Refusal::Unsupported)
    } else {
        Ok(bits)
    }
}

/// The magnitude of a positive `mpint` without its sign byte.
fn mpint(bytes: &[u8]) -> Result<&[u8], Refusal> {
    match bytes {
        [] => Err(Refusal::Malformed),
        // Negative numbers are no keys.
        [first, ..] if first & 0x80 != 0 => Err(Refusal::Malformed),
        // A leading zero is allowed only in front of a byte whose top bit is set.
        [0, rest @ ..] if rest.first().is_some_and(|b| b & 0x80 != 0) => Ok(rest),
        [0, ..] => Err(Refusal::Malformed),
        other => Ok(other),
    }
}

/// A bounds-checked reader of SSH `string` values (a 32-bit big-endian length and the bytes).
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn string(&mut self) -> Result<&'a [u8], Refusal> {
        let (length, rest) = self.0.split_first_chunk::<4>().ok_or(Refusal::Malformed)?;
        let length = usize::try_from(u32::from_be_bytes(*length)).map_err(|_| Refusal::Malformed)?;
        if rest.len() < length {
            return Err(Refusal::Malformed);
        }
        let (value, rest) = rest.split_at(length);
        self.0 = rest;
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn string(out: &mut Vec<u8>, value: &[u8]) {
        out.extend_from_slice(&u32::try_from(value.len()).unwrap().to_be_bytes());
        out.extend_from_slice(value);
    }

    fn line(type_name: &str, parts: &[&[u8]]) -> String {
        let mut blob = Vec::new();
        string(&mut blob, type_name.as_bytes());
        for part in parts {
            string(&mut blob, part);
        }
        format!("{type_name} {}", Base64::encode_string(&blob))
    }

    fn rsa(bits: usize) -> String {
        let mut modulus = vec![0u8; bits / 8 + 1];
        modulus[1] = 0xC0;
        *modulus.last_mut().unwrap() = 1;
        line("ssh-rsa", &[&[1, 0, 1], &modulus])
    }

    #[test]
    fn rsa_size_decides_between_weak_and_valid() {
        assert_eq!(parse_line(&rsa(2048)), Err(Refusal::Weak));
        assert_eq!(parse_line(&rsa(3072)).unwrap().bits, 3072);
        assert_eq!(parse_line(&rsa(4096)).unwrap().bits, 4096);
        assert_eq!(parse_line(&rsa(20480)), Err(Refusal::Unsupported));
    }

    #[test]
    fn dsa_is_weak_and_unknown_types_are_unsupported() {
        assert_eq!(parse_line("ssh-dss AAAA"), Err(Refusal::Weak));
        assert_eq!(parse_line("ssh-ed448 AAAA"), Err(Refusal::Unsupported));
        assert_eq!(
            parse_line("ssh-ed25519-cert-v01@openssh.com AAAA"),
            Err(Refusal::Unsupported)
        );
        assert_eq!(
            parse_line("command=\"ls\" ssh-ed25519 AAAA"),
            Err(Refusal::Malformed)
        );
    }

    #[test]
    fn damaged_input_is_malformed_and_never_panics() {
        let good = line("ssh-ed25519", &[&[7u8; 32]]);
        assert!(parse_line(&good).is_ok());
        for bad in [
            "",
            "ssh-ed25519",
            "ssh-ed25519 !!!!",
            "ssh-ed25519 AAAA",
            &line("ssh-ed25519", &[&[7u8; 31]]),
            &line("ssh-ed25519", &[&[7u8; 33]]),
            &line("ssh-ed25519", &[&[7u8; 32], b"extra"]),
            &format!("ssh-ed25519 {}", Base64::encode_string(&[0, 0, 0, 200, 1])),
            &format!("{good}\nssh-ed25519 AAAA"),
        ] {
            assert_eq!(parse_line(bad), Err(Refusal::Malformed), "{bad}");
        }
        // The type inside the blob has to match the text.
        let other = line("ecdsa-sha2-nistp256", &[b"nistp256", &[4u8; 65]]);
        let swapped = format!("ssh-ed25519 {}", other.split_once(' ').unwrap().1);
        assert_eq!(parse_line(&swapped), Err(Refusal::Malformed));
        // Every prefix of a valid line is handled without a panic.
        for end in 0..good.len() {
            let _ = parse_line(&good[..end]);
        }
    }

    #[test]
    fn ecdsa_and_security_keys_are_checked_by_their_fields() {
        let mut point = vec![4u8];
        point.extend([9u8; 64]);
        let p256 = line("ecdsa-sha2-nistp256", &[b"nistp256", &point]);
        assert_eq!(parse_line(&p256).unwrap().bits, 256);
        let wrong_curve = line("ecdsa-sha2-nistp256", &[b"nistp384", &point]);
        assert_eq!(parse_line(&wrong_curve), Err(Refusal::Malformed));
        let sk = line(
            "sk-ecdsa-sha2-nistp256@openssh.com",
            &[b"nistp256", &point, b"ssh:"],
        );
        assert_eq!(
            parse_line(&sk).unwrap().key_type,
            "sk-ecdsa-sha2-nistp256@openssh.com"
        );
        let sk_ed = line("sk-ssh-ed25519@openssh.com", &[&[3u8; 32], b"ssh:"]);
        assert_eq!(
            parse_line(&format!("{sk_ed} laptop key")).unwrap().comment,
            "laptop key"
        );
    }
}
