//! `doctor` (E14.5): compares the database with the disk and checks permissions and configuration, and
//! repairs what is safe to repair. Administrators and `System` only (a token needs `read:admin`, and
//! `write:admin` to repair).
//!
//! | Code | Severity | What | Repair |
//! |---|---|---|---|
//! | `database_integrity` | error | SQLite's own checks report damage | none (restore a backup) |
//! | `repository_missing` | error | a repository of the database has no directory | none (restore the directory from a backup) |
//! | `repository_directory_orphan` | warning | a directory under `repos/` that no repository owns | moved to `trash/` |
//! | `secret_key_permissions` | error | `secret.key` readable by others | `chmod 600` |
//! | `data_dir_permissions` | warning | the data directory open to others | `chmod 700` |
//! | `ssh_key_permissions` | warning | an SSH host key readable by others | `chmod 600` |
//! | `base_url_default` | warning | no public URL set: links point at `localhost` | none (set `base_url`) |
//! | `dead_jobs` | warning | background jobs failed for good | none (`retry_job`, `delete_job`) |
//! | `no_administrator` | info | nobody can administer the instance | none |
//!
//! A directory that belongs to nobody is moved to the trash, never deleted: the trash purge removes it
//! after the retention period, and a mistake can be undone until then.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, SystemTime};

use cove_git::Deadline;
use serde::Serialize;

use crate::Access;
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::instance::administer;
use crate::security_log::{NewEntry, kinds};

/// How serious a finding is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// For information.
    Info,
    /// Should be looked at.
    Warning,
    /// The instance is damaged or exposed.
    Error,
}

impl Severity {
    /// The name.
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Info => "info",
            Severity::Warning => "warning",
            Severity::Error => "error",
        }
    }
}

/// One finding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Finding {
    /// The stable code (see the module documentation).
    pub code: &'static str,
    /// How serious it is.
    pub severity: Severity,
    /// What is wrong, in English, with the path or id involved.
    pub message: String,
    /// Whether this run repaired it.
    pub repaired: bool,
}

/// The result of a run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Report {
    /// The findings, most serious first.
    pub findings: Vec<Finding>,
    /// Repositories in the database.
    pub repositories_checked: u64,
}

impl Report {
    /// Whether anything of severity `Warning` or above is left unrepaired.
    pub fn has_problems(&self) -> bool {
        self.findings
            .iter()
            .any(|f| f.severity >= Severity::Warning && !f.repaired)
    }
}

const LIST_TIMEOUT: Duration = Duration::from_secs(120);

/// Runs the checks; with `repair` it also repairs what the table in the module documentation says.
///
/// Errors: `Unauthenticated`, `Forbidden`, `Internal`.
pub async fn run_doctor(ctx: &Ctx, actor: &Actor, repair: bool) -> Result<Report, Error> {
    administer(actor, if repair { Access::Write } else { Access::Read })?;
    let mut findings = Vec::new();
    let mut add = |code, severity, message: String, repaired| {
        findings.push(Finding {
            code,
            severity,
            message,
            repaired,
        });
    };

    for text in cove_store::system::integrity_findings(ctx.store(), 20).await? {
        add("database_integrity", Severity::Error, text, false);
    }

    // The database against the disk.
    let disk = ctx
        .repos()
        .list_disk_repositories(Deadline::after(LIST_TIMEOUT))
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "doctor: cannot list the repository directories");
            Error::Internal
        })?;
    let mut in_database = std::collections::BTreeSet::new();
    let mut after = 0;
    loop {
        let page = cove_store::system::repository_sizes(ctx.store(), after, 500).await?;
        let Some(&(last, _)) = page.last() else { break };
        after = last;
        in_database.extend(page.into_iter().map(|(id, _)| id));
    }
    let on_disk: std::collections::BTreeSet<i64> = disk.iter().map(|r| r.id).collect();
    for id in in_database.difference(&on_disk) {
        add(
            "repository_missing",
            Severity::Error,
            format!("repository {id} is in the database but has no directory; restore it from a backup"),
            false,
        );
    }
    let mut repaired_any = false;
    for id in on_disk.difference(&in_database) {
        let mut repaired = false;
        if repair {
            match ctx
                .repos()
                .trash(*id, SystemTime::now(), Deadline::after(LIST_TIMEOUT))
                .await
            {
                Ok(Some(_)) => repaired = true,
                // Not where the layout puts it (the wrong shard directory): left for a person to look at.
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(repo = id, %error, "doctor: cannot move an orphan directory to the trash")
                }
            }
        }
        repaired_any |= repaired;
        add(
            "repository_directory_orphan",
            Severity::Warning,
            format!("the directory of repository {id} belongs to no repository of the database"),
            repaired,
        );
    }

    // Permissions.
    let data = ctx.data_dir();
    let mut fix = |path: &Path, want: u32, code, severity, what: &str| {
        let Ok(meta) = std::fs::metadata(path) else { return };
        let mode = meta.permissions().mode() & 0o777;
        if mode & !want & 0o077 == 0 {
            return;
        }
        let mut repaired = false;
        if repair && std::fs::set_permissions(path, std::fs::Permissions::from_mode(want)).is_ok() {
            repaired = true;
            repaired_any = true;
        }
        add(
            code,
            severity,
            format!("{what} {} has mode {mode:04o}, wanted {want:04o}", path.display()),
            repaired,
        );
    };
    fix(
        &data.join("secret.key"),
        0o600,
        "secret_key_permissions",
        Severity::Error,
        "the file",
    );
    fix(
        &data,
        0o700,
        "data_dir_permissions",
        Severity::Warning,
        "the directory",
    );
    if let Ok(entries) = std::fs::read_dir(data.join("ssh")) {
        for entry in entries.flatten() {
            let path = entry.path();
            // Public keys (`*.pub`) may be read by anyone.
            if path.is_file() && path.extension().is_none_or(|e| e != "pub") {
                fix(&path, 0o600, "ssh_key_permissions", Severity::Warning, "the file");
            }
        }
    }

    // Configuration.
    let base_url = ctx.base_url();
    let local_host = url::Url::parse(&base_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned));
    if local_host
        .as_deref()
        .is_none_or(|host| matches!(host, "localhost" | "127.0.0.1" | "0.0.0.0" | "[::]" | "[::1]"))
    {
        add(
            "base_url_default",
            Severity::Warning,
            format!("base_url is not set to the public address: links and clone URLs point at {base_url}"),
            false,
        );
    }
    let dead: u64 = crate::jobs::job_counts(ctx, actor)
        .await?
        .iter()
        .filter(|c| c.state == crate::jobs::JobState::Dead)
        .map(|c| c.count)
        .sum();
    if dead > 0 {
        add(
            "dead_jobs",
            Severity::Warning,
            format!("{dead} background job(s) failed for good; see list_jobs"),
            false,
        );
    }
    if !crate::users::admin_exists(ctx, actor).await? {
        add(
            "no_administrator",
            Severity::Info,
            "the instance has no administrator yet".to_owned(),
            false,
        );
    }

    if repair && repaired_any {
        let mut uow = ctx.write(actor).await?;
        uow.audit(NewEntry::new(kinds::DOCTOR_REPAIRED));
        uow.commit().await?;
    }
    findings.sort_by(|a, b| b.severity.cmp(&a.severity).then(a.code.cmp(b.code)));
    Ok(Report {
        findings,
        repositories_checked: in_database.len() as u64,
    })
}
