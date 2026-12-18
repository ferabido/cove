//! The AGit flow (E02.15, issue #365): `git push origin HEAD:refs/for/<target>` opens or updates a pull
//! request without a branch.
//!
//! The library's receive-pack hands every command on a reference below `refs/for/` to the
//! `proc_receive` callback instead of storing it ([`cove_git::receive::PushHooks::proc_receive`]); the
//! forge's [`ReceiveHooks`](crate::git_receive) call [`receive`] for each. Nothing named `refs/for/...` is
//! ever stored: the answer to the client names the reference that was really changed,
//! `refs/pull/<n>/head`, which is where every pull request keeps its head.
//!
//! # The command
//!
//! - `refs/for/<target>`, `refs/for/<target>/<topic>` (a target branch may have slashes: the longest
//!   existing branch name wins, the rest is the topic) and the push options `topic=<topic>`, `title=<text>`,
//!   `description=<text>`, `force-push` (or `force-push=true`).
//! - The topic names the pull request: one open pull request per (pusher, target branch, topic). Pushing the
//!   same topic again updates it. Without any topic the first characters of the commit id are used, so each
//!   such push opens a pull request of its own.
//! - The pull request is stored with the head name `<user>/<topic>` and the head label
//!   [`AGIT_LABEL`](cove_store::pulls::AGIT_LABEL) and no head repository: branch tracking never matches it, the
//!   head is the stored tip, kept in `refs/pull/<n>/head`. Base moves, merging, reviews and checks are those of
//!   every other pull request.
//!
//! # Who may
//!
//! A user who may push to the repository (the push was accepted by the write check of `pre_receive`) and who
//! may take part in the pull requests unit ([`policy::participate`](crate::issues::policy)): the unit must be on,
//! the repository not archived, a token needs `write:issue`. Protection rules of the target branch are not
//! touched: the pull request is not a push to it (merging applies them). Read-only users are not served (they
//! cannot push at all): they fork and propose, as in the web editor. Deploy keys are refused (no user).
//!
//! # Updating
//!
//! A push of the same topic moves the head (a timeline entry and the event of any other head move, the
//! mergeability check again). A head that does not descend from the old one is a force push and needs the
//! `force-push` option. `title` and `description` change the pull request when given. A closed or merged
//! pull request is not updated: the same topic opens a new one.

use cove_git::receive::{ProcHandled, ProcOutcome, RefUpdate};
use cove_store::ids::RepoId;
use cove_store::pulls as store;

use super::create::{self, Described};
use super::{PullRequest, UpdatePullRequest, codes as pull_codes, track};
use crate::actor::Actor;
use crate::code::{GIT_TIMEOUT, git_error};
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::Error;
use crate::issues::{IssueRef, policy};
use crate::repos::access::{Db, Resolver, Wanted};
use crate::repos::{RepoRef, rules};

/// The prefix of the references that start the flow.
pub const FOR_PREFIX: &str = "refs/for/";

/// What the client is told besides the status: the lines of `remote:` and the outcome of the command.
pub(crate) struct AgitAnswer {
    /// The status of the command.
    pub outcome: ProcOutcome,
    /// Lines for the user (`remote: <line>`).
    pub lines: Vec<String>,
}

fn refused(text: impl Into<String>) -> AgitAnswer {
    AgitAnswer {
        outcome: ProcOutcome::Refused(text.into()),
        lines: Vec::new(),
    }
}

/// The options of the push the flow reads.
#[derive(Debug, Default, PartialEq, Eq)]
struct Options {
    topic: Option<String>,
    title: Option<String>,
    description: Option<String>,
    force: bool,
}

fn options_of(push_options: &[String]) -> Options {
    let mut found = Options::default();
    for option in push_options {
        let (key, value) = option
            .split_once('=')
            .map_or((option.as_str(), None), |(k, v)| (k, Some(v)));
        match (key, value) {
            ("topic", Some(v)) if !v.trim().is_empty() => found.topic = Some(v.trim().to_owned()),
            ("title", Some(v)) if !v.trim().is_empty() => found.title = Some(v.trim().to_owned()),
            ("description", Some(v)) => found.description = Some(v.to_owned()),
            ("force-push", None) => found.force = true,
            ("force-push", Some(v)) => found.force = matches!(v, "true" | "1" | "yes" | "on"),
            _ => {}
        }
    }
    found
}

/// Handles one command on a reference below `refs/for/`. Never fails: the answer is the text the client
/// reads.
pub(crate) async fn receive(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoId,
    command: &RefUpdate,
    push_options: &[String],
) -> AgitAnswer {
    match run(ctx, actor, repo, command, push_options).await {
        Ok(answer) => answer,
        Err(Error::Forbidden | Error::Unauthenticated) => refused(
            "you may not open pull requests here (the pull requests unit must be on and your token needs write access to it)",
        ),
        Err(Error::NotFound) => refused("the repository does not exist any more"),
        Err(Error::Conflict { code }) if code == crate::error::codes::REPOSITORY_ARCHIVED => {
            refused("the repository is archived and read-only")
        }
        Err(Error::Conflict { code }) if code == pull_codes::NO_CHANGES => {
            refused("the pushed commit has no changes the target branch lacks")
        }
        Err(Error::Conflict { code }) if code == pull_codes::PULL_REQUEST_EXISTS => {
            refused("an open pull request exists already, push again")
        }
        Err(Error::Invalid { .. }) => refused("the target branch or the topic is not valid"),
        Err(e) => {
            tracing::error!(repo = %repo, error = %e, "cannot handle an AGit push");
            refused("the server cannot open the pull request right now, try again")
        }
    }
}

/// The target branch and the topic a name below `refs/for/` stands for: the whole rest when it names a
/// branch, else the longest prefix that does (the rest is the topic).
async fn split_target(
    ctx: &Ctx,
    repo: RepoId,
    rest: &str,
) -> Result<Option<(String, Option<String>)>, Error> {
    let mut candidates = vec![(rest.to_owned(), None)];
    for (i, _) in rest.rmatch_indices('/') {
        candidates.push((rest[..i].to_owned(), Some(rest[i + 1..].to_owned())));
    }
    for (branch, topic) in candidates {
        if branch.is_empty() || rules::check_branch(&branch).is_err() {
            continue;
        }
        match create::tip(ctx, repo, "base", &branch).await {
            Ok(_) => return Ok(Some((branch, topic.filter(|t| !t.is_empty())))),
            Err(Error::Invalid { .. }) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(None)
}

async fn run(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoId,
    command: &RefUpdate,
    push_options: &[String],
) -> Result<AgitAnswer, Error> {
    let Some(new) = &command.new else {
        return Ok(refused("a reference below refs/for/ cannot be deleted"));
    };
    let new_hex = new.to_hex();
    let Some(rest) = command.name.strip_prefix(FOR_PREFIX).filter(|r| !r.is_empty()) else {
        return Ok(refused("name the target branch: refs/for/<branch>"));
    };
    let options = options_of(push_options);

    let repo_ref = RepoRef::Id(repo);
    let mut resolver = Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo_ref).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::read(super::UNIT))
        .await?;
    let user = policy::participate(actor, &granted, super::UNIT)?;
    let (owner, name) = (granted.row().owner_name.clone(), granted.row().name.clone());
    let Some(user_row) = cove_store::users::get(ctx.store().reader(), user).await? else {
        return Err(Error::Forbidden);
    };

    let Some((target, path_topic)) = split_target(ctx, repo, rest).await? else {
        return Ok(refused(format!(
            "the target branch of {} does not exist",
            command.name
        )));
    };
    let topic = options.topic.clone().or(path_topic).unwrap_or_else(|| {
        let short: String = new_hex.chars().take(8).collect();
        short
    });
    let head_name = format!("{}/{topic}", user_row.name);
    if rules::check_branch(&head_name).is_err() {
        return Ok(refused(format!("the topic '{topic}' is not valid")));
    }

    let existing = store::open_agit(ctx.store().reader(), repo, &head_name, &target).await?;
    let url = |number: i64| format!("{}/{}/{}/pulls/{number}", ctx.base_url(), owner, name);
    let reference = |number: i64| cove_git::pulls::pull_head_ref(number);

    if let Some(tracked) = existing {
        let number = tracked.number;
        let old = tracked.pull.head_commit.clone();
        if old == new_hex {
            return Ok(AgitAnswer {
                outcome: ProcOutcome::Handled(ProcHandled {
                    refname: Some(reference(number)),
                    old: Some(old),
                    new: Some(new_hex),
                    forced: false,
                }),
                lines: vec![format!("Pull request #{number} is up to date: {}", url(number))],
            });
        }
        let descends = ctx
            .repos()
            .is_ancestor_of(repo.get(), &old, &new_hex, library_deadline(GIT_TIMEOUT))
            .await
            .map_err(|e| git_error(repo, "compare the heads of a pull request", e))?;
        if !descends && !options.force {
            return Ok(refused(format!(
                "the commit does not descend from the head of pull request #{number}: push with -o force-push to replace it"
            )));
        }
        ctx.repos()
            .set_pull_head(repo.get(), number, &new_hex, library_deadline(GIT_TIMEOUT))
            .await
            .map_err(|e| git_error(repo, "move the head of a pull request", e))?;
        track::sync_one_with(ctx, actor, repo, &tracked, Some(new_hex.clone())).await?;
        if options.title.is_some() || options.description.is_some() {
            super::update_pull_request(
                ctx,
                actor,
                UpdatePullRequest {
                    pull: IssueRef::new(repo_ref, number),
                    title: options.title,
                    body: options.description,
                    draft: None,
                    base: None,
                },
            )
            .await?;
        }
        return Ok(AgitAnswer {
            outcome: ProcOutcome::Handled(ProcHandled {
                refname: Some(reference(number)),
                old: Some(old),
                new: Some(new_hex),
                forced: !descends,
            }),
            lines: vec![format!("Updated pull request #{number}: {}", url(number))],
        });
    }

    let prepared = create::describe(
        ctx,
        actor,
        Described {
            repo,
            repo_ref: &repo_ref,
            head_commit: new_hex.clone(),
            head: &head_name,
            base: target,
            cross: None,
            agit: true,
        },
    )
    .await?;
    let pull: PullRequest = create::open_prepared(
        ctx,
        actor,
        &repo_ref,
        prepared,
        options.title.as_deref(),
        options.description.as_deref(),
        false,
    )
    .await?;
    let number = pull.issue.number;
    Ok(AgitAnswer {
        outcome: ProcOutcome::Handled(ProcHandled {
            refname: Some(reference(number)),
            old: None,
            new: Some(new_hex),
            forced: false,
        }),
        lines: vec![format!("Created pull request #{number}: {}", url(number))],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_options_are_read() {
        let found = options_of(&[
            "topic=fix".to_owned(),
            "title= A title ".to_owned(),
            "description=Some\ntext".to_owned(),
            "force-push".to_owned(),
            "other=1".to_owned(),
        ]);
        assert_eq!(found.topic.as_deref(), Some("fix"));
        assert_eq!(found.title.as_deref(), Some("A title"));
        assert_eq!(found.description.as_deref(), Some("Some\ntext"));
        assert!(found.force);
        assert!(!options_of(&["force-push=false".to_owned()]).force);
        assert_eq!(options_of(&["topic=".to_owned()]), Options::default());
    }
}
