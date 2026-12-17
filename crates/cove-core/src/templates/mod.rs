//! Template repositories (E17.10): a new repository made from a repository marked as a template, with
//! Gitea's variable expansion (see `expand`). Developer documentation: `docs/dev/activity.md`, section
//! "Template repositories".
//!
//! The template's default branch is read through the services (`list_directory`, `read_raw`) with the
//! acting user's rights, so a template the actor cannot read does not exist for them. Files named by
//! `.gitea/template` (glob patterns, one per line) have their text content and their path expanded; other
//! files, binary files and links are copied as they are. The new repository gets one commit
//! ("Initial commit from template") on the template's default branch, authored by the actor.
//! Everything is read before the repository is created; a failure while committing deletes the new
//! repository again.

mod expand;

use cove_store::ids::RepoId;
use futures_core::Stream;

use crate::actor::Actor;
use crate::code::{self, EntryKind, ListDirectory, ReadRaw};
use crate::code_write::{self, CommitFiles, CommitOutcome, ExpectedFile, FileData, FileMode, FileOp};
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::page::PageRequest;
use crate::repos::{self, CreateRepository, RepoRef, Repository, Visibility};
use crate::users::UserRef;

use expand::{Variables, glob_match, patterns};

/// The file that names the files to expand.
pub const TEMPLATE_FILE: &str = ".gitea/template";
/// The most files a template may hold for a generation.
pub const MAX_FILES: usize = 5_000;
/// The most bytes of file content a generation copies.
pub const MAX_BYTES: u64 = 64 * 1024 * 1024;
/// The deepest directory nesting that is followed.
const MAX_DEPTH: usize = 32;

/// Input of [`generate_from_template`].
#[derive(Clone, Debug)]
pub struct GenerateFromTemplate {
    /// The template repository; it must be marked as a template.
    pub template: RepoRef,
    /// The owner of the new repository (a user or organization); the acting user when absent.
    pub owner: Option<UserRef>,
    /// The name of the new repository.
    pub name: String,
    /// The description; the template's when absent.
    pub description: Option<String>,
    /// The visibility; private when absent.
    pub visibility: Option<Visibility>,
    /// Copy the files of the default branch (Gitea's `git_content`).
    pub git_content: bool,
    /// Copy the topics.
    pub topics: bool,
}

struct Collected {
    path: String,
    mode: FileMode,
    bytes: Vec<u8>,
}

async fn collect(mut stream: code::FileStream) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    while let Some(chunk) = std::future::poll_fn(|cx| std::pin::Pin::new(&mut stream).poll_next(cx)).await {
        match chunk {
            Ok(chunk) => out.extend_from_slice(&chunk),
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => return Err(Error::DeadlineExceeded),
            Err(e) => {
                tracing::error!(error = %e, "cannot read a template file");
                return Err(Error::Internal);
            }
        }
    }
    Ok(out)
}

/// Every file of the tree at `rev`, depth first; links keep their target as content.
async fn read_tree(ctx: &Ctx, actor: &Actor, template: &RepoRef, rev: &str) -> Result<Vec<Collected>, Error> {
    let mut files = Vec::new();
    let mut total = 0u64;
    let mut dirs = vec![(String::new(), 0usize)];
    while let Some((dir, depth)) = dirs.pop() {
        if depth > MAX_DEPTH {
            return Err(Error::invalid("template", codes::TOO_LARGE));
        }
        let mut cursor = None;
        loop {
            let page = PageRequest {
                cursor: cursor.take(),
                ..PageRequest::first()
            }
            .with_limit(100);
            let listing = code::list_directory(
                ctx,
                actor,
                ListDirectory {
                    repo: template.clone(),
                    rev: Some(rev.to_owned()),
                    path: dir.clone(),
                    last_commits: false,
                    page,
                },
            )
            .await?;
            for entry in listing.entries.items {
                match entry.kind {
                    EntryKind::Directory => dirs.push((entry.path, depth + 1)),
                    EntryKind::Submodule => {}
                    EntryKind::File | EntryKind::Executable | EntryKind::Symlink => {
                        total += entry.size.unwrap_or(0);
                        if files.len() >= MAX_FILES || total > MAX_BYTES {
                            return Err(Error::invalid("template", codes::TOO_LARGE));
                        }
                        let mode = match entry.kind {
                            EntryKind::Executable => FileMode::Executable,
                            EntryKind::Symlink => FileMode::Symlink,
                            _ => FileMode::Regular,
                        };
                        let raw = code::read_raw(
                            ctx,
                            actor,
                            ReadRaw {
                                repo: template.clone(),
                                rev: Some(rev.to_owned()),
                                path: entry.path.clone(),
                                offset: None,
                                length: None,
                            },
                        )
                        .await?;
                        files.push(Collected {
                            path: entry.path,
                            mode,
                            bytes: collect(raw.stream).await?,
                        });
                    }
                }
            }
            match listing.entries.next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

fn variables(template: &Repository, owner: &str, name: &str, description: &str, base: &str) -> Variables {
    let http = format!("{base}/{owner}/{name}.git");
    let ssh = template
        .clone_urls
        .ssh
        .replace(&template.full_name, &format!("{owner}/{name}"));
    Variables(vec![
        ("REPO_NAME", name.to_owned()),
        ("TEMPLATE_NAME", template.name.clone()),
        ("REPO_DESCRIPTION", description.to_owned()),
        ("TEMPLATE_DESCRIPTION", template.description.clone()),
        ("REPO_OWNER", owner.to_owned()),
        ("TEMPLATE_OWNER", template.owner.name.clone()),
        ("REPO_LINK", format!("/{owner}/{name}")),
        ("TEMPLATE_LINK", format!("/{}", template.full_name)),
        ("REPO_HTTPS_URL", http),
        ("TEMPLATE_HTTPS_URL", template.clone_urls.http.clone()),
        ("REPO_SSH_URL", ssh),
        ("TEMPLATE_SSH_URL", template.clone_urls.ssh.clone()),
    ])
}

/// The operations that write the generated files: expanded where `.gitea/template` says so.
fn operations(files: Vec<Collected>, vars: &Variables) -> Vec<FileOp> {
    let globs = files
        .iter()
        .find(|f| f.path == TEMPLATE_FILE)
        .map(|f| patterns(&String::from_utf8_lossy(&f.bytes)))
        .unwrap_or_default();
    files
        .into_iter()
        .map(|file| {
            let expand = file.mode != FileMode::Symlink && globs.iter().any(|g| glob_match(g, &file.path));
            let (path, data) = if expand {
                let path = vars.expand(&file.path);
                let data = match String::from_utf8(file.bytes) {
                    Ok(text) => FileData::Text(vars.expand(&text)),
                    Err(e) => FileData::Bytes(e.into_bytes()),
                };
                (path, data)
            } else {
                let data = match String::from_utf8(file.bytes) {
                    Ok(text) => FileData::Text(text),
                    Err(e) => FileData::Bytes(e.into_bytes()),
                };
                (file.path, data)
            };
            FileOp::Write {
                path,
                content: data,
                mode: Some(file.mode),
                expect: ExpectedFile::Any,
            }
        })
        .collect()
}

/// Makes a new repository from a template.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (the template is not readable, or the actor may not
/// create repositories for the owner); `Invalid` on `template` (`invalid`: the repository is no template;
/// `too_large`: more than [`MAX_FILES`] files or [`MAX_BYTES`] bytes) and the fields of
/// [`create_repository`](repos::create_repository); `Conflict` `name_taken`.
pub async fn generate_from_template(
    ctx: &Ctx,
    actor: &Actor,
    input: GenerateFromTemplate,
) -> Result<Repository, Error> {
    let template = repos::get_repository(ctx, actor, input.template.clone()).await?;
    if !template.is_template {
        return Err(Error::invalid("template", codes::INVALID));
    }
    let template_ref = RepoRef::Id(template.id);
    let tip = format!("refs/heads/{}", template.default_branch);
    let files = if input.git_content && !template.empty {
        read_tree(ctx, actor, &template_ref, &tip).await?
    } else {
        Vec::new()
    };
    let topics = if input.topics {
        crate::topics::list_repository_topics(ctx, actor, template_ref.clone()).await?
    } else {
        Vec::new()
    };
    let description = input
        .description
        .clone()
        .unwrap_or_else(|| template.description.clone());
    let created = repos::create_repository(
        ctx,
        actor,
        CreateRepository {
            owner: input.owner.clone(),
            name: input.name.clone(),
            description: Some(description.clone()),
            visibility: input.visibility.unwrap_or(Visibility::Private),
            object_format: template.object_format,
            default_branch: Some(template.default_branch.clone()),
        },
    )
    .await?;
    let made = fill(ctx, actor, &template, &created, &description, files, topics).await;
    match made {
        Ok(()) => repos::get_repository(ctx, actor, RepoRef::Id(created.id)).await,
        Err(error) => {
            discard(ctx, actor, created.id).await;
            Err(error)
        }
    }
}

async fn fill(
    ctx: &Ctx,
    actor: &Actor,
    template: &Repository,
    created: &Repository,
    description: &str,
    files: Vec<Collected>,
    topics: Vec<String>,
) -> Result<(), Error> {
    if !files.is_empty() {
        let vars = variables(
            template,
            &created.owner.name,
            &created.name,
            description,
            &ctx.base_url(),
        );
        let outcome = code_write::commit_files(
            ctx,
            actor,
            CommitFiles {
                repo: RepoRef::Id(created.id),
                branch: created.default_branch.clone(),
                create_branch: true,
                start: None,
                expected_tip: None,
                files: operations(files, &vars),
                message: format!("Initial commit from template {}", template.full_name),
                signoff: false,
                allow_empty: false,
            },
        )
        .await?;
        if let CommitOutcome::Conflicts(conflicts) = outcome {
            tracing::error!(?conflicts, "a generated file path was refused");
            return Err(Error::invalid("template", codes::INVALID));
        }
    }
    if !topics.is_empty() {
        crate::topics::set_repository_topics(ctx, actor, RepoRef::Id(created.id), topics).await?;
    }
    Ok(())
}

async fn discard(ctx: &Ctx, actor: &Actor, id: RepoId) {
    if let Err(error) = repos::delete_repository(ctx, actor, RepoRef::Id(id)).await {
        tracing::error!(%error, repo = %id, "cannot remove a repository whose generation failed");
    }
}
