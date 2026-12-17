//! Import of a whole Gitea instance from its database and data directory (E18.9), offline: users with their
//! password hashes, organizations, repositories with their git data, labels, milestones, issues, pull
//! requests, comments, releases with files, and stars.
//!
//! # Rules
//!
//! - Administrators and `System` only (the CLI): `rgit-cove admin gitea-import <data-dir> [--dry-run]`.
//! - The input is Gitea's **data directory** (`gitea.db` SQLite database, `gitea-repositories/`,
//!   `attachments/`). A PostgreSQL or MySQL Gitea is imported after it is converted to SQLite (docs/dev/migrate.md);
//!   the database is opened read-only and never changed. Repositories are **copied**; the source stays.
//! - **Users** keep their names, e-mail addresses, full names, administrator flag and active state. A Gitea
//!   password hash (PBKDF2, Argon2) is stored in Gitea's format and verified at the next sign-in, which replaces
//!   it with the instance's own hash; bcrypt and scrypt hashes are not supported, those users have no password
//!   and must reset it. A name that exists here already is reused (nothing of it is changed); a user with a name
//!   this server does not allow, or whose e-mail address is taken, gets a note and a replacement address.
//! - **Content** goes through the migration framework ([`super::run`]): one migration row per repository
//!   (service `gitea_instance`) with a source that reads the dump. A repository imported before is found again
//!   and left alone, so a second run changes nothing.
//! - A **dry run** reads and checks everything and writes nothing: the report says what would be created and
//!   what would be skipped.
//! - Not imported: SSH and GPG keys, webhooks, watches, team structure beyond the owners of an organization
//!   (members of organizations are not added), organization labels, reviews and line comments, reactions,
//!   time tracking, wikis, LFS objects, actions. Each is counted in the report's notes.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use cove_store::forge_migrate as store;
use cove_store::gitea_db::{self, GiteaDump, GiteaIssue, GiteaRepo, GiteaUser};
use cove_store::ids::{RepoId, UserId};
use serde::{Deserialize, Serialize};

use super::gitea_hash;
use super::model::*;
use super::source::{ItemKind, Source, SrcError};
use super::{MigrationOptions, StoredOptions};
use crate::actor::{Access, Actor};
use crate::auth_sources::BoxFuture;
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::repos::{self, AdoptMode, AdoptRepositories, RepoRef, UpdateRepository, Visibility};
use crate::users::UserRef;

/// Input of [`import_gitea_instance`].
#[derive(Clone, Debug, Deserialize)]
pub struct ImportGiteaInstance {
    /// Gitea's data directory, an absolute path on the server.
    pub data_dir: String,
    /// The database file when it is not `<data_dir>/gitea.db`.
    #[serde(default)]
    pub database: Option<String>,
    /// Check and report only.
    #[serde(default)]
    pub dry_run: bool,
}

/// What was (or in a dry run: would be) done, and what was left out.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct GiteaImportReport {
    /// A dry run: nothing was written.
    pub dry_run: bool,
    /// Users in the dump (organizations and system accounts excluded).
    pub users_found: u64,
    /// Users made.
    pub users_created: u64,
    /// Users with a password hash that can be verified.
    pub users_with_password: u64,
    /// Organizations in the dump.
    pub organizations_found: u64,
    /// Organizations made.
    pub organizations_created: u64,
    /// Repositories in the dump.
    pub repositories_found: u64,
    /// Repositories imported.
    pub repositories_created: u64,
    /// Issues made.
    pub issues_created: u64,
    /// Pull requests made.
    pub pulls_created: u64,
    /// Comments made.
    pub comments_created: u64,
    /// Labels made.
    pub labels_created: u64,
    /// Milestones made.
    pub milestones_created: u64,
    /// Releases made.
    pub releases_created: u64,
    /// Release files made.
    pub assets_created: u64,
    /// Stars made.
    pub stars_created: u64,
    /// Counts in the dump to compare with the `_created` ones: issues, pulls, comments, labels, milestones,
    /// releases.
    pub in_dump: DumpCounts,
    /// What was skipped or changed and why (at most 100 notes).
    pub notes: Vec<String>,
}

/// Counts of the dump (of the repositories that are imported).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct DumpCounts {
    /// Issues (no pull requests).
    pub issues: u64,
    /// Pull requests.
    pub pulls: u64,
    /// Comments.
    pub comments: u64,
    /// Labels.
    pub labels: u64,
    /// Milestones.
    pub milestones: u64,
    /// Releases.
    pub releases: u64,
}

impl GiteaImportReport {
    fn note(&mut self, text: impl Into<String>) {
        if self.notes.len() < 100 {
            self.notes.push(text.into());
        }
    }
}

/// Imports a Gitea instance.
///
/// Errors: `Unauthenticated`, `Forbidden` (not an administrator); `Invalid` on `data_dir` (`required`, `unknown`),
/// `database` (`unknown`: no such file, or no Gitea schema).
pub async fn import_gitea_instance(
    ctx: &Ctx,
    actor: &Actor,
    input: ImportGiteaInstance,
) -> Result<GiteaImportReport, Error> {
    crate::instance::administer(actor, Access::Write)?;
    let mut v = Validation::new();
    if input.data_dir.trim().is_empty() {
        v.check("data_dir", Err(codes::REQUIRED));
    }
    v.finish()?;
    let root = PathBuf::from(input.data_dir.trim());
    if !root.is_dir() {
        return Err(Error::invalid("data_dir", codes::UNKNOWN));
    }
    let db = input
        .database
        .as_deref()
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("gitea.db"));
    if !db.is_file() {
        return Err(Error::invalid("database", codes::UNKNOWN));
    }
    let dump = gitea_db::read(&db).await.map_err(|e| {
        tracing::info!(error = %e, "the Gitea database cannot be read");
        Error::invalid("database", codes::INVALID)
    })?;
    let mut report = GiteaImportReport {
        dry_run: input.dry_run,
        ..Default::default()
    };
    let dump = Arc::new(dump);
    let plan = Plan::new(&dump);
    report.users_found = plan.users().count() as u64;
    report.organizations_found = plan.orgs().count() as u64;
    report.repositories_found = dump.repos.len() as u64;
    report.in_dump = DumpCounts {
        issues: dump.issues.iter().filter(|i| !i.is_pull).count() as u64,
        pulls: dump.issues.iter().filter(|i| i.is_pull).count() as u64,
        comments: dump.comments.len() as u64,
        labels: dump.labels.len() as u64,
        milestones: dump.milestones.len() as u64,
        releases: dump.releases.len() as u64,
    };
    let repos_dir = root.join("gitea-repositories");
    let attachments_dir = root.join("attachments");

    // Users, then organizations: the owners of repositories.
    let mut local: HashMap<i64, UserId> = HashMap::new();
    for user in plan.users() {
        if let Err(note) = check_user(user) {
            report.note(note);
            continue;
        }
        if legacy_hash(user).is_some() {
            report.users_with_password += 1;
        } else if !user.passwd.is_empty() {
            report.note(format!(
                "user {}: the password hash ({}) is not supported, a reset is needed",
                user.name, user.algo
            ));
        }
        if input.dry_run {
            continue;
        }
        match create_user(ctx, actor, user, &mut report).await? {
            Some(id) => {
                local.insert(user.id, id);
            }
            None => {}
        }
    }
    let first_admin = plan
        .users()
        .find(|u| u.is_admin)
        .and_then(|u| local.get(&u.id).copied());
    for org in plan.orgs() {
        if input.dry_run {
            continue;
        }
        let owner = dump
            .org_owners
            .iter()
            .filter(|(o, _)| *o == org.id)
            .find_map(|(_, u)| local.get(u).copied())
            .or(first_admin);
        let existing =
            cove_store::users::get_owner_by_lower_name(ctx.store().reader(), &org.name.to_lowercase())
                .await?;
        if let Some(existing) = existing {
            local.insert(org.id, existing.id);
            report.note(format!("organization {} exists already and was reused", org.name));
            continue;
        }
        let Some(owner) = owner else {
            report.note(format!(
                "organization {} has no owner that was imported and was skipped",
                org.name
            ));
            continue;
        };
        match crate::orgs::create_organization(
            ctx,
            actor,
            crate::orgs::CreateOrganization {
                owner: Some(UserRef::Id(owner)),
                name: org.name.clone(),
                display_name: Some(org.full_name.clone()).filter(|n| !n.is_empty()),
                description: None,
                website: None,
                visibility: Default::default(),
            },
        )
        .await
        {
            Ok(created) => {
                local.insert(org.id, created.id);
                report.organizations_created += 1;
            }
            Err(error) => report.note(format!("organization {} was not created: {error}", org.name)),
        }
    }

    // Repositories with their content.
    let names: BTreeMap<i64, &GiteaUser> = dump.users.iter().map(|u| (u.id, u)).collect();
    for repo in &dump.repos {
        let Some(owner) = names.get(&repo.owner_id) else {
            report.note(format!("repository {}: its owner is not in the dump", repo.name));
            continue;
        };
        let label = format!("{}/{}", owner.name, repo.name);
        if input.dry_run {
            let dir = repo_dir(&repos_dir, &owner.name, &repo.name);
            if !dir.is_dir() {
                report.note(format!(
                    "repository {label}: the directory {} is missing",
                    dir.display()
                ));
            }
            continue;
        }
        let Some(&owner_id) = local.get(&repo.owner_id) else {
            report.note(format!("repository {label}: its owner was not imported"));
            continue;
        };
        if store::find(ctx.store().reader(), "gitea_instance", owner_id, &label)
            .await?
            .is_some()
        {
            report.note(format!(
                "repository {label} was imported before and was left alone"
            ));
            continue;
        }
        let dir = repo_dir(&repos_dir, &owner.name, &repo.name);
        if !dir.is_dir() {
            report.note(format!(
                "repository {label}: the directory {} is missing",
                dir.display()
            ));
            continue;
        }
        import_repository(
            ctx,
            actor,
            &dump,
            &plan,
            repo,
            &label,
            owner_id,
            &dir,
            &attachments_dir,
            &local,
            &mut report,
        )
        .await?;
    }
    if !input.dry_run {
        let mut uow = ctx.write(actor).await?;
        let now = uow.now();
        for (uid, rid) in &dump.stars {
            let (Some(user), Some(repo)) = (
                local.get(uid),
                repo_local(ctx, &dump, &names, *rid, &local).await?,
            ) else {
                continue;
            };
            if cove_store::stars::insert(uow.tx(), repo, *user, now).await? {
                report.stars_created += 1;
            }
        }
        uow.commit().await?;
    }
    for what in ["SSH keys", "webhooks", "organization members and teams", "wikis"] {
        report.note(format!("{what} are not imported"));
    }
    Ok(report)
}

/// The local repository an imported Gitea repository became (for stars).
async fn repo_local(
    ctx: &Ctx,
    dump: &GiteaDump,
    users: &BTreeMap<i64, &GiteaUser>,
    gitea_repo: i64,
    local: &HashMap<i64, UserId>,
) -> Result<Option<RepoId>, Error> {
    let Some(repo) = dump.repos.iter().find(|r| r.id == gitea_repo) else {
        return Ok(None);
    };
    let (Some(owner), Some(owner_id)) = (users.get(&repo.owner_id), local.get(&repo.owner_id)) else {
        return Ok(None);
    };
    let found = store::find(
        ctx.store().reader(),
        "gitea_instance",
        *owner_id,
        &format!("{}/{}", owner.name, repo.name),
    )
    .await?;
    match found {
        Some(id) => Ok(store::get(ctx.store().reader(), id)
            .await?
            .and_then(|m| m.repository_id)),
        None => Ok(None),
    }
}

fn repo_dir(root: &Path, owner: &str, name: &str) -> PathBuf {
    root.join(owner.to_lowercase())
        .join(format!("{}.git", name.to_lowercase()))
}

struct Plan<'a> {
    dump: &'a GiteaDump,
}

impl<'a> Plan<'a> {
    fn new(dump: &'a GiteaDump) -> Self {
        Self { dump }
    }

    /// Real users (Gitea's system accounts have ids below 1).
    fn users(&self) -> impl Iterator<Item = &'a GiteaUser> {
        self.dump.users.iter().filter(|u| u.id > 0 && !u.is_org)
    }

    fn orgs(&self) -> impl Iterator<Item = &'a GiteaUser> {
        self.dump.users.iter().filter(|u| u.id > 0 && u.is_org)
    }
}

fn check_user(user: &GiteaUser) -> Result<(), String> {
    crate::users::rules::check_name(&user.name).map_err(|code| {
        format!(
            "user {} was skipped: the name is not allowed here ({code})",
            user.name
        )
    })
}

fn legacy_hash(user: &GiteaUser) -> Option<String> {
    gitea_hash::encode(&user.algo, &user.salt, &user.passwd)
}

async fn create_user(
    ctx: &Ctx,
    actor: &Actor,
    user: &GiteaUser,
    report: &mut GiteaImportReport,
) -> Result<Option<UserId>, Error> {
    let mut uow = ctx.write(actor).await?;
    let lower = user.name.to_lowercase();
    let mut email = user.email.trim().to_owned();
    let taken = cove_store::users::taken(uow.tx(), &lower, &email.to_lowercase(), None).await?;
    if taken.name {
        let existing = cove_store::users::get_by_lower_name(uow.tx(), &lower).await?;
        report.note(format!("user {} exists already and was reused", user.name));
        return Ok(existing.map(|u| u.id));
    }
    if email.is_empty() || taken.email {
        if !email.is_empty() {
            report.note(format!(
                "user {}: the e-mail address is taken, a replacement was set",
                user.name
            ));
        }
        email = format!("{lower}@imported.invalid");
    }
    let hash = legacy_hash(user);
    let now = uow.now();
    let id = cove_store::users::insert(
        uow.tx(),
        &cove_store::users::NewUser {
            name: &user.name,
            lower_name: &lower,
            email: &email,
            lower_email: &email.to_lowercase(),
            display_name: user.full_name.trim(),
            is_admin: user.is_admin,
            state: if user.active { "active" } else { "disabled" },
            password_hash: hash.as_deref(),
            now,
        },
    )
    .await?;
    uow.commit().await?;
    report.users_created += 1;
    Ok(Some(id))
}

#[allow(clippy::too_many_arguments)]
async fn import_repository(
    ctx: &Ctx,
    actor: &Actor,
    dump: &Arc<GiteaDump>,
    plan: &Plan<'_>,
    repo: &GiteaRepo,
    label: &str,
    owner_id: UserId,
    dir: &Path,
    attachments: &Path,
    local: &HashMap<i64, UserId>,
    report: &mut GiteaImportReport,
) -> Result<(), Error> {
    let adopted = repos::adopt_repositories(
        ctx,
        actor,
        AdoptRepositories {
            source: dir.to_string_lossy().into_owned(),
            tree: false,
            owner: Some(UserRef::Id(owner_id)),
            name: Some(repo.name.clone()),
            mode: AdoptMode::Copy,
            visibility: if repo.is_private {
                Visibility::Private
            } else {
                Visibility::Public
            },
        },
    )
    .await;
    let made = match adopted {
        Ok(report_of) => match report_of.adopted.into_iter().next() {
            Some(made) => made,
            None => {
                report.note(format!(
                    "repository {label} was not adopted: {}",
                    report_of
                        .skipped
                        .first()
                        .map(|s| s.reason.clone())
                        .unwrap_or_default()
                ));
                return Ok(());
            }
        },
        Err(Error::Conflict { code }) => {
            report.note(format!("repository {label} was not imported: {code}"));
            return Ok(());
        }
        Err(error) => {
            report.note(format!("repository {label} was not imported: {error}"));
            return Ok(());
        }
    };
    if !repo.description.is_empty() {
        let mut change = UpdateRepository::of(RepoRef::Id(made.id));
        change.description = Some(
            repo.description
                .chars()
                .take(repos::DESCRIPTION_MAX_LEN)
                .collect(),
        );
        repos::update_repository(ctx, actor, change).await?;
    }
    report.repositories_created += 1;

    // One migration row per repository, its users mapped in advance, its source the dump.
    let options = StoredOptions {
        clone_url: String::new(),
        options: MigrationOptions {
            wiki: false,
            ..Default::default()
        },
    };
    let options_text = serde_json::to_string(&options).map_err(|_| Error::Internal)?;
    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    let id = store::insert(
        uow.tx(),
        &store::NewMigration {
            owner_id: actor.user_id().unwrap_or(owner_id),
            service: "gitea_instance",
            base_url: "gitea:instance",
            source_path: label,
            repository_id: Some(made.id),
            target_owner_id: owner_id,
            target_name: &repo.name,
            token: "",
            options: &options_text,
            step: "labels",
            now,
        },
    )
    .await?;
    for user in plan.users() {
        if let Some(local_id) = local.get(&user.id) {
            store::put_mapped_user(uow.tx(), id, &user.name.to_lowercase(), *local_id, false).await?;
        }
    }
    uow.commit().await?;
    let source = DumpSource::new(dump.clone(), repo.id, attachments.to_path_buf());
    let done = super::run::run_with_source(ctx, actor, id, Box::new(source)).await?;
    let p = &done.progress;
    report.issues_created += p.issues.created;
    report.pulls_created += p.pulls.created;
    report.comments_created += p.comments.created;
    report.labels_created += p.labels.created;
    report.milestones_created += p.milestones.created;
    report.releases_created += p.releases.created;
    report.assets_created += p.assets.created;
    if done.state != super::MigrationState::Done {
        report.note(format!(
            "repository {label}: the content stopped at {} ({})",
            done.step, done.error
        ));
    }
    for note in &p.notes {
        report.note(format!("repository {label}: {note}"));
    }
    Ok(())
}

/// A source that serves one repository of the dump: everything in one page.
struct DumpSource {
    dump: Arc<GiteaDump>,
    repo: i64,
    attachments: PathBuf,
}

impl DumpSource {
    fn new(dump: Arc<GiteaDump>, repo: i64, attachments: PathBuf) -> Self {
        Self {
            dump,
            repo,
            attachments,
        }
    }

    fn user(&self, id: i64) -> Option<SrcUser> {
        self.dump
            .users
            .iter()
            .find(|u| u.id == id && id > 0)
            .map(|u| SrcUser {
                login: u.name.clone(),
                name: u.full_name.clone(),
                email: u.email.clone(),
            })
    }

    fn item(&self, issue: &GiteaIssue) -> SrcItem {
        let labels = self
            .dump
            .issue_labels
            .iter()
            .filter(|(i, _)| *i == issue.id)
            .filter_map(|(_, l)| self.dump.labels.iter().find(|x| x.id == *l))
            .map(|l| l.name.clone())
            .collect();
        SrcItem {
            number: issue.index,
            title: issue.title.clone(),
            body: issue.content.clone(),
            author: self.user(issue.poster_id),
            closed: issue.is_closed,
            created_at: issue.created,
            updated_at: issue.updated,
            closed_at: issue.closed.or(issue.updated),
            labels,
            milestone: self
                .dump
                .milestones
                .iter()
                .find(|m| m.id == issue.milestone_id && issue.milestone_id > 0)
                .map(|m| m.name.clone()),
            assignees: self
                .dump
                .assignees
                .iter()
                .filter(|(i, _)| *i == issue.id)
                .filter_map(|(_, u)| self.user(*u))
                .collect(),
        }
    }

    fn page<T>(page: u32, all: Vec<T>) -> Vec<T> {
        if page == 1 { all } else { Vec::new() }
    }
}

impl Source for DumpSource {
    fn page_size(&self) -> usize {
        usize::MAX
    }

    fn repository(&self) -> BoxFuture<'_, Result<SrcRepo, SrcError>> {
        Box::pin(async { Ok(SrcRepo::default()) })
    }

    fn labels(&self, page: u32) -> BoxFuture<'_, Result<Vec<SrcLabel>, SrcError>> {
        let all = self
            .dump
            .labels
            .iter()
            .filter(|l| l.repo_id == self.repo)
            .map(|l| SrcLabel {
                name: l.name.clone(),
                color: l.color.clone(),
                description: l.description.clone(),
                exclusive: false,
            })
            .collect();
        Box::pin(async move { Ok(Self::page(page, all)) })
    }

    fn milestones(&self, page: u32) -> BoxFuture<'_, Result<Vec<SrcMilestone>, SrcError>> {
        let all = self
            .dump
            .milestones
            .iter()
            .filter(|m| m.repo_id == self.repo)
            .map(|m| SrcMilestone {
                title: m.name.clone(),
                description: m.content.clone(),
                closed: m.is_closed,
                due: m.deadline,
                created_at: m.created,
                closed_at: m.closed,
            })
            .collect();
        Box::pin(async move { Ok(Self::page(page, all)) })
    }

    fn issues(&self, page: u32) -> BoxFuture<'_, Result<Vec<SrcItem>, SrcError>> {
        let all = self
            .dump
            .issues
            .iter()
            .filter(|i| i.repo_id == self.repo && !i.is_pull)
            .map(|i| self.item(i))
            .collect();
        Box::pin(async move { Ok(Self::page(page, all)) })
    }

    fn pulls(&self, page: u32) -> BoxFuture<'_, Result<Vec<SrcPull>, SrcError>> {
        let all = self
            .dump
            .issues
            .iter()
            .filter(|i| i.repo_id == self.repo && i.is_pull)
            .map(|i| {
                let part = self.dump.pulls.iter().find(|p| p.issue_id == i.id);
                let mut item = self.item(i);
                let merged = part.is_some_and(|p| p.has_merged);
                if merged {
                    item.closed = true;
                }
                SrcPull {
                    merged,
                    merged_at: part.and_then(|p| p.merged),
                    merged_by: part.and_then(|p| self.user(p.merger_id)),
                    merge_commit: part.map(|p| p.merged_commit.clone()).filter(|c| !c.is_empty()),
                    head_branch: part.map(|p| p.head_branch.clone()).unwrap_or_default(),
                    head_sha: String::new(),
                    base_branch: part.map(|p| p.base_branch.clone()).unwrap_or_default(),
                    base_sha: String::new(),
                    draft: false,
                    item,
                }
            })
            .collect();
        Box::pin(async move { Ok(Self::page(page, all)) })
    }

    fn comments(
        &self,
        _kind: ItemKind,
        number: i64,
        page: u32,
    ) -> BoxFuture<'_, Result<Vec<SrcComment>, SrcError>> {
        let all = self
            .dump
            .issues
            .iter()
            .find(|i| i.repo_id == self.repo && i.index == number)
            .map(|issue| {
                self.dump
                    .comments
                    .iter()
                    .filter(|c| c.issue_id == issue.id)
                    .map(|c| SrcComment {
                        id: c.id.to_string(),
                        author: self.user(c.poster_id),
                        body: c.content.clone(),
                        created_at: c.created,
                        updated_at: c.updated,
                    })
                    .collect()
            })
            .unwrap_or_default();
        Box::pin(async move { Ok(Self::page(page, all)) })
    }

    fn releases(&self, page: u32) -> BoxFuture<'_, Result<Vec<SrcRelease>, SrcError>> {
        let all = self
            .dump
            .releases
            .iter()
            .filter(|r| r.repo_id == self.repo)
            .map(|r| SrcRelease {
                id: r.id.to_string(),
                tag: r.tag_name.clone(),
                target: r.target.clone(),
                title: r.title.clone(),
                body: r.note.clone(),
                draft: r.is_draft,
                prerelease: r.is_prerelease,
                author: self.user(r.publisher_id),
                created_at: r.created,
                published_at: r.created,
                assets: self
                    .dump
                    .attachments
                    .iter()
                    .filter(|a| a.release_id == r.id)
                    .map(|a| SrcAsset {
                        id: a.uuid.clone(),
                        name: a.name.clone(),
                        content_type: String::new(),
                        size: u64::try_from(a.size).unwrap_or(0),
                        url: a.uuid.clone(),
                        api_download: false,
                    })
                    .collect(),
            })
            .collect();
        Box::pin(async move { Ok(Self::page(page, all)) })
    }

    fn asset(&self, asset: &SrcAsset, max_bytes: usize) -> BoxFuture<'_, Result<Vec<u8>, SrcError>> {
        // Gitea stores `attachments/<first two>/<next two>/<uuid>`; the uuid is checked, it names a path.
        let uuid = asset.url.clone();
        let path = self
            .attachments
            .join(uuid.get(0..1).unwrap_or("x"))
            .join(uuid.get(1..2).unwrap_or("x"))
            .join(&uuid);
        Box::pin(async move {
            if uuid.is_empty() || !uuid.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
                return Err(SrcError::NotFound);
            }
            let bytes = tokio::fs::read(&path).await.map_err(|_| SrcError::NotFound)?;
            if bytes.len() > max_bytes {
                return Err(SrcError::Failed("the file is larger than the limit".into()));
            }
            Ok(bytes)
        })
    }
}
