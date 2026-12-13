//! Syntax highlighting and Markdown rendering: safe HTML out of untrusted text.
//!
//! A foundation crate: it knows nothing of the services, the store or git. Callers pass text and a content
//! id (a blob id, say) and get HTML back.

mod cache;
mod highlight;
mod language;
mod links;
mod markdown;
mod references;
mod sanitize;

pub use highlight::{Fallback, HighlightedCode, Highlighter, Limits};
pub use language::{Language, detect};
pub use links::RepoLinks;
pub use markdown::{MarkdownRenderer, Mode, RenderContext, Rendered, TocEntry};
pub use references::{Reference, link_references};
