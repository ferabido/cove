//! The forms of user names, e-mail addresses and display names, compatible with Gitea (E04.1).
//!
//! Ported from Gitea (MIT), v1.27.3: `modules/validation/helpers.go` (`IsValidUsername`),
//! `models/user/user.go` (`reservedUsernames`, `reservedUserPatterns`, `IsUsableUsername`, the e-mail
//! pattern), `models/db/name.go` (`IsUsableName`), `models/user/email_address.go` (`validateEmailBasic`)
//! and the length limits of `services/forms`. See THIRD-PARTY-NOTICES.md.

use crate::error::codes;

/// The longest user name, in characters (Gitea: `MaxSize(40)`).
pub const NAME_MAX_LEN: usize = 40;
/// The longest e-mail address, in bytes (Gitea: `MaxSize(254)`).
pub const EMAIL_MAX_LEN: usize = 254;
/// The longest display name, in characters (Gitea: `MaxSize(100)` of the full name).
pub const DISPLAY_NAME_MAX_LEN: usize = 100;

/// Names Gitea reserves for its own routes and users, compared in lowercase (`reservedUsernames`).
const GITEA_RESERVED_NAMES: &[&str] = &[
    ".",
    "..",
    ".well-known",
    "api",
    "metrics",
    "v2",
    "assets",
    "attachments",
    "avatar",
    "avatars",
    "repo-avatars",
    "captcha",
    "login",
    "org",
    "repo",
    "user",
    "explore",
    "issues",
    "pulls",
    "milestones",
    "notifications",
    "favicon.ico",
    "manifest.json",
    "robots.txt",
    "sitemap.xml",
    "ssh_info",
    "swagger.v1.json",
    "openapi3.v1.json",
    "ghost",
    "gitea-actions",
];

/// Names ferabido-cove reserves in addition, for its own top-level routes (not from Gitea). Like Gitea, `admin`
/// is not reserved: administration lives under `/-/admin`.
const COVE_RESERVED_NAMES: &[&str] = &["healthz", "mcp"];

/// Name endings Gitea reserves for per-user files (`reservedUserPatterns`: `*.keys`, ...).
const RESERVED_SUFFIXES: &[&str] = &[".keys", ".gpg", ".rss", ".atom", ".png"];

/// Checks a user name: Gitea's `IsUsableUsername`.
///
/// - 1 to [`NAME_MAX_LEN`] characters: ASCII letters and digits, `-`, `_` and `.`;
/// - it starts with a letter or digit, does not end with `-`, `_` or `.`, and has no two of them in a row;
/// - it is not reserved (`api`, `login`, `ghost`, ... and names ending in `.keys`, `.png`, ...), compared
///   in lowercase.
///
/// Codes: `required`, `too_long`, `invalid`, `reserved`.
pub(crate) fn check_name(name: &str) -> Result<(), &'static str> {
    if name.is_empty() {
        return Err(codes::REQUIRED);
    }
    if name.chars().count() > NAME_MAX_LEN {
        return Err(codes::TOO_LONG);
    }
    if !is_valid_name_form(name) {
        return Err(codes::INVALID);
    }
    let lower = lower_name(name);
    if GITEA_RESERVED_NAMES.contains(&lower.as_str())
        || COVE_RESERVED_NAMES.contains(&lower.as_str())
        || RESERVED_SUFFIXES.iter().any(|suffix| lower.ends_with(suffix))
    {
        return Err(codes::RESERVED);
    }
    Ok(())
}

/// Gitea's `^[\da-zA-Z][-.\w]*$` and not `[-._]{2,}|[-._]$` (`\w` is ASCII `[0-9A-Za-z_]` in Go).
fn is_valid_name_form(name: &str) -> bool {
    let bytes = name.as_bytes();
    let separator = |b: u8| matches!(b, b'-' | b'.' | b'_');
    let Some((&first, rest)) = bytes.split_first() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && rest.iter().all(|&b| b.is_ascii_alphanumeric() || separator(b))
        && !bytes
            .windows(2)
            .any(|pair| separator(pair[0]) && separator(pair[1]))
        && !separator(*bytes.last().unwrap_or(&first))
}

/// Checks an e-mail address: Gitea's `validateEmailBasic`.
///
/// - at most [`EMAIL_MAX_LEN`] bytes;
/// - a local part of ASCII letters, digits and `.!#$%&'*+-/=?^_`{|}~`, not starting with `-`, and without a
///   leading, trailing or doubled dot (what Go's address parser adds to Gitea's pattern);
/// - `@` and a domain of dot-separated labels of letters, digits and `-` (1 to 63 characters, not starting
///   or ending with `-`).
///
/// Codes: `required`, `too_long`, `invalid`. Domain allow and block lists are a later setting.
pub(crate) fn check_email(email: &str) -> Result<(), &'static str> {
    if email.is_empty() {
        return Err(codes::REQUIRED);
    }
    if email.len() > EMAIL_MAX_LEN {
        return Err(codes::TOO_LONG);
    }
    let Some((local, domain)) = email.split_once('@') else {
        return Err(codes::INVALID);
    };
    let local_ok = !local.is_empty()
        && local.bytes().all(is_local_part_byte)
        && !local.starts_with('-')
        && !local.starts_with('.')
        && !local.ends_with('.')
        && !local.contains("..");
    let domain_ok = domain.split('.').all(is_domain_label);
    if local_ok && domain_ok {
        Ok(())
    } else {
        Err(codes::INVALID)
    }
}

/// The local-part characters of Gitea's pattern `[a-zA-Z0-9.!#$%&'*+-/=?^_`{|}~]`. Its `+-/` is a range
/// that also admits `,`, which Go's address parser then refuses; it is left out here.
fn is_local_part_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b".!#$%&'*+-/=?^_`{|}~".contains(&b)
}

/// `[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?`
fn is_domain_label(label: &str) -> bool {
    let bytes = label.as_bytes();
    (1..=63).contains(&bytes.len())
        && bytes.iter().all(|&b| b.is_ascii_alphanumeric() || b == b'-')
        && bytes[0] != b'-'
        && bytes[bytes.len() - 1] != b'-'
}

/// Checks a display name (already trimmed): at most [`DISPLAY_NAME_MAX_LEN`] characters, no control
/// characters. Codes: `too_long`, `invalid`.
pub(crate) fn check_display_name(display_name: &str) -> Result<(), &'static str> {
    if display_name.chars().count() > DISPLAY_NAME_MAX_LEN {
        return Err(codes::TOO_LONG);
    }
    if display_name.chars().any(char::is_control) {
        return Err(codes::INVALID);
    }
    Ok(())
}

/// The form of a name used for uniqueness and lookups. Valid names are ASCII.
pub(crate) fn lower_name(name: &str) -> String {
    name.to_ascii_lowercase()
}

/// The form of an e-mail address used for uniqueness and lookups.
pub(crate) fn lower_email(email: &str) -> String {
    email.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_names() {
        for name in [
            "a",
            "A",
            "9",
            "alice",
            "Alice_Liddell",
            "a.b-c_d",
            "user1",
            "0x41",
            "abcdefghij0123456789abcdefghij0123456789",
            "keys",
            "my.keyser",
            "admin",
            "administrator",
        ] {
            assert_eq!(check_name(name), Ok(()), "{name}");
        }
    }

    #[test]
    fn invalid_name_forms() {
        let too_long = "a".repeat(41);
        let cases = [
            ("", codes::REQUIRED),
            (too_long.as_str(), codes::TOO_LONG),
            ("-alice", codes::INVALID),
            ("_alice", codes::INVALID),
            (".alice", codes::INVALID),
            ("alice-", codes::INVALID),
            ("alice.", codes::INVALID),
            ("alice_", codes::INVALID),
            ("al--ice", codes::INVALID),
            ("al._ice", codes::INVALID),
            ("al..ice", codes::INVALID),
            ("al ice", codes::INVALID),
            ("al@ice", codes::INVALID),
            ("alïce", codes::INVALID),
            ("al/ice", codes::INVALID),
            ("al+ice", codes::INVALID),
        ];
        for (name, code) in cases {
            assert_eq!(check_name(name), Err(code), "{name:?}");
        }
    }

    #[test]
    fn reserved_names_without_regard_to_case() {
        for name in [
            "api",
            "API",
            "Login",
            "ghost",
            "gitea-actions",
            "favicon.ico",
            "robots.txt",
            "ssh_info",
            "openapi3.v1.json",
            "MCP",
            "healthz",
            "alice.keys",
            "alice.GPG",
            "feed.rss",
            "feed.atom",
            "logo.png",
        ] {
            assert_eq!(check_name(name), Err(codes::RESERVED), "{name}");
        }
        // Forms that cannot be names at all are invalid before they are reserved.
        for name in [".", "..", ".well-known"] {
            assert_eq!(check_name(name), Err(codes::INVALID), "{name}");
        }
    }

    #[test]
    fn email_addresses() {
        for email in [
            "alice@example.com",
            "Alice.Liddell+forge@Example.COM",
            "a@b",
            "o'hara@example.co.uk",
            "x_y-z@sub-domain.example",
            "a!#$%&'*+/=?^_`{|}~@example.com",
        ] {
            assert_eq!(check_email(email), Ok(()), "{email}");
        }
        let long = format!("{}@example.com", "a".repeat(250));
        let cases = [
            ("", codes::REQUIRED),
            (long.as_str(), codes::TOO_LONG),
            ("alice", codes::INVALID),
            ("@example.com", codes::INVALID),
            ("alice@", codes::INVALID),
            ("-alice@example.com", codes::INVALID),
            (".alice@example.com", codes::INVALID),
            ("alice.@example.com", codes::INVALID),
            ("al..ice@example.com", codes::INVALID),
            ("al,ice@example.com", codes::INVALID),
            ("al ice@example.com", codes::INVALID),
            ("alice@exam ple.com", codes::INVALID),
            ("alice@-example.com", codes::INVALID),
            ("alice@example-.com", codes::INVALID),
            ("alice@example..com", codes::INVALID),
            ("alice@example.com.", codes::INVALID),
            ("alice@@example.com", codes::INVALID),
            ("alïce@example.com", codes::INVALID),
            ("alice@exämple.com", codes::INVALID),
        ];
        for (email, code) in cases {
            assert_eq!(check_email(email), Err(code), "{email:?}");
        }
        let label = "a".repeat(63);
        assert_eq!(check_email(&format!("x@{label}.com")), Ok(()));
        assert_eq!(check_email(&format!("x@{label}a.com")), Err(codes::INVALID));
    }

    #[test]
    fn display_names() {
        assert_eq!(check_display_name(""), Ok(()));
        assert_eq!(check_display_name("Alice Liddell – Wunderland"), Ok(()));
        assert_eq!(check_display_name(&"x".repeat(100)), Ok(()));
        assert_eq!(check_display_name(&"x".repeat(101)), Err(codes::TOO_LONG));
        assert_eq!(check_display_name("a\nb"), Err(codes::INVALID));
        assert_eq!(check_display_name("a\u{7}b"), Err(codes::INVALID));
    }
}
