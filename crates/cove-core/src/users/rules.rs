//! The forms of user names, e-mail addresses and display names.

use crate::error::codes;

/// The longest user name, in characters.
pub const NAME_MAX_LEN: usize = 40;
/// The longest e-mail address, in bytes.
pub const EMAIL_MAX_LEN: usize = 254;
/// The longest display name, in characters.
pub const DISPLAY_NAME_MAX_LEN: usize = 100;

/// Checks a user name: letters, digits, `-`, `_` and `.`.
pub(crate) fn check_name(name: &str) -> Result<(), &'static str> {
    if name.is_empty() {
        return Err(codes::REQUIRED);
    }
    if name.chars().count() > NAME_MAX_LEN {
        return Err(codes::TOO_LONG);
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(codes::INVALID);
    }
    Ok(())
}

/// Checks an e-mail address.
pub(crate) fn check_email(email: &str) -> Result<(), &'static str> {
    if email.is_empty() {
        return Err(codes::REQUIRED);
    }
    if email.len() > EMAIL_MAX_LEN {
        return Err(codes::TOO_LONG);
    }
    match email.split_once('@') {
        Some((local, domain)) if !local.is_empty() && !domain.is_empty() && !domain.contains('@') => {}
        _ => return Err(codes::INVALID),
    }
    if email.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(codes::INVALID);
    }
    Ok(())
}

/// Checks a display name (already trimmed): no control characters.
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
