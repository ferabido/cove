//! Rendering text to safe HTML for the API (E09.16): `POST /markdown`, `/markdown/raw` and `/markup`. The
//! interfaces do not depend on the renderer's rules: they hand the text and the mode over and get sanitized
//! HTML back.
//!
//! - Anyone may render (the text is the caller's own); when the instance requires sign-in, only signed-in
//!   actors may. The text is at most [`TEXT_MAX_BYTES`].
//! - `context` names a repository (`owner/name`) whose relative links the `file` and `wiki` modes resolve
//!   against its default branch; a repository the actor cannot see answers `NotFound`, as everywhere.
//! - The modes are Gitea's: `markdown` (a plain document), `comment` (a line break is a line break), `gfm`
//!   (a comment that may name a repository) and `file` (a document of a repository). A file whose name does
//!   not end in `.md` or `.markdown` is shown as preformatted text.

use std::sync::LazyLock;

use cove_markup::{MarkdownRenderer, RenderContext};

use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::repos::{self, RepoRef};

/// The longest text rendered in one request.
pub const TEXT_MAX_BYTES: usize = 1024 * 1024;

static RENDERER: LazyLock<MarkdownRenderer> = LazyLock::new(MarkdownRenderer::default);

/// How the text is read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MarkupMode {
    /// A plain Markdown document.
    #[default]
    Markdown,
    /// A comment: a single line break is a line break.
    Comment,
    /// A comment of a repository (`gfm` in Gitea).
    Gfm,
    /// A file of a repository, by its name.
    File,
}

impl MarkupMode {
    /// The mode named by Gitea's option; an empty name is `markdown`.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "" | "markdown" => Some(Self::Markdown),
            "comment" => Some(Self::Comment),
            "gfm" => Some(Self::Gfm),
            "file" => Some(Self::File),
            _ => None,
        }
    }
}

/// Input of [`render_markup`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RenderMarkup {
    /// The text.
    pub text: String,
    /// How to read it.
    pub mode: MarkupMode,
    /// The repository (`owner/name`) the text belongs to; empty for none.
    pub context: String,
    /// The name of the file, for the `file` mode.
    pub file_path: String,
    /// The text is a page of the repository's wiki.
    pub wiki: bool,
}

/// Renders `input` to sanitized HTML.
///
/// Errors: `Unauthenticated` (sign-in is required and the actor is anonymous); `Invalid` on `text`
/// (`too_long`) and `context` (`invalid`); `NotFound` for a repository the actor cannot see.
pub async fn render_markup(ctx: &Ctx, actor: &Actor, input: RenderMarkup) -> Result<String, Error> {
    if ctx.instance().require_sign_in && matches!(actor, Actor::Anonymous) {
        return Err(Error::Unauthenticated);
    }
    let mut v = Validation::new();
    if input.text.len() > TEXT_MAX_BYTES {
        v.check("text", Err(codes::TOO_LONG));
    }
    let context = input.context.trim().trim_matches('/');
    let repo = if context.is_empty() {
        None
    } else {
        match context.split_once('/') {
            Some((owner, name)) if !owner.is_empty() && !name.is_empty() && !name.contains('/') => {
                Some(RepoRef::Name {
                    owner: owner.to_owned(),
                    name: name.to_owned(),
                })
            }
            _ => {
                v.check("context", Err(codes::INVALID));
                None
            }
        }
    };
    v.finish()?;

    let links = match repo {
        Some(repo) => {
            let found = repos::get_repository(ctx, actor, repo).await?;
            let path = &found.full_name;
            let branch = &found.default_branch;
            let (blob, tree, raw) = if input.wiki {
                (
                    format!("/{path}/wiki"),
                    format!("/{path}/wiki"),
                    format!("/{path}/wiki/raw"),
                )
            } else {
                (
                    format!("/{path}/blob/{branch}"),
                    format!("/{path}/tree/{branch}"),
                    format!("/{path}/raw/{branch}"),
                )
            };
            let dir = input
                .file_path
                .rsplit_once('/')
                .map(|(dir, _)| dir.trim_matches('/').to_owned())
                .unwrap_or_default();
            Some(cove_markup::RepoLinks {
                blob_base: blob,
                tree_base: tree,
                raw_base: raw,
                dir,
            })
        }
        None => None,
    };

    if input.mode == MarkupMode::File && !input.file_path.is_empty() {
        let lower = input.file_path.to_ascii_lowercase();
        if !(lower.ends_with(".md") || lower.ends_with(".markdown") || lower.ends_with(".mdown")) {
            return Ok(format!("<pre>{}</pre>", escape(&input.text)));
        }
    }
    let context = match (input.mode, links) {
        (MarkupMode::Comment | MarkupMode::Gfm, _) => RenderContext::comment(),
        (_, Some(links)) => RenderContext::document(links),
        (_, None) => RenderContext::standalone_document(),
    };
    let rendered = RENDERER.render(None, &input.text, &context);
    Ok(rendered.html().to_owned())
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_are_gitea_s() {
        assert_eq!(MarkupMode::parse(""), Some(MarkupMode::Markdown));
        assert_eq!(MarkupMode::parse("GFM"), Some(MarkupMode::Gfm));
        assert_eq!(MarkupMode::parse("html"), None);
    }

    #[test]
    fn text_is_escaped_for_files() {
        assert_eq!(escape("<a & b>"), "&lt;a &amp; b&gt;");
    }
}
