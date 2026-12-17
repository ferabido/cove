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

use cove_core::code::{self, RevisionKind};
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

/// Renders a wiki page (E17.2): the wiki links become Markdown links first, then the text is rendered as a
/// document whose pages live under `/{owner}/{repo}/wiki` and whose pictures are served by `/wiki/raw`.
/// `id` keys the cache (the blob of the page); `None` renders without caching (the preview).
pub(crate) fn render_wiki(owner: &str, repo: &str, id: Option<&str>, text: &str) -> Arc<Rendered> {
    let base = format!("/{owner}/{repo}/wiki");
    let context = RenderContext::document(cove_markup::RepoLinks {
        blob_base: base.clone(),
        tree_base: base.clone(),
        raw_base: format!("{base}/raw"),
        dir: String::new(),
    });
    let id = id.map(|id| format!("wiki:{owner}/{repo}:{id}"));
    RENDERER.render(id.as_deref(), &cove_core::wiki::expand_links(text), &context)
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
    /// Commit references that exist and may be read: (repository, typed id) to the full id. The repository is
    /// `None` for the current one, else the typed owner and name.
    commits: BTreeMap<CommitKey, String>,
}

/// What a commit reference points at: the repository (`None`: the current one) and the id as typed.
type CommitKey = (Option<(String, String)>, String);

/// The references in already rendered HTML.
fn found(html: &[&str]) -> (BTreeSet<String>, BTreeSet<u64>, BTreeSet<CommitKey>) {
    let mut names = BTreeSet::new();
    let mut numbers = BTreeSet::new();
    let mut commits = BTreeSet::new();
    for html in html {
        link_references(html, |reference| {
            match reference {
                Reference::Mention(name) => {
                    names.insert((*name).to_owned());
                }
                Reference::Issue(number) => {
                    numbers.insert(*number);
                }
                Reference::Commit(sha) => {
                    commits.insert((None, (*sha).to_owned()));
                }
                Reference::RepoCommit { owner, repo, sha } => {
                    commits.insert((Some(((*owner).to_owned(), (*repo).to_owned())), (*sha).to_owned()));
                }
            }
            None
        });
    }
    (names, numbers, commits)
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
    let (names, numbers, commits) = found(html);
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
    // A commit id is linked only when the commit exists in a repository the viewer may read: the lookup goes
    // through the service with the viewer's actor, so an unreadable repository answers "not found" like a
    // missing one.
    for (key, sha) in commits.into_iter().take(MAX_LOOKUPS).map(|k| (k.clone(), k.1)) {
        let target = match &key.0 {
            Some((owner, name)) => RepoRef::name(owner.clone(), name.clone()),
            None => repo.clone(),
        };
        if let Ok(found) = code::resolve_revision(ctx, actor, target, Some(&sha)).await
            && found.kind == RevisionKind::Commit
        {
            targets.commits.insert(key, found.commit);
        }
    }
    targets
}

/// The HTML with the references that resolved turned into links (to the users and to the issues of
/// `owner/name`).
pub(crate) fn link(html: &str, targets: &Targets, owner: &str, name: &str) -> String {
    if targets.mentions.is_empty() && targets.issues.is_empty() && targets.commits.is_empty() {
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
        Reference::Commit(sha) => {
            let full = targets.commits.get(&(None, (*sha).to_owned()))?;
            Some(format!(
                r#"<a class="commit-ref" href="/{}/{}/commit/{}"><code>{}</code></a>"#,
                escape(owner),
                escape(name),
                escape(full),
                escape(sha)
            ))
        }
        Reference::RepoCommit {
            owner: other,
            repo: other_name,
            sha,
        } => {
            let key = (
                Some(((*other).to_owned(), (*other_name).to_owned())),
                (*sha).to_owned(),
            );
            let full = targets.commits.get(&key)?;
            Some(format!(
                r#"<a class="commit-ref" href="/{}/{}/commit/{}"><code>{}/{}@{}</code></a>"#,
                escape(other),
                escape(other_name),
                escape(full),
                escape(other),
                escape(other_name),
                escape(sha)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn found_commits_are_linked_and_unknown_ones_stay_text() {
        let mut targets = Targets::default();
        let full = "a".repeat(40);
        targets
            .commits
            .insert((None, "aaaaaaa1".to_owned()), full.clone());
        targets.commits.insert(
            (Some(("bob".to_owned(), "lib".to_owned())), "bbbbbbb".to_owned()),
            "b".repeat(40),
        );
        let html = "<p>see aaaaaaa1 and bob/lib@bbbbbbb but not ccccccc1 or alice/x@ddddddd</p>";
        let linked = link(html, &targets, "alice", "site");
        assert!(
            linked.contains(&format!(
                r#"<a class="commit-ref" href="/alice/site/commit/{full}"><code>aaaaaaa1</code></a>"#
            )),
            "{linked}"
        );
        assert!(linked.contains(r#"href="/bob/lib/commit/bbbb"#), "{linked}");
        assert!(linked.contains("but not ccccccc1 or alice/x@ddddddd"), "{linked}");
    }

    #[test]
    fn found_collects_both_forms() {
        let (_, _, commits) = found(&["<p>1a2b3c4d and bob/lib@abcdef0, #4 @eve</p>"]);
        assert_eq!(commits.len(), 2);
    }
}
