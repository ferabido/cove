//! The hint a push prints (E11.2): for a branch the push created or moved that has no open pull request,
//! the link to open one, in the output of `git push`:
//!
//! ```text
//! remote: Create a pull request for 'feature':
//! remote:   http://host/alice/demo/compare/main...feature
//! ```
//!
//! The link is Gitea's compare route (`/{owner}/{repo}/compare/{base}...{head}`); the page behind it is E11.22.
//! A hint is made for at most [`MAX_HINTS`] branches, never for the default branch, for a branch that is
//! reachable from the default branch (nothing to propose), for a branch that has an open pull request as
//! head, when the pull requests unit is off, or when the repository is archived.

use cove_store::pulls as store;
use cove_store::repos as repo_store;

use crate::code::GIT_TIMEOUT;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::events::PushedRef;
use cove_store::ids::RepoId;

/// The most branches one push gets a hint for.
pub const MAX_HINTS: usize = 5;

/// Percent-encodes what a URL path may not hold; `/` stays (branch names have it).
fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The lines to print to the pusher for `refs` (the references the push changed). Errors are logged and
/// give no hint: a hint is a courtesy.
pub(crate) async fn push_hints(ctx: &Ctx, repo: RepoId, refs: &[PushedRef]) -> Vec<String> {
    match hints(ctx, repo, refs).await {
        Ok(lines) => lines,
        Err(e) => {
            tracing::warn!(repo = %repo, error = %e, "cannot make the pull request hint of a push");
            Vec::new()
        }
    }
}

async fn hints(ctx: &Ctx, repo: RepoId, refs: &[PushedRef]) -> Result<Vec<String>, crate::Error> {
    let Some(row) = repo_store::get(ctx.store().reader(), repo).await? else {
        return Ok(Vec::new());
    };
    if !row.pull_requests_enabled || row.archived || row.is_empty {
        return Ok(Vec::new());
    }
    let mut branches: Vec<String> = refs
        .iter()
        .filter(|r| r.new.is_some())
        .filter_map(|r| r.name.strip_prefix("refs/heads/"))
        .filter(|name| *name != row.default_branch)
        .map(str::to_owned)
        .collect();
    branches.truncate(MAX_HINTS);
    if branches.is_empty() {
        return Ok(Vec::new());
    }
    let taken = store::heads_with_open(ctx.store().reader(), repo, &branches).await?;
    let mut lines = Vec::new();
    for branch in branches.iter().filter(|b| !taken.contains(b)) {
        let reachable = ctx
            .repos()
            .is_ancestor_of(
                repo.get(),
                &format!("refs/heads/{branch}"),
                &format!("refs/heads/{}", row.default_branch),
                library_deadline(GIT_TIMEOUT),
            )
            .await;
        match reachable {
            Ok(false) => {}
            Ok(true) => continue,
            Err(e) => {
                tracing::debug!(repo = %repo, branch, error = %e, "no hint: cannot compare with the default branch");
                continue;
            }
        }
        lines.push(format!("Create a pull request for '{branch}':"));
        lines.push(format!(
            "  {}/{}/{}/compare/{}...{}",
            ctx.base_url(),
            encode(&row.owner_name),
            encode(&row.name),
            encode(&row.default_branch),
            encode(branch)
        ));
    }
    Ok(lines)
}
