//! Relative links and images of a repository document, resolved against the repository's URLs.

/// Where the files of a repository are served, for resolving the relative links and images of a document
/// that lives in it. The caller builds these from its routes; this crate knows no routes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RepoLinks {
    /// Base of the page of a file, e.g. `/alice/app/blob/main`. A link to `docs/a.md` becomes
    /// `/alice/app/blob/main/docs/a.md`.
    pub blob_base: String,
    /// Base of a directory page, e.g. `/alice/app/tree/main`. Used for links ending in `/`.
    pub tree_base: String,
    /// Base of the raw file, e.g. `/alice/app/raw/main`. Images and other embedded files use it.
    pub raw_base: String,
    /// The directory of the document inside the repository, without slashes at the ends (empty for the
    /// root). Relative paths start here; paths starting with `/` start at the repository root.
    pub dir: String,
}

/// Which base a URL is resolved against.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Target {
    Link,
    Embed,
}

impl RepoLinks {
    /// The rewritten URL, or `None` when `url` is not a relative repository path (absolute URLs,
    /// protocol-relative URLs, `#fragment` and `?query` only, `mailto:`).
    pub(crate) fn resolve(&self, url: &str, target: Target) -> Option<String> {
        let url = url.trim();
        if url.is_empty() || url.starts_with('#') || url.starts_with('?') || url.starts_with("//") {
            return None;
        }
        if has_scheme(url) {
            return None;
        }
        let (rest, fragment) = match url.split_once('#') {
            Some((r, f)) => (r, Some(f)),
            None => (url, None),
        };
        let (path, query) = match rest.split_once('?') {
            Some((p, q)) => (p, Some(q)),
            None => (rest, None),
        };
        let mut segments: Vec<&str> = if path.starts_with('/') {
            Vec::new()
        } else {
            self.dir.split('/').filter(|s| !s.is_empty()).collect()
        };
        for segment in path.split('/') {
            match segment {
                "" | "." => {}
                ".." => {
                    segments.pop();
                }
                other => segments.push(other),
            }
        }
        let base = match target {
            Target::Embed => &self.raw_base,
            Target::Link if path.ends_with('/') || segments.is_empty() => &self.tree_base,
            Target::Link => &self.blob_base,
        };
        let mut out = base.trim_end_matches('/').to_string();
        for segment in &segments {
            out.push('/');
            out.push_str(segment);
        }
        if path.ends_with('/') && !segments.is_empty() {
            out.push('/');
        }
        if let Some(query) = query {
            out.push('?');
            out.push_str(query);
        }
        if let Some(fragment) = fragment {
            out.push('#');
            out.push_str(fragment);
        }
        Some(out)
    }
}

/// Whether the URL starts with a scheme (`https:`, `mailto:`, `javascript:`, `data:`).
fn has_scheme(url: &str) -> bool {
    let Some(colon) = url.find(':') else {
        return false;
    };
    let scheme = &url[..colon];
    // A colon after a `/`, `?` or `#` belongs to the path, query or fragment.
    !scheme.is_empty()
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn links(dir: &str) -> RepoLinks {
        RepoLinks {
            blob_base: "/a/r/blob/main".into(),
            tree_base: "/a/r/tree/main".into(),
            raw_base: "/a/r/raw/main".into(),
            dir: dir.into(),
        }
    }

    #[test]
    fn resolves_against_the_document_directory() {
        let l = links("docs/guide");
        let link = |u: &str| l.resolve(u, Target::Link);
        assert_eq!(link("a.md").as_deref(), Some("/a/r/blob/main/docs/guide/a.md"));
        assert_eq!(
            link("./a.md#top").as_deref(),
            Some("/a/r/blob/main/docs/guide/a.md#top")
        );
        assert_eq!(
            link("../b.md?plain=1").as_deref(),
            Some("/a/r/blob/main/docs/b.md?plain=1")
        );
        assert_eq!(link("/LICENSE").as_deref(), Some("/a/r/blob/main/LICENSE"));
        assert_eq!(link("sub/").as_deref(), Some("/a/r/tree/main/docs/guide/sub/"));
        // `..` stops at the root.
        assert_eq!(link("../../../../x").as_deref(), Some("/a/r/blob/main/x"));
        assert_eq!(link("../..").as_deref(), Some("/a/r/tree/main"));
        assert_eq!(
            l.resolve("img/logo.png", Target::Embed).as_deref(),
            Some("/a/r/raw/main/docs/guide/img/logo.png")
        );
    }

    #[test]
    fn leaves_everything_else_alone() {
        let l = links("");
        for url in [
            "https://example.com/x",
            "http://example.com",
            "mailto:a@b.c",
            "//cdn.example.com/x.png",
            "#section",
            "?x=1",
            "",
            "javascript:alert(1)",
            "data:text/html,x",
            "tel:123",
        ] {
            assert_eq!(l.resolve(url, Target::Link), None, "{url}");
        }
        // A colon in the path is no scheme.
        assert_eq!(
            l.resolve("a/b:c.md", Target::Link).as_deref(),
            Some("/a/r/blob/main/a/b:c.md")
        );
    }
}
