//! Page names (E17.1): how the name of a wiki page maps to a path in the wiki repository.
//!
//! The mapping follows Gitea so that wikis move between the two without renaming files:
//!
//! - a page is the Markdown file `<name>.md`; a space in a title is a dash in the file name
//!   (`My page` is `My-page.md`); pages may live in folders (`guide/Install` is `guide/Install.md`);
//! - the **name** of a page is its path without the `.md`, with dashes; the **title** is the last segment
//!   with the dashes read as spaces;
//! - `Home` is the front page, `_Sidebar` and `_Footer` (in the root) are shown beside every page and are
//!   not listed as pages;
//! - the other segments may not start with `_` or `.`, so the names the web interface uses for its own
//!   pages (`_pages`, `_new`, `_edit`) can never be a page.

use crate::error::codes;

/// The front page.
pub const HOME: &str = "Home";
/// The page shown beside every page.
pub const SIDEBAR: &str = "_Sidebar";
/// The page shown below every page.
pub const FOOTER: &str = "_Footer";

/// The most characters of one segment of a name.
pub const SEGMENT_MAX_CHARS: usize = 128;
/// The most bytes of a whole name.
pub const NAME_MAX_BYTES: usize = 512;
/// The most folders a name may have (segments minus one).
pub const MAX_DEPTH: usize = 6;

/// Characters no segment may contain (they would break URLs, paths or links).
const FORBIDDEN: &[char] = &[
    '\\', ':', '*', '?', '"', '<', '>', '|', '#', '%', '[', ']', '{', '}', '^', '~', '`',
];

/// Whether `name` is one of the two special pages.
pub fn is_special(name: &str) -> bool {
    name == SIDEBAR || name == FOOTER
}

/// The canonical name of what a caller typed: the optional `.md` is removed, spaces become dashes and
/// the name is checked. The error is a detail code of [`codes`].
///
/// ```
/// use cove_core::wiki::canonical_name;
/// assert_eq!(canonical_name("guide/My page.md").as_deref(), Ok("guide/My-page"));
/// assert!(canonical_name("../x").is_err());
/// ```
pub fn canonical_name(input: &str) -> Result<String, &'static str> {
    let trimmed = input.trim().trim_matches('/');
    if trimmed.is_empty() {
        return Err(codes::REQUIRED);
    }
    let trimmed = trimmed.strip_suffix(".md").unwrap_or(trimmed);
    if trimmed.len() > NAME_MAX_BYTES {
        return Err(codes::TOO_LONG);
    }
    let name: String = trimmed.chars().map(|c| if c == ' ' { '-' } else { c }).collect();
    let segments: Vec<&str> = name.split('/').collect();
    if segments.len() > MAX_DEPTH + 1 {
        return Err(codes::OUT_OF_RANGE);
    }
    if is_special(&name) {
        return Ok(name);
    }
    for segment in &segments {
        check_segment(segment)?;
    }
    Ok(name)
}

fn check_segment(segment: &str) -> Result<(), &'static str> {
    if segment.is_empty() {
        return Err(codes::INVALID);
    }
    if segment.chars().count() > SEGMENT_MAX_CHARS {
        return Err(codes::TOO_LONG);
    }
    if segment.starts_with(['.', '_', '-']) || segment.ends_with(['.', '-']) {
        return Err(codes::INVALID);
    }
    if segment
        .chars()
        .any(|c| c.is_control() || FORBIDDEN.contains(&c) || c.is_whitespace())
    {
        return Err(codes::INVALID);
    }
    Ok(())
}

/// The path of the file of a page in the wiki repository.
pub fn file_path(name: &str) -> String {
    format!("{name}.md")
}

/// The page a file path of the wiki repository is, `None` for other files (images, other documents) and
/// for names a page cannot have.
pub fn name_of_path(path: &str) -> Option<String> {
    let name = path.strip_suffix(".md")?;
    canonical_name(name).ok().filter(|n| n == name)
}

/// The title of a page: the last segment with dashes read as spaces.
pub fn title_of(name: &str) -> String {
    let last = name.rsplit('/').next().unwrap_or(name);
    let last = if is_special(last) { &last[1..] } else { last };
    last.replace('-', " ")
}

/// The name as people read it: dashes as spaces, folders kept.
pub fn display_name(name: &str) -> String {
    name.replace('-', " ")
}

/// The folder of a page (without a trailing `/`), empty for the root.
pub fn folder_of(name: &str) -> &str {
    name.rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// Whether `path` may be written as an asset (an image or another file the pages use): below
/// `assets/` or any folder, not a page, no hidden segment, only the characters of page names.
pub fn check_asset_path(path: &str) -> Result<String, &'static str> {
    let path = path.trim().trim_matches('/');
    if path.is_empty() {
        return Err(codes::REQUIRED);
    }
    if path.len() > NAME_MAX_BYTES {
        return Err(codes::TOO_LONG);
    }
    let path: String = path.chars().map(|c| if c == ' ' { '-' } else { c }).collect();
    let segments: Vec<&str> = path.split('/').collect();
    if segments.len() > MAX_DEPTH + 1 {
        return Err(codes::OUT_OF_RANGE);
    }
    for segment in &segments {
        check_segment(segment)?;
    }
    if path.ends_with(".md") {
        return Err(codes::INVALID);
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_gitea() {
        assert_eq!(canonical_name("Home").unwrap(), "Home");
        assert_eq!(canonical_name(" My page ").unwrap(), "My-page");
        assert_eq!(canonical_name("My page.md").unwrap(), "My-page");
        assert_eq!(
            canonical_name("/guide/Install notes/").unwrap(),
            "guide/Install-notes"
        );
        assert_eq!(canonical_name("Zeitplan für Jörg").unwrap(), "Zeitplan-für-Jörg");
        assert_eq!(canonical_name("_Sidebar").unwrap(), "_Sidebar");
        assert_eq!(canonical_name("_Footer").unwrap(), "_Footer");
    }

    #[test]
    fn bad_names_are_refused() {
        for bad in [
            "",
            "  ",
            "..",
            "a/../b",
            "a//b",
            ".hidden",
            "a/.git",
            "_new",
            "_pages",
            "a/_Sidebar",
            "a:b",
            "a#b",
            "a?b",
            "a\\b",
            "a%20b",
            "-a",
            "a-",
            "a.",
            "tab\there",
            "line\nbreak",
        ] {
            assert!(canonical_name(bad).is_err(), "{bad:?}");
        }
        assert_eq!(canonical_name(&"x".repeat(129)), Err(codes::TOO_LONG));
        assert_eq!(canonical_name("a/b/c/d/e/f/g/h"), Err(codes::OUT_OF_RANGE));
        assert_eq!(
            canonical_name(&format!("{}/{}", "x".repeat(300), "y".repeat(300))),
            Err(codes::TOO_LONG)
        );
    }

    #[test]
    fn names_and_paths_map_both_ways() {
        assert_eq!(file_path("guide/Install"), "guide/Install.md");
        assert_eq!(name_of_path("guide/Install.md").as_deref(), Some("guide/Install"));
        assert_eq!(name_of_path("_Sidebar.md").as_deref(), Some("_Sidebar"));
        assert_eq!(name_of_path("images/logo.png"), None);
        assert_eq!(name_of_path(".hidden.md"), None);
        assert_eq!(name_of_path("a b.md"), None);
        assert_eq!(title_of("guide/Install-notes"), "Install notes");
        assert_eq!(title_of("_Sidebar"), "Sidebar");
        assert_eq!(display_name("guide/Install-notes"), "guide/Install notes");
        assert_eq!(folder_of("guide/x/Install"), "guide/x");
        assert_eq!(folder_of("Home"), "");
    }

    #[test]
    fn asset_paths_are_checked() {
        assert_eq!(
            check_asset_path("images/logo one.png").unwrap(),
            "images/logo-one.png"
        );
        assert!(check_asset_path("page.md").is_err());
        assert!(check_asset_path("../x.png").is_err());
        assert!(check_asset_path(".git/config").is_err());
    }
}
