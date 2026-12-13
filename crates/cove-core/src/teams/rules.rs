//! The forms of a team's fields, compatible with Gitea (E05.11).
//!
//! The rules are Gitea's (MIT), `services/forms/org.go` (`CreateTeamForm`: team name `Required;
//! AlphaDashDot;MaxSize(255)`, description `MaxSize(255)`), see THIRD-PARTY-NOTICES.md.

use crate::error::codes;
use crate::orgs::rules as org_rules;

/// The longest team name, in characters (Gitea: `MaxSize(255)`).
pub const TEAM_NAME_MAX_LEN: usize = 255;

/// Checks a team name: ASCII letters, digits, `-`, `_` and `.`, at least one and at most
/// [`TEAM_NAME_MAX_LEN`] characters. Codes: `required`, `too_long`, `invalid`.
pub(crate) fn check_name(name: &str) -> Result<(), &'static str> {
    if name.is_empty() {
        return Err(codes::REQUIRED);
    }
    if name.chars().count() > TEAM_NAME_MAX_LEN {
        return Err(codes::TOO_LONG);
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(codes::INVALID);
    }
    Ok(())
}

/// The name compared without regard to case.
pub(crate) fn lower_name(name: &str) -> String {
    name.to_ascii_lowercase()
}

/// Checks a description: as an organization's (at most 255 characters, no control characters but line
/// breaks). Codes: `too_long`, `invalid`.
pub(crate) fn check_description(description: &str) -> Result<(), &'static str> {
    org_rules::check_description(description)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn team_names() {
        assert_eq!(check_name("Developers"), Ok(()));
        assert_eq!(check_name("web-team_2.0"), Ok(()));
        assert_eq!(check_name(""), Err(codes::REQUIRED));
        assert_eq!(check_name("two words"), Err(codes::INVALID));
        assert_eq!(check_name("ümlaut"), Err(codes::INVALID));
        assert_eq!(check_name(&"t".repeat(255)), Ok(()));
        assert_eq!(check_name(&"t".repeat(256)), Err(codes::TOO_LONG));
        assert_eq!(lower_name("Devs"), "devs");
    }
}
