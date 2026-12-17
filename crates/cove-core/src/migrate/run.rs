//! The work of a migration: the steps, the pages, the mapping of users, and what is written for each kind.

use std::collections::HashMap;

use cove_store::forge_migrate::{self as store, MigrationRow};
use cove_store::ids::{ForgeMigrationId, IssueId, ReleaseId, RepoId, UserId};
use cove_store::{Timestamp, issues as issue_store, labels as label_store, milestones as milestone_store};

use super::model::*;
use super::source::{ItemKind, Source, SrcError};
use super::sources::{gitea, github, gitlab};
use super::{JobPayload, Migration, MigrationOptions, Progress, Service, StoredOptions};
use crate::actor::Actor;
use crate::auth_sources::secrets;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::last_commits::JobFailure;
use crate::mirrors::RemoteCredentials;
use crate::repos::{self, ImportRepository, RepoRef};
use crate::uow::UnitOfWork;
use crate::users::UserRef;

/// The steps in order; a migration saves the step it is at.
const STEPS: [&str; 7] = [
    "git",
    "labels",
    "milestones",
    "issues",
    "pulls",
    "releases",
    "wiki",
];

/// Why a run stopped before the end.
enum Stop {
    Source(SrcError),
    Core(Error),
    Cancelled,
}

impl From<SrcError> for Stop {
    fn from(error: SrcError) -> Self {
        Stop::Source(error)
    }
}

impl From<Error> for Stop {
    fn from(error: Error) -> Self {
        Stop::Core(error)
    }
}

impl From<cove_store::StoreError> for Stop {
    fn from(error: cove_store::StoreError) -> Self {
        Stop::Core(error.into())
    }
}

/// Runs the job `migrate.run`.
///
/// # Errors
/// [`JobFailure`]: a payload that does not parse (permanent) or a fault of the server (retryable; a failed
/// migration is recorded, not retried).
pub async fn run_migration_job(ctx: &Ctx, payload: &str) -> Result<(), JobFailure> {
    let payload: JobPayload = serde_json::from_str(payload).map_err(|e| JobFailure {
        retryable: false,
        message: format!("bad payload: {e}"),
    })?;
    let fail = |retryable: bool, message: String| JobFailure { retryable, message };
    let Some(row) = store::get(ctx.store().reader(), ForgeMigrationId::new(payload.migration))
        .await
        .map_err(|e| fail(true, e.to_string()))?
    else {
        return Ok(());
    };
    if matches!(row.state.as_str(), "done" | "cancelled") {
        return Ok(());
    }
    let actor = crate::users::user_actor(ctx, &Actor::System, UserRef::Id(row.owner_id))
        .await
        .map_err(|e| {
            fail(
                false,
                format!("the user who started the migration cannot act: {e}"),
            )
        })?;
    drive(ctx, &actor, row, None)
        .await
        .map(|_| ())
        .map_err(|e| fail(true, e.to_string()))
}

/// Runs a migration inside the call and returns it as it ended (`failed` and `cancelled` are results, not
/// errors).
///
/// # Errors
/// `Unauthenticated`, `NotFound`; `Internal` for a fault of the server.
pub async fn run_migration(ctx: &Ctx, actor: &Actor, id: i64) -> Result<Migration, Error> {
    let row = super::load(ctx, actor, id).await?;
    drive(ctx, actor, row, None).await
}

/// Runs a migration row with a source of the caller's (the import of a Gitea instance reads from its
/// database, not over HTTP).
pub(crate) async fn run_with_source(
    ctx: &Ctx,
    actor: &Actor,
    id: ForgeMigrationId,
    source: Box<dyn Source>,
) -> Result<Migration, Error> {
    let row = store::get(ctx.store().reader(), id)
        .await?
        .ok_or(Error::NotFound)?;
    drive(ctx, actor, row, Some(source)).await
}

struct Run<'a> {
    ctx: &'a Ctx,
    actor: &'a Actor,
    id: ForgeMigrationId,
    service: Service,
    options: MigrationOptions,
    progress: Progress,
    repo: Option<RepoId>,
    users: HashMap<String, Option<UserId>>,
}

async fn drive(
    ctx: &Ctx,
    actor: &Actor,
    row: MigrationRow,
    source: Option<Box<dyn Source>>,
) -> Result<Migration, Error> {
    if matches!(row.state.as_str(), "done" | "cancelled") {
        return Ok(Migration::from_row(&row));
    }
    let stored: StoredOptions = serde_json::from_str(&row.options).map_err(|_| Error::Internal)?;
    let service = if row.service == "gitea_instance" {
        Service::GiteaInstance
    } else {
        Service::parse(&row.service).ok_or(Error::Internal)?
    };
    let mut run = Run {
        ctx,
        actor,
        id: row.id,
        service,
        options: stored.options.clone(),
        progress: serde_json::from_str(&row.progress).unwrap_or_default(),
        repo: row.repository_id,
        users: HashMap::new(),
    };
    run.save("running", &row.step, row.cursor, "").await?;
    let outcome = run.steps(&row, &stored, source).await;
    let (state, step, cursor, error, internal) = match outcome {
        Ok(()) => ("done", "done".to_owned(), 1, String::new(), false),
        Err(Stop::Cancelled) => {
            let now = store::get(ctx.store().reader(), row.id)
                .await?
                .ok_or(Error::Internal)?;
            ("cancelled", now.step, now.cursor, String::new(), false)
        }
        Err(Stop::Source(error)) => {
            let now = store::get(ctx.store().reader(), row.id)
                .await?
                .ok_or(Error::Internal)?;
            ("failed", now.step, now.cursor, error.to_string(), false)
        }
        Err(Stop::Core(error)) => {
            let now = store::get(ctx.store().reader(), row.id)
                .await?
                .ok_or(Error::Internal)?;
            let internal = matches!(error, Error::Internal | Error::DeadlineExceeded);
            ("failed", now.step, now.cursor, error.to_string(), internal)
        }
    };
    run.save(state, &step, cursor, &error).await?;
    if internal {
        return Err(Error::Internal);
    }
    let row = store::get(ctx.store().reader(), row.id)
        .await?
        .ok_or(Error::Internal)?;
    Ok(Migration::from_row(&row))
}

impl Run<'_> {
    async fn save(&self, state: &str, step: &str, cursor: i64, error: &str) -> Result<(), Error> {
        let mut uow = self.ctx.write(self.actor).await?;
        self.save_in(&mut uow, state, step, cursor, error).await?;
        uow.commit().await?;
        Ok(())
    }

    async fn save_in(
        &self,
        uow: &mut UnitOfWork,
        state: &str,
        step: &str,
        cursor: i64,
        error: &str,
    ) -> Result<(), Error> {
        let now = uow.now();
        let progress = serde_json::to_string(&self.progress).map_err(|_| Error::Internal)?;
        store::save(
            uow.tx(),
            self.id,
            &store::Save {
                state,
                step,
                cursor,
                progress: &progress,
                error,
                now,
            },
        )
        .await?;
        Ok(())
    }

    async fn check_cancel(&self) -> Result<(), Stop> {
        if store::cancel_requested(self.ctx.store().reader(), self.id).await? {
            return Err(Stop::Cancelled);
        }
        Ok(())
    }

    async fn steps(
        &mut self,
        row: &MigrationRow,
        stored: &StoredOptions,
        given: Option<Box<dyn Source>>,
    ) -> Result<(), Stop> {
        let token = if row.token.is_empty() {
            String::new()
        } else {
            secrets::open(&secrets::instance_key(self.ctx).await?, &row.token)?
        };
        let page_size = stored.options.page_size.map(|n| n as usize);
        let base = row.base_url.clone();
        let client_err = |e: SrcError| Stop::Source(e);
        let source: Box<dyn Source> = match (given, self.service) {
            (Some(given), _) => given,
            (None, Service::GiteaInstance) => return Err(Stop::Core(Error::Internal)),
            (None, Service::Gitea | Service::Forgejo | Service::Gogs) => Box::new(gitea::GiteaSource::new(
                gitea::client(self.ctx, &base, token.clone()).map_err(client_err)?,
                &base,
                &row.source_path,
                page_size.unwrap_or(50),
                self.service != Service::Gogs,
            )),
            (None, Service::Github) => Box::new(github::GithubSource::new(
                github::client(self.ctx, &base, token.clone()).map_err(client_err)?,
                &base,
                &row.source_path,
                page_size.unwrap_or(100),
            )),
            (None, Service::Gitlab) => Box::new(gitlab::GitlabSource::new(
                gitlab::client(self.ctx, &base, token.clone()).map_err(client_err)?,
                &base,
                &row.source_path,
                page_size.unwrap_or(100),
            )),
        };
        let first = STEPS.iter().position(|s| *s == row.step).unwrap_or(0);
        for index in first..STEPS.len() {
            let step = STEPS[index];
            let start = if index == first {
                u32::try_from(row.cursor).unwrap_or(1).max(1)
            } else {
                1
            };
            self.check_cancel().await?;
            let next = STEPS.get(index + 1).copied().unwrap_or("done");
            match step {
                "git" => self.git(row, stored, &*source, &token).await?,
                "labels" if self.options.labels => self.labels(&*source, start, step, next).await?,
                "milestones" if self.options.milestones => {
                    self.milestones(&*source, start, step, next).await?
                }
                "issues" if self.options.issues => self.issues(&*source, start, step, next).await?,
                "pulls" if self.options.pull_requests && source.has_pulls() => {
                    self.pulls(&*source, start, step, next).await?;
                }
                "releases" if self.options.releases => self.releases(&*source, start, step, next).await?,
                "wiki" if self.options.wiki => {
                    self.progress
                        .note("the wiki was not copied: wikis are not stored yet");
                }
                _ => {}
            }
            self.save("running", next, 1, "").await?;
        }
        Ok(())
    }

    async fn git(
        &mut self,
        row: &MigrationRow,
        stored: &StoredOptions,
        source: &dyn Source,
        token: &str,
    ) -> Result<(), Stop> {
        if self.repo.is_some() {
            return Ok(());
        }
        let description = match &self.options.description {
            Some(d) => Some(d.clone()),
            None => source
                .repository()
                .await
                .ok()
                .map(|r| r.description)
                .filter(|d| !d.is_empty()),
        };
        let mut url = stored.clone_url.clone();
        if !url.trim_end_matches('/').ends_with(".git") {
            url = format!("{}.git", url.trim_end_matches('/'));
        }
        let made = repos::import_repository(
            self.ctx,
            self.actor,
            ImportRepository {
                owner: Some(UserRef::Id(row.target_owner_id)),
                name: row.target_name.clone(),
                url,
                credentials: (!token.is_empty()).then(|| RemoteCredentials {
                    username: self.service.token_user().to_owned(),
                    password: token.to_owned(),
                }),
                description,
                visibility: self.options.visibility,
                mirror: false,
                mirror_interval_seconds: None,
            },
        )
        .await?;
        let mut uow = self.ctx.write(self.actor).await?;
        store::set_repository(uow.tx(), self.id, made.id).await?;
        uow.commit().await?;
        self.repo = Some(made.id);
        Ok(())
    }

    fn repo(&self) -> Result<RepoId, Stop> {
        self.repo.ok_or(Stop::Core(Error::Internal))
    }

    /// The position to save after a page: the next page, or the first of the next step.
    fn position(step: &str, next: &str, page: u32, last: bool) -> (String, i64) {
        if last {
            (next.to_owned(), 1)
        } else {
            (step.to_owned(), i64::from(page) + 1)
        }
    }

    async fn labels(
        &mut self,
        source: &dyn Source,
        mut page: u32,
        step: &str,
        next: &str,
    ) -> Result<(), Stop> {
        let repo = self.repo()?;
        loop {
            self.check_cancel().await?;
            let items = source.labels(page).await?;
            let last = items.len() < source.page_size();
            let mut uow = self.ctx.write(self.actor).await?;
            let now = uow.now();
            for label in &items {
                self.progress.labels.seen += 1;
                let name: String = label.name.trim().chars().take(50).collect();
                if name.is_empty() {
                    continue;
                }
                let lower = name.to_lowercase();
                if store::item(uow.tx(), self.id, "label", &lower).await?.is_some() {
                    continue;
                }
                let local = match label_store::get_by_lower_name(uow.tx(), repo, &lower).await? {
                    Some(existing) => existing.id,
                    None => {
                        let id = label_store::insert(
                            uow.tx(),
                            &label_store::NewLabel {
                                repository_id: repo,
                                name: &name,
                                lower_name: &lower,
                                color: &color(&label.color),
                                description: &label.description.chars().take(200).collect::<String>(),
                                is_exclusive: label.exclusive && name.contains("::"),
                                now,
                            },
                        )
                        .await?;
                        self.progress.labels.created += 1;
                        id
                    }
                };
                store::put_item(uow.tx(), self.id, "label", &lower, local.get()).await?;
            }
            let (to_step, cursor) = Self::position(step, next, page, last);
            self.save_in(&mut uow, "running", &to_step, cursor, "").await?;
            uow.commit().await?;
            if last {
                return Ok(());
            }
            page += 1;
        }
    }

    async fn milestones(
        &mut self,
        source: &dyn Source,
        mut page: u32,
        step: &str,
        next: &str,
    ) -> Result<(), Stop> {
        let repo = self.repo()?;
        loop {
            self.check_cancel().await?;
            let items = source.milestones(page).await?;
            let last = items.len() < source.page_size();
            let mut uow = self.ctx.write(self.actor).await?;
            let now = uow.now();
            for m in &items {
                self.progress.milestones.seen += 1;
                let title: String = single_line(&m.title, 255);
                if title.is_empty() {
                    continue;
                }
                let lower = title.to_lowercase();
                if store::item(uow.tx(), self.id, "milestone", &lower)
                    .await?
                    .is_some()
                {
                    continue;
                }
                let local = match milestone_store::get_by_lower_title(uow.tx(), repo, &lower).await? {
                    Some(existing) => existing.id,
                    None => {
                        let created = m.created_at.unwrap_or(now);
                        let id = milestone_store::insert(
                            uow.tx(),
                            &milestone_store::NewMilestone {
                                repository_id: repo,
                                title: &title,
                                lower_title: &lower,
                                description: &body(&m.description),
                                due_at: m.due,
                                now,
                            },
                        )
                        .await?;
                        let closed_at = m.closed.then(|| m.closed_at.unwrap_or(created));
                        store::set_milestone_closed(uow.tx(), id, m.closed, closed_at, created, created)
                            .await?;
                        self.progress.milestones.created += 1;
                        id
                    }
                };
                store::put_item(uow.tx(), self.id, "milestone", &lower, local.get()).await?;
            }
            let (to_step, cursor) = Self::position(step, next, page, last);
            self.save_in(&mut uow, "running", &to_step, cursor, "").await?;
            uow.commit().await?;
            if last {
                return Ok(());
            }
            page += 1;
        }
    }

    async fn all_comments(
        &self,
        source: &dyn Source,
        kind: ItemKind,
        number: i64,
    ) -> Result<Vec<SrcComment>, Stop> {
        let mut all = Vec::new();
        for page in 1..=2000 {
            let items = source.comments(kind, number, page).await?;
            let last = items.len() < source.page_size();
            all.extend(items.into_iter().filter(|c| !c.id.is_empty()));
            if last {
                break;
            }
        }
        Ok(all)
    }

    async fn issues(
        &mut self,
        source: &dyn Source,
        mut page: u32,
        step: &str,
        next: &str,
    ) -> Result<(), Stop> {
        loop {
            self.check_cancel().await?;
            let items = source.issues(page).await?;
            let last = items.len() < source.page_size();
            let mut fetched = Vec::new();
            for item in items.into_iter().filter(|i| i.number > 0) {
                let comments = self.all_comments(source, ItemKind::Issue, item.number).await?;
                fetched.push((item, comments));
            }
            let mut uow = self.ctx.write(self.actor).await?;
            for (item, comments) in &fetched {
                self.progress.issues.seen += 1;
                self.write_item(&mut uow, ItemKind::Issue, item, None, comments)
                    .await?;
            }
            let (to_step, cursor) = Self::position(step, next, page, last);
            self.save_in(&mut uow, "running", &to_step, cursor, "").await?;
            uow.commit().await?;
            if last {
                return Ok(());
            }
            page += 1;
        }
    }

    async fn pulls(
        &mut self,
        source: &dyn Source,
        mut page: u32,
        step: &str,
        next: &str,
    ) -> Result<(), Stop> {
        loop {
            self.check_cancel().await?;
            let items = source.pulls(page).await?;
            let last = items.len() < source.page_size();
            let mut fetched = Vec::new();
            for pull in items {
                let comments = self
                    .all_comments(source, ItemKind::Pull, pull.item.number)
                    .await?;
                fetched.push((pull, comments));
            }
            let mut uow = self.ctx.write(self.actor).await?;
            for (pull, comments) in &fetched {
                self.progress.pulls.seen += 1;
                self.write_item(&mut uow, ItemKind::Pull, &pull.item, Some(pull), comments)
                    .await?;
            }
            let (to_step, cursor) = Self::position(step, next, page, last);
            self.save_in(&mut uow, "running", &to_step, cursor, "").await?;
            uow.commit().await?;
            if last {
                return Ok(());
            }
            page += 1;
        }
    }

    /// Writes an issue or a pull request with its comments, unless it is there already.
    async fn write_item(
        &mut self,
        uow: &mut UnitOfWork,
        kind: ItemKind,
        item: &SrcItem,
        pull: Option<&SrcPull>,
        comments: &[SrcComment],
    ) -> Result<(), Stop> {
        let repo = self.repo()?;
        let now = uow.now();
        let (kind_name, db_kind) = match kind {
            ItemKind::Issue => ("issue", "issue"),
            ItemKind::Pull => ("pull", "pull_request"),
        };
        let key = item.number.to_string();
        let issue_id = match store::item(uow.tx(), self.id, kind_name, &key).await? {
            Some(local) => IssueId::new(local),
            None => {
                let created = item.created_at.unwrap_or(now);
                let updated = item.updated_at.unwrap_or(created);
                let author = self.user(uow, item.author.as_ref()).await?;
                let closed = if item.closed {
                    let by = match pull.and_then(|p| p.merged_by.as_ref()) {
                        Some(u) => self.user(uow, Some(u)).await?,
                        None => None,
                    };
                    let at = item
                        .closed_at
                        .or(pull.and_then(|p| p.merged_at))
                        .unwrap_or(updated);
                    Some((at, by))
                } else {
                    None
                };
                let number = if issue_store::get_by_number(uow.tx(), repo, item.number)
                    .await?
                    .is_some()
                {
                    issue_store::next_number(uow.tx(), repo).await?
                } else {
                    item.number
                };
                let title = single_line(&item.title, 255);
                let id = store::insert_issue(
                    uow.tx(),
                    &store::ImportedIssue {
                        repository_id: repo,
                        number,
                        kind: db_kind,
                        title: if title.is_empty() { "(no title)" } else { &title },
                        body: &body(&item.body),
                        author_id: author,
                        created_at: created,
                        updated_at: updated,
                        closed,
                    },
                )
                .await?;
                for name in &item.labels {
                    let lower = name.trim().to_lowercase();
                    match label_store::get_by_lower_name(uow.tx(), repo, &lower).await? {
                        Some(label) => {
                            label_store::attach(uow.tx(), id, label.id, created).await?;
                        }
                        None if self.options.labels => {
                            self.progress.note(format!("unknown label {name:?} skipped"))
                        }
                        None => {}
                    }
                }
                if let Some(title) = item.milestone.as_deref().filter(|_| self.options.milestones) {
                    let lower = single_line(title, 255).to_lowercase();
                    if let Some(m) = milestone_store::get_by_lower_title(uow.tx(), repo, &lower).await? {
                        milestone_store::set_of_issue(uow.tx(), id, Some(m.id)).await?;
                    }
                }
                for assignee in &item.assignees {
                    if let Some(user) = self.user(uow, Some(assignee)).await? {
                        store::add_assignee(uow.tx(), id, user, created).await?;
                    }
                }
                if let Some(p) = pull {
                    let zero = "0".repeat(40);
                    cove_store::pulls::insert(
                        uow.tx(),
                        &cove_store::pulls::NewPull {
                            issue_id: id,
                            repository_id: repo,
                            head_branch: &p.head_branch,
                            base_branch: &p.base_branch,
                            head_commit: if p.head_sha.is_empty() { &zero } else { &p.head_sha },
                            base_commit: if p.base_sha.is_empty() { &zero } else { &p.base_sha },
                            merge_base: None,
                            is_draft: p.draft,
                            head_repository: None,
                        },
                    )
                    .await?;
                    if p.merged {
                        let by = match p.merged_by.as_ref() {
                            Some(u) => self.user(uow, Some(u)).await?,
                            None => None,
                        };
                        store::set_pull_merged(
                            uow.tx(),
                            id,
                            p.merged_at.or(item.closed_at).unwrap_or(updated),
                            by,
                            p.merge_commit.as_deref(),
                        )
                        .await?;
                    }
                    if item.closed {
                        store::set_head_deleted(uow.tx(), id, true).await?;
                    }
                }
                store::put_item(uow.tx(), self.id, kind_name, &key, id.get()).await?;
                match kind {
                    ItemKind::Issue => self.progress.issues.created += 1,
                    ItemKind::Pull => self.progress.pulls.created += 1,
                }
                id
            }
        };
        for comment in comments {
            self.progress.comments.seen += 1;
            let ckey = format!("{kind_name}:{key}:{}", comment.id);
            if store::item(uow.tx(), self.id, "comment", &ckey).await?.is_some() {
                continue;
            }
            let created = comment.created_at.unwrap_or(now);
            let author = self.user(uow, comment.author.as_ref()).await?;
            let local = store::insert_comment(
                uow.tx(),
                &store::ImportedComment {
                    issue_id,
                    author_id: author,
                    body: &body(&comment.body),
                    created_at: created,
                    updated_at: comment.updated_at.unwrap_or(created),
                },
            )
            .await?;
            store::put_item(uow.tx(), self.id, "comment", &ckey, local).await?;
            self.progress.comments.created += 1;
        }
        Ok(())
    }

    async fn releases(
        &mut self,
        source: &dyn Source,
        mut page: u32,
        step: &str,
        next: &str,
    ) -> Result<(), Stop> {
        let repo = self.repo()?;
        loop {
            self.check_cancel().await?;
            let items = source.releases(page).await?;
            let last = items.len() < source.page_size();
            let mut uow = self.ctx.write(self.actor).await?;
            let now = uow.now();
            let mut made: Vec<(ReleaseId, &SrcRelease)> = Vec::new();
            for r in &items {
                self.progress.releases.seen += 1;
                if r.tag.trim().is_empty() {
                    self.progress.note("a release without a tag was skipped");
                    continue;
                }
                let local = match store::item(uow.tx(), self.id, "release", &r.id).await? {
                    Some(local) => ReleaseId::new(local),
                    None => match cove_store::releases::get_by_tag(uow.tx(), repo, &r.tag).await? {
                        Some(existing) => existing.id,
                        None => {
                            let created = r.created_at.or(r.published_at).unwrap_or(now);
                            let author = self.user(uow_ref(&mut uow), r.author.as_ref()).await?;
                            let id = cove_store::releases::insert(
                                uow.tx(),
                                &cove_store::releases::NewRelease {
                                    repository_id: repo,
                                    tag_name: &r.tag,
                                    target: &r.target,
                                    title: &single_line(&r.title, 255),
                                    body: &body(&r.body),
                                    is_draft: r.draft,
                                    is_prerelease: r.prerelease,
                                    author_id: author,
                                    now: created,
                                },
                            )
                            .await?;
                            store::set_release_times(
                                uow.tx(),
                                id,
                                created,
                                (!r.draft).then(|| r.published_at.unwrap_or(created)),
                            )
                            .await?;
                            self.progress.releases.created += 1;
                            id
                        }
                    },
                };
                store::put_item(uow.tx(), self.id, "release", &r.id, local.get()).await?;
                made.push((local, r));
            }
            uow.commit().await?;
            // The files: outside the transaction (a download takes long); a name a release has already is not
            // fetched again, so a resumed run adds what is missing.
            for (id, release) in made {
                self.assets(source, repo, id, release).await?;
            }
            let (to_step, cursor) = Self::position(step, next, page, last);
            self.save("running", &to_step, cursor, "").await?;
            if last {
                return Ok(());
            }
            page += 1;
        }
    }

    async fn assets(
        &mut self,
        source: &dyn Source,
        repo: RepoId,
        release: ReleaseId,
        item: &SrcRelease,
    ) -> Result<(), Stop> {
        let existing: Vec<String> =
            cove_store::attachments::list_for_release(self.ctx.store().reader(), release, 1000)
                .await?
                .into_iter()
                .map(|a| a.name)
                .collect();
        for asset in &item.assets {
            self.progress.assets.seen += 1;
            if existing.contains(&asset.name) {
                continue;
            }
            let max = usize::try_from(self.options.asset_max_bytes).unwrap_or(usize::MAX);
            if asset.size > self.options.asset_max_bytes {
                self.progress.note(format!(
                    "file {} is larger than the limit and was skipped",
                    asset.name
                ));
                continue;
            }
            let content = match source.asset(asset, max).await {
                Ok(content) => content,
                Err(SrcError::NotFound) => {
                    self.progress
                        .note(format!("file {} is gone at the source", asset.name));
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            let uploaded = crate::releases::upload_release_asset(
                self.ctx,
                self.actor,
                RepoRef::Id(repo),
                release,
                &asset.name,
                Some(asset.content_type.clone()).filter(|c| !c.is_empty()),
                &content,
            )
            .await;
            match uploaded {
                Ok(_) => self.progress.assets.created += 1,
                Err(Error::Invalid { .. } | Error::Conflict { .. }) => {
                    self.progress
                        .note(format!("file {} was refused and skipped", asset.name));
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    /// The local user for a source user: mapped before, an existing user (e-mail address, then name when
    /// asked for), or a new placeholder.
    async fn user(&mut self, uow: &mut UnitOfWork, user: Option<&SrcUser>) -> Result<Option<UserId>, Error> {
        let Some(user) = user.filter(|u| !u.login.is_empty()) else {
            return Ok(None);
        };
        let key = user.login.to_lowercase();
        if let Some(found) = self.users.get(&key) {
            return Ok(*found);
        }
        if let Some((id, _)) = store::mapped_user(uow.tx(), self.id, &key).await? {
            self.users.insert(key, Some(id));
            return Ok(Some(id));
        }
        self.progress.users.seen += 1;
        let email = user.email.trim().to_lowercase();
        let mut found = None;
        if email.contains('@') && !email.contains("noreply") {
            found = store::user_by_verified_email(uow.tx(), &email).await?;
        }
        if found.is_none() && self.options.map_users_by_name {
            found = cove_store::users::get_by_lower_name(uow.tx(), &key)
                .await?
                .filter(|u| u.state == "active")
                .map(|u| u.id);
        }
        let (id, placeholder) = match found {
            Some(id) => (id, false),
            None => {
                self.progress.users.created += 1;
                (self.placeholder(uow, user).await?, true)
            }
        };
        store::put_mapped_user(uow.tx(), self.id, &key, id, placeholder).await?;
        self.users.insert(key, Some(id));
        Ok(Some(id))
    }

    async fn placeholder(&self, uow: &mut UnitOfWork, user: &SrcUser) -> Result<UserId, Error> {
        let base: String = user
            .login
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                    c
                } else {
                    '-'
                }
            })
            .collect::<String>()
            .trim_matches(|c: char| !c.is_ascii_alphanumeric())
            .chars()
            .take(24)
            .collect();
        let base = if base.is_empty() { "user".to_owned() } else { base };
        let suffix = self.service.as_str();
        let now = uow.now();
        for attempt in 0..100u32 {
            // The name is the source's login with the kind of source after it, so a real account of the
            // plain name can still be made (or mapped by name) later and is not confused with the placeholder.
            let name = match attempt {
                0 => format!("{base}-{suffix}"),
                n => format!("{base}-{suffix}-{}", n + 1),
            };
            if crate::users::rules::check_name(&name).is_err() {
                continue;
            }
            let lower = name.to_lowercase();
            let email = format!("{lower}@placeholder.invalid");
            let taken = cove_store::users::taken(uow.tx(), &lower, &email, None).await?;
            if taken.name || taken.email || taken.redirect {
                continue;
            }
            return Ok(cove_store::users::insert(
                uow.tx(),
                &cove_store::users::NewUser {
                    name: &name,
                    lower_name: &lower,
                    email: &email,
                    lower_email: &email,
                    display_name: if user.name.is_empty() {
                        &user.login
                    } else {
                        &user.name
                    },
                    is_admin: false,
                    state: "disabled",
                    password_hash: None,
                    now,
                },
            )
            .await?);
        }
        Err(Error::Internal)
    }
}

fn uow_ref(uow: &mut UnitOfWork) -> &mut UnitOfWork {
    uow
}

/// `#rrggbb` from `rrggbb` or `#rrggbb`; a grey for anything else.
fn color(text: &str) -> String {
    let hex = text.trim().trim_start_matches('#');
    if hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        format!("#{}", hex.to_ascii_lowercase())
    } else {
        "#ededed".to_owned()
    }
}

/// One line of at most `max` characters, trimmed.
fn single_line(text: &str, max: usize) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .chars()
        .take(max)
        .collect()
}

/// A body: no NUL, at most the service's limit.
fn body(text: &str) -> String {
    text.chars()
        .filter(|c| *c != '\0')
        .take(crate::issues::BODY_MAX_LEN)
        .collect()
}

#[allow(dead_code)]
fn unused(_: Timestamp) {}
