//! The forms of an organization's fields, compatible with Gitea (E05.10). Names follow the rules of user
//! names (one namespace: `users::rules::check_name`), display names those of users.
//!
//! The length limits are Gitea's (MIT), v1.27.3, `services/forms/org.go` (`CreateOrgForm`,
//! `UpdateOrgSettingForm`: description and website `MaxSize(255)`), see THIRD-PARTY-NOTICES.md.

use crate::error::codes;
use crate::repos::rules as repo_rules;

/// The longest description of an organization, in characters (Gitea: `MaxSize(255)`).
pub const ORG_DESCRIPTION_MAX_LEN: usize = 255;
/// The longest website of an organization, in characters (Gitea: `MaxSize(255)`).
pub const ORG_WEBSITE_MAX_LEN: usize = 255;

/// Checks a description: at most [`ORG_DESCRIPTION_MAX_LEN`] characters, line breaks but no other control
/// characters. Codes: `too_long`, `invalid`.
pub(crate) fn check_description(description: &str) -> Result<(), &'static str> {
    if description.chars().count() > ORG_DESCRIPTION_MAX_LEN {
        return Err(codes::TOO_LONG);
    }
    repo_rules::check_description(description)
}

/// Checks a website: empty, or an http or https URL of at most [`ORG_WEBSITE_MAX_LEN`] characters with
/// the rules of a repository's website. Codes: `too_long`, `invalid`.
pub(crate) fn check_website(website: &str) -> Result<(), &'static str> {
    if website.chars().count() > ORG_WEBSITE_MAX_LEN {
        return Err(codes::TOO_LONG);
    }
    repo_rules::check_website(website)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptions_and_websites() {
        assert_eq!(check_description(""), Ok(()));
        assert_eq!(check_description("Line one\nline two"), Ok(()));
        assert_eq!(check_description(&"d".repeat(255)), Ok(()));
        assert_eq!(check_description(&"d".repeat(256)), Err(codes::TOO_LONG));
        assert_eq!(check_description("bell\u{7}"), Err(codes::INVALID));
        assert_eq!(check_website(""), Ok(()));
        assert_eq!(check_website("https://example.org/team"), Ok(()));
        let long = format!("https://example.org/{}", "p".repeat(236));
        assert_eq!(long.chars().count(), 256);
        assert_eq!(check_website(&long), Err(codes::TOO_LONG));
        assert_eq!(check_website("ftp://example.org"), Err(codes::INVALID));
    }
}
