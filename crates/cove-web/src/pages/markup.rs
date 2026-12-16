//! User Markdown on the pages (comments, issue bodies, the editor's preview): rendering through
//! `cove-markup` in comment mode, and linking `@name` and `#123`.
//!
//! The renderer's output is cached by content id; the links are made per request from what the viewer may
//! see: only users who exist (and may read the issue, when there is one) and issues the viewer can read get
//! a link, everything else stays plain text. The HTML put in place of a reference is built from escaped
//! values only (`link_references` does not escape it again).

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, LazyLock};

use cove_core::issues::{self, IssueRef};
use cove_core::repos::RepoRef;
use cove_core::users::{self, UserRef};
use cove_core::{Actor, Ctx};
use cove_markup::{MarkdownRenderer, Reference, RenderContext, Rendered, link_references};

/// The most distinct `@names` and `#numbers` of one page that are looked up.
const MAX_LOOKUPS: usize = 24;

static RENDERER: LazyLock<MarkdownRenderer> = LazyLock::new(MarkdownRenderer::default);

/// Renders a comment (or an issue body). `owner` names whose text it is (`comment:12`); together with a hash
/// of the text it keys the cache, so an edit never shows the old HTML. `None` renders without caching (the
/// preview).
pub(crate) fn render(owner: Option<&str>, text: &str) -> Arc<Rendered> {
    let id = owner.map(|owner| {
        let mut hasher = DefaultHasher::new();
        text.hash(&mut hasher);
        format!("{owner}:{}:{:x}", text.len(), hasher.finish())
    });
    RENDERER.render(id.as_deref(), text, &RenderContext::comment())
}

/// HTML-escapes text for element content and quoted attributes.
pub(crate) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// What the references of a page resolve to.
#[derive(Default)]
pub(crate) struct Targets {
    /// Lower-case name to the user's name.
    mentions: BTreeMap<String, String>,
    /// Number to the title of the issue.
    issues: BTreeMap<u64, String>,
}

/// The references in already rendered HTML.
fn found(html: &[&str]) -> (BTreeSet<String>, BTreeSet<u64>) {
    let mut names = BTreeSet::new();
    let mut numbers = BTreeSet::new();
    for html in html {
        link_references(html, |reference| {
            match reference {
                Reference::Mention(name) => {
                    names.insert((*name).to_owned());
                }
                Reference::Issue(number) => {
                    numbers.insert(*number);
                }
            }
            None
        });
    }
    (names, numbers)
}

/// Looks up what the references in `html` point at. With `issue` set (the page of that issue), users must
/// be able to read it; otherwise (a new issue, the preview) every existing user counts.
pub(crate) async fn resolve(
    ctx: &Ctx,
    actor: &Actor,
    repo: &RepoRef,
    issue: Option<i64>,
    html: &[&str],
) -> Targets {
    let (names, numbers) = found(html);
    let mut targets = Targets::default();
    let names: Vec<String> = names.into_iter().take(MAX_LOOKUPS).collect();
    if !names.is_empty() {
        match issue {
            Some(number) => {
                let text = names
                    .iter()
                    .map(|n| format!("@{n}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                let found =
                    issues::resolve_mentions(ctx, actor, IssueRef::new(repo.clone(), number), &text).await;
                for user in found.unwrap_or_default() {
                    targets.mentions.insert(user.name.to_ascii_lowercase(), user.name);
                }
            }
            None => {
                for name in &names {
                    if let Ok(user) = users::get_user(ctx, actor, UserRef::Name(name.clone())).await {
                        targets.mentions.insert(user.name.to_ascii_lowercase(), user.name);
                    }
                }
            }
        }
    }
    for number in numbers.into_iter().take(MAX_LOOKUPS) {
        let Ok(signed) = i64::try_from(number) else {
            continue;
        };
        if let Ok(found) = issues::get_issue(ctx, actor, IssueRef::new(repo.clone(), signed)).await {
            targets.issues.insert(number, found.title);
        }
    }
    targets
}

/// The HTML with the references that resolved turned into links (to the users and to the issues of
/// `owner/name`).
pub(crate) fn link(html: &str, targets: &Targets, owner: &str, name: &str) -> String {
    if targets.mentions.is_empty() && targets.issues.is_empty() {
        return html.to_owned();
    }
    link_references(html, |reference| match reference {
        Reference::Mention(typed) => {
            let user = targets.mentions.get(&typed.to_ascii_lowercase())?;
            Some(format!(
                r#"<a class="mention" href="/{}">@{}</a>"#,
                escape(user),
                escape(typed)
            ))
        }
        Reference::Issue(number) => {
            let title = targets.issues.get(number)?;
            Some(format!(
                r##"<a class="issue-ref" href="/{}/{}/issues/{number}" title="{}">#{number}</a>"##,
                escape(owner),
                escape(name),
                escape(title)
            ))
        }
    })
}

/// Plain text (a commit message) as HTML with its references linked: the text is escaped, then `@name`,
/// `#123` and commit ids are linked for what `actor` may see in `repo`. Line breaks stay in the text (show it
/// with `white-space: pre-wrap`).
pub(crate) async fn link_text(
    ctx: &Ctx,
    actor: &Actor,
    repo: &RepoRef,
    owner: &str,
    name: &str,
    text: &str,
) -> String {
    let html = escape(text);
    let targets = resolve(ctx, actor, repo, None, &[html.as_str()]).await;
    link(&html, &targets, owner, name)
}
