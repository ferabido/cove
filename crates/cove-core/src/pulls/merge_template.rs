//! Merge message templates (E11.34; docs/dev/pulls.md): a repository sets the default message of a merge in a file
//! on its **default branch**, as Gitea does.
//!
//! The file is `.gitea/default_merge_message/<STYLE>_TEMPLATE.md` with `<STYLE>` one of `MERGE`, `SQUASH`,
//! `REBASE`, `REBASE-MERGE`, `FAST-FORWARD-ONLY` or `MANUALLY-MERGED`. Only `MERGE` and `SQUASH` write a message
//! here (the other styles keep the commits as they are); the other names are recognised for compatibility and
//! ignored. The first line of the file is the **subject**, the rest (after blank lines) the **body**. A `title` or
//! `message` given to the merge replaces the respective part. A template is used up to 16 KiB; a larger one is
//! ignored.
//!
//! # Variables
//!
//! `${Name}` is replaced, unknown names stay as written:
//!
//! | Variable | Value |
//! |---|---|
//! | `PullRequestTitle`, `PullRequestDescription` | title and body of the pull request |
//! | `PullRequestPosterName`, `PullRequestIndex`, `PullRequestReference` | the author's user name, the number, `#<number>` |
//! | `BaseRepoOwnerName`, `BaseRepoName`, `BaseBranch` | the base |
//! | `HeadRepoOwnerName`, `HeadRepoName`, `HeadBranch` | the head (the base repository for a pull request inside one) |
//! | `ReviewedOn` | `Reviewed-on: <URL of the pull request>` |
//! | `ReviewedBy` | one `Reviewed-by: Name <e-mail>` line per live approval |
//! | `CommitTitle` | squash: the summary of the only commit, else the pull request title |
//! | `Description` | squash: one `* <summary>` line per commit (oldest first, at most 100) |
//! | `CoAuthors` | squash: the `Co-authored-by:` lines of the other authors (as the default message has) |
//!
//! With a template **nothing is appended**: the trailers appear where the template puts them.

use super::MergeStyle;
use super::reviews::ReviewerState;
use super::{PullRequest, merge::Listed};
use crate::actor::Actor;
use crate::code::{self, ReadFile};
use crate::ctx::Ctx;
use crate::error::Error;
use crate::repos::RepoRef;

/// The largest template that is used.
const TEMPLATE_BYTES: usize = 16 * 1024;
/// The most `Reviewed-by` lines.
const REVIEWERS_MAX: usize = 20;

/// The path of the template of a merge style, when the style writes a message.
#[must_use]
pub fn template_path(style: MergeStyle) -> Option<&'static str> {
    match style {
        MergeStyle::Merge => Some(".gitea/default_merge_message/MERGE_TEMPLATE.md"),
        MergeStyle::Squash => Some(".gitea/default_merge_message/SQUASH_TEMPLATE.md"),
        _ => None,
    }
}

/// A template with its values filled in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Rendered {
    pub(super) subject: Option<String>,
    pub(super) body: Option<String>,
}

/// The values of the variables.
pub(super) struct Vars {
    pairs: Vec<(&'static str, String)>,
}

impl Vars {
    fn apply(&self, text: &str) -> String {
        let mut out = text.to_owned();
        for (name, value) in &self.pairs {
            out = out.replace(&format!("${{{name}}}"), value);
        }
        out
    }
}

/// Splits a rendered template into subject (first line) and body (the rest, trimmed).
fn split(text: &str) -> Rendered {
    let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let mut lines = text.splitn(2, '\n');
    let subject = lines.next().unwrap_or_default().trim().to_owned();
    let body = lines.next().unwrap_or_default().trim().to_owned();
    Rendered {
        subject: (!subject.is_empty()).then_some(subject),
        body: (!body.is_empty()).then_some(body),
    }
}

/// Renders `template` with `vars`.
pub(super) fn render(template: &str, vars: &Vars) -> Rendered {
    split(&vars.apply(template))
}

/// The `Co-authored-by:` lines for the authors of `commits` other than the two given e-mail addresses.
pub(super) fn co_author_lines(commits: &[Listed], author_email: &str, merger_email: &str) -> Vec<String> {
    let mut seen: Vec<String> = vec![author_email.to_lowercase(), merger_email.to_lowercase()];
    let mut lines = Vec::new();
    for commit in commits {
        let email = commit.author_email.to_lowercase();
        if commit.author_email.is_empty()
            || seen.contains(&email)
            || lines.len() >= super::merge::MAX_CO_AUTHORS
        {
            continue;
        }
        seen.push(email);
        lines.push(format!(
            "Co-authored-by: {} <{}>",
            commit.author_name, commit.author_email
        ));
    }
    lines
}

/// The default body of a squash: one line per commit.
pub(super) fn commit_lines(commits: &[Listed]) -> String {
    commits
        .iter()
        .map(|c| format!("* {}", c.summary))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Reads the template of `style` from the default branch of the repository; `None` when there is none.
pub(super) async fn load(
    ctx: &Ctx,
    actor: &Actor,
    repo: crate::RepoId,
    default_branch: &str,
    style: MergeStyle,
) -> Option<String> {
    let path = template_path(style)?;
    let file = code::read_file(
        ctx,
        actor,
        ReadFile {
            repo: RepoRef::Id(repo),
            rev: Some(format!("refs/heads/{default_branch}")),
            path: path.to_owned(),
            lines: None,
            max_bytes: Some(TEMPLATE_BYTES as u64 + 1),
        },
    )
    .await
    .ok()?;
    if file.truncated || file.kind != code::ContentKind::Text {
        return None;
    }
    file.text
        .filter(|t| t.len() <= TEMPLATE_BYTES && !t.trim().is_empty())
}

/// The values for `pull` merged in `style`.
pub(super) async fn variables(
    ctx: &Ctx,
    pull: &PullRequest,
    full_name: &str,
    commits: &[Listed],
    author_email: &str,
    merger_email: &str,
) -> Result<Vars, Error> {
    let number = pull.issue.number;
    let (owner, name) = full_name.split_once('/').unwrap_or((full_name, ""));
    let (head_owner, head_name) = match &pull.head_repository {
        Some(head) => head
            .full_name
            .split_once('/')
            .map_or((owner.to_owned(), name.to_owned()), |(o, n)| {
                (o.to_owned(), n.to_owned())
            }),
        None => (owner.to_owned(), name.to_owned()),
    };
    let summary = super::reviews::summary_of(ctx, pull.issue.id, &pull.head_commit).await?;
    let mut reviewed_by = Vec::new();
    for reviewer in summary
        .reviewers
        .iter()
        .filter(|r| r.state == ReviewerState::Approved && !r.stale)
    {
        let Some(user) = &reviewer.reviewer else { continue };
        if reviewed_by.len() >= REVIEWERS_MAX {
            break;
        }
        if let Some(row) = cove_store::users::get(ctx.store().reader(), user.id).await? {
            let shown = if row.display_name.trim().is_empty() {
                row.name.clone()
            } else {
                row.display_name.clone()
            };
            reviewed_by.push(format!("Reviewed-by: {shown} <{}>", row.email));
        }
    }
    let url = format!("{}/{owner}/{name}/pulls/{number}", ctx.base_url());
    let commit_title = match commits {
        [only] => only.summary.clone(),
        _ => pull.issue.title.trim().to_owned(),
    };
    Ok(Vars {
        pairs: vec![
            ("PullRequestTitle", pull.issue.title.trim().to_owned()),
            ("PullRequestDescription", pull.issue.body.clone()),
            (
                "PullRequestPosterName",
                pull.issue
                    .author
                    .as_ref()
                    .map(|a| a.name.clone())
                    .unwrap_or_default(),
            ),
            ("PullRequestIndex", number.to_string()),
            ("PullRequestReference", format!("#{number}")),
            ("BaseRepoOwnerName", owner.to_owned()),
            ("BaseRepoName", name.to_owned()),
            ("BaseBranch", pull.base_branch.clone()),
            ("HeadRepoOwnerName", head_owner),
            ("HeadRepoName", head_name),
            ("HeadBranch", pull.head_branch.clone()),
            ("ReviewedOn", format!("Reviewed-on: {url}")),
            ("ReviewedBy", reviewed_by.join("\n")),
            ("CommitTitle", commit_title),
            ("Description", commit_lines(commits)),
            (
                "CoAuthors",
                co_author_lines(commits, author_email, merger_email).join("\n"),
            ),
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_template_is_split_into_subject_and_body_and_unknown_names_stay() {
        let vars = Vars {
            pairs: vec![
                ("PullRequestTitle", "Fix it".into()),
                ("PullRequestReference", "#7".into()),
            ],
        };
        let r = render(
            "\u{feff}${PullRequestTitle} (${PullRequestReference})\r\n\r\nBody ${Other}\r\nmore\r\n",
            &vars,
        );
        assert_eq!(r.subject.as_deref(), Some("Fix it (#7)"));
        assert_eq!(r.body.as_deref(), Some("Body ${Other}\nmore"));
        let only = render("Just a subject", &vars);
        assert_eq!(
            (only.subject.as_deref(), only.body),
            (Some("Just a subject"), None)
        );
    }
}
