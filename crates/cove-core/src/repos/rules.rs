//! The forms of repository names, descriptions, websites and branch names, compatible with Gitea (E05.1,
//! E05.6).
//!
//! Ported from Gitea (MIT), v1.27.3: `models/repo/repo.go` (`IsUsableRepoName`: the valid and invalid name
//! patterns, `reservedRepoNames`, `reservedRepoNamePatterns`), `models/db/name.go` (`IsUsableName`),
//! `modules/git/ref.go` (`IsValidRefPattern`), `modules/validation/helpers.go` (`IsValidURL`) and the
//! length limits of `services/forms/repo_form.go` (`CreateRepoForm`, `RepoSettingForm`). See
//! THIRD-PARTY-NOTICES.md.

use crate::error::codes;

/// The longest repository name, in characters (Gitea: `MaxSize(100)`).
pub const REPO_NAME_MAX_LEN: usize = 100;
/// The longest description, in characters (Gitea: `MaxSize(2048)`).
pub const DESCRIPTION_MAX_LEN: usize = 2048;
/// The longest default branch name, in bytes (Gitea: `MaxSize(100)`).
pub const BRANCH_MAX_LEN: usize = 100;
/// The longest website, in characters (Gitea's `RepoSettingForm`: `MaxSize(1024)`).
pub const WEBSITE_MAX_LEN: usize = 1024;

/// Names Gitea reserves for repositories (`reservedRepoNames`), compared in lowercase.
const RESERVED_NAMES: &[&str] = &[".", "..", "-"];

/// Name endings Gitea reserves for repositories (`reservedRepoNamePatterns`: `*.wiki`, `*.git`, ...),
/// compared in lowercase.
const RESERVED_SUFFIXES: &[&str] = &[".wiki", ".git", ".rss", ".atom"];

/// Checks a repository name: Gitea's `IsUsableRepoName`.
///
/// - 1 to [`REPO_NAME_MAX_LEN`] characters: ASCII letters and digits, `-`, `_` and `.`;
/// - no two dots in a row;
/// - not reserved (`.`, `..`, `-`) and not ending in `.git`, `.wiki`, `.rss` or `.atom`, compared in
///   lowercase.
///
/// Codes: `required`, `too_long`, `invalid`, `reserved`.
pub(crate) fn check_name(name: &str) -> Result<(), &'static str> {
    if name.is_empty() {
        return Err(codes::REQUIRED);
    }
    if name.chars().count() > REPO_NAME_MAX_LEN {
        return Err(codes::TOO_LONG);
    }
    // `^[-.\w]+$` (`\w` is ASCII `[0-9A-Za-z_]` in Go) and not `[.]{2,}`.
    let valid_form = name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
        && !name.contains("..");
    if !valid_form {
        return Err(codes::INVALID);
    }
    let lower = lower_name(name);
    if RESERVED_NAMES.contains(&lower.as_str())
        || RESERVED_SUFFIXES.iter().any(|suffix| lower.ends_with(suffix))
    {
        return Err(codes::RESERVED);
    }
    Ok(())
}

/// Checks a description: at most [`DESCRIPTION_MAX_LEN`] characters. Line breaks are allowed, other
/// control characters are not. Codes: `too_long`, `invalid`.
pub(crate) fn check_description(description: &str) -> Result<(), &'static str> {
    if description.chars().count() > DESCRIPTION_MAX_LEN {
        return Err(codes::TOO_LONG);
    }
    if description
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(codes::INVALID);
    }
    Ok(())
}

/// Checks a website: empty (none), or an absolute `http` or `https` URL of at most [`WEBSITE_MAX_LEN`]
/// characters (Gitea's `ValidUrl`: `IsValidURL`, the scheme in any case, a port of digits only).
///
/// ferabido-cove refuses in addition: white space and control characters anywhere, a URL without a host, and
/// a user name or password in it (it is shown to everyone who may read the repository).
///
/// Codes: `too_long`, `invalid`.
pub(crate) fn check_website(website: &str) -> Result<(), &'static str> {
    if website.is_empty() {
        return Ok(());
    }
    if website.chars().count() > WEBSITE_MAX_LEN {
        return Err(codes::TOO_LONG);
    }
    // ferabido-cove, not Gitea: the form first, since the URL parser would also read `http:example.com` or
    // `http:/x` as http URLs; no white space anywhere.
    let Some((scheme, rest)) = website.split_once("://") else {
        return Err(codes::INVALID);
    };
    let http = scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https");
    // Neither `https:///path` nor backslashes, which the parser would take for `/`.
    if !http
        || rest.starts_with('/')
        || website.contains('\\')
        || website.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(codes::INVALID);
    }
    match url::Url::parse(website) {
        Ok(url)
            if matches!(url.scheme(), "http" | "https")
                // ferabido-cove, not Gitea: a host, and no credentials.
                && url.host_str().is_some_and(|host| !host.is_empty())
                && url.username().is_empty()
                && url.password().is_none() =>
        {
            Ok(())
        }
        _ => Err(codes::INVALID),
    }
}

/// Checks a branch name (the short name, `main`): Gitea's `IsValidRefPattern` and its `MaxSize(100)`.
///
/// Not allowed: ASCII control characters, space, `\`, `~`, `^`, `:`, `?`, `*` and `[` anywhere; a leading
/// `/` or `.`; `/.`; `.lock` at the end or before a `/`; `..`; `//`; `@{`; a trailing `/` or `.`; the name
/// `@`. ferabido-cove refuses in addition (as `git branch` does) a leading `-` and the name `HEAD`.
///
/// Codes: `required`, `too_long`, `invalid`.
pub(crate) fn check_branch(branch: &str) -> Result<(), &'static str> {
    if branch.is_empty() {
        return Err(codes::REQUIRED);
    }
    if branch.len() > BRANCH_MAX_LEN {
        return Err(codes::TOO_LONG);
    }
    let bad_char = branch
        .bytes()
        .any(|b| b < 0x20 || b == 0x7f || b" \\~^:?*[".contains(&b));
    let invalid = bad_char
        || branch.starts_with(['/', '.'])
        || branch.contains("/.")
        || branch.ends_with(".lock")
        || branch.contains(".lock/")
        || branch.contains("..")
        || branch.contains("//")
        || branch.contains("@{")
        || branch.ends_with(['/', '.'])
        || branch == "@"
        // ferabido-cove, not Gitea: what `git branch` refuses as well.
        || branch.starts_with('-')
        || branch == "HEAD";
    if invalid { Err(codes::INVALID) } else { Ok(()) }
}

/// The form of a repository name used for uniqueness and lookups. Valid names are ASCII.
pub(crate) fn lower_name(name: &str) -> String {
    name.to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_names() {
        let longest = "a".repeat(100);
        for name in [
            "a",
            "ferabido-cove",
            "My_Repo.rs",
            ".dotfiles",
            "-dash",
            "_under",
            "a.b",
            "a-.b_",
            "wiki",
            "git",
            "x.gits",
            longest.as_str(),
        ] {
            assert_eq!(check_name(name), Ok(()), "{name}");
        }
    }

    #[test]
    fn invalid_and_reserved_names() {
        let too_long = "a".repeat(101);
        let cases = [
            ("", codes::REQUIRED),
            (too_long.as_str(), codes::TOO_LONG),
            ("a..b", codes::INVALID),
            ("..", codes::INVALID),
            ("a b", codes::INVALID),
            ("a/b", codes::INVALID),
            ("ä", codes::INVALID),
            ("a+b", codes::INVALID),
            (".", codes::RESERVED),
            ("-", codes::RESERVED),
            ("repo.git", codes::RESERVED),
            ("Repo.GIT", codes::RESERVED),
            ("docs.wiki", codes::RESERVED),
            ("feed.rss", codes::RESERVED),
            ("feed.Atom", codes::RESERVED),
        ];
        for (name, code) in cases {
            assert_eq!(check_name(name), Err(code), "{name:?}");
        }
    }

    #[test]
    fn descriptions() {
        assert_eq!(check_description(""), Ok(()));
        assert_eq!(check_description("Two lines\nwith\ttabs\r\n"), Ok(()));
        assert_eq!(check_description(&"é".repeat(2048)), Ok(()));
        assert_eq!(check_description(&"é".repeat(2049)), Err(codes::TOO_LONG));
        assert_eq!(check_description("bell\u{7}"), Err(codes::INVALID));
    }

    #[test]
    fn websites() {
        let longest = format!("https://example.com/{}", "a".repeat(WEBSITE_MAX_LEN - 20));
        for website in [
            "",
            "http://example.com",
            "https://example.com/",
            "HTTPS://Example.COM/path?q=1#top",
            "http://example.com:8080/x",
            "http://[::1]:3000/",
            "http://192.168.1.10",
            "https://bücher.example/",
            "https://example.com/a%20b",
            longest.as_str(),
        ] {
            assert_eq!(check_website(website), Ok(()), "{website:?}");
        }
        let too_long = format!("{longest}a");
        assert_eq!(check_website(&too_long), Err(codes::TOO_LONG));
        for website in [
            "example.com",
            "ftp://example.com",
            "javascript:alert(1)",
            "mailto:a@example.com",
            "http:example.com",
            "http:/example.com",
            "http://",
            "https:///path",
            "http://exa mple.com",
            "http://example.com/a b",
            " http://example.com",
            "http://example.com\n",
            "http://example.com:80a/",
            "http://user:secret@example.com/",
            "http://user@example.com/",
            "http://[::1/",
            "http://example.com\\path",
            "http:\\\\example.com",
        ] {
            assert_eq!(check_website(website), Err(codes::INVALID), "{website:?}");
        }
    }

    #[test]
    fn branch_names() {
        let longest = "b".repeat(100);
        for branch in [
            "main",
            "feature/x",
            "release-1.0",
            "a.b",
            "ünïcode",
            "x@y",
            longest.as_str(),
        ] {
            assert_eq!(check_branch(branch), Ok(()), "{branch}");
        }
        let too_long = "b".repeat(101);
        assert_eq!(check_branch(""), Err(codes::REQUIRED));
        assert_eq!(check_branch(&too_long), Err(codes::TOO_LONG));
        for branch in [
            "a b", "a\\b", "a~1", "a^", "a:b", "a?", "a*", "a[b", "a\u{7f}", "a\tb", "/a", ".a", "a/.b",
            "a.lock", "a.lock/b", "a..b", "a//b", "a@{1}", "a/", "a.", "@", "-a", "HEAD",
        ] {
            assert_eq!(check_branch(branch), Err(codes::INVALID), "{branch:?}");
        }
    }
}
