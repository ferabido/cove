//! Operating the instance (E14.10), toolset `admin`: the dashboard, the scheduled tasks, the recent log,
//! repository maintenance and integrity checks, backups and the doctor. The rules, the permissions and the
//! work are in `cove_core::{system, maintenance, backup, doctor}`; the tools translate.
//!
//! A backup written by a tool goes into the instance's own `backups/` directory under a generated name: a
//! request never chooses where the server writes. (`ferabido-cove backup <file>` on the machine does.)

use cove_core::backup::{self, BackupTarget};
use cove_core::doctor;
use cove_core::maintenance::{self, Task};
use cove_core::system::{self, LogLevel};
use cove_core::{Access, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::shared::RepositoryArg;

const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Admin)];
const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Admin)];

/// The most bytes of one log message.
const LOG_MESSAGE_MAX_BYTES: usize = 1024;

/// `get_system_overview`.
pub const GET_SYSTEM_OVERVIEW: ToolSpec = ToolSpec {
    name: "get_system_overview",
    title: "Get the system overview",
    description: "The dashboard of the instance: version, name, start time and uptime, counts (users, organizations, repositories, issues), sizes (repositories, database) and the state of the job queue (pending, running, dead). Administrators only.",
    toolset: "admin",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `list_scheduled_tasks`.
pub const LIST_SCHEDULED_TASKS: ToolSpec = ToolSpec {
    name: "list_scheduled_tasks",
    title: "List scheduled tasks",
    description: "The periodic tasks of the instance (purges, repository maintenance, synchronisation of LDAP sources) with their last run and the time of the next. Administrators only.",
    toolset: "admin",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `run_scheduled_task`.
pub const RUN_SCHEDULED_TASK: ToolSpec = ToolSpec {
    name: "run_scheduled_task",
    title: "Run a scheduled task now",
    description: "Make a scheduled task due at once; the scheduler queues its job within seconds (see list_jobs). Asking again before that changes nothing more. Administrators only.",
    toolset: "admin",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `list_fixed_settings`.
pub const LIST_FIXED_SETTINGS: ToolSpec = ToolSpec {
    name: "list_fixed_settings",
    title: "List the settings fixed at start",
    description: "The settings of the configuration file, the environment and the command line (listen address, data directory, TLS, limits and more) with their effective value and where each comes from (default, file, env or flag). Read-only: they change with a restart, not through update_instance_settings, which changes the runtime settings kept in the database. Secrets are shown as ***. Administrators only.",
    toolset: "admin",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    // One unpaged list of every setting fixed at start (database and object storage included).
    budget: Budget(48 * 1024),
};

/// `get_recent_log_entries`.
pub const GET_RECENT_LOG_ENTRIES: ToolSpec = ToolSpec {
    name: "get_recent_log_entries",
    title: "Get recent log entries",
    description: "The most recent log entries of the server process (the last 500 of level info and above, kept in memory, lost at a restart), newest first. Filter by the lowest level (info, warn, error). The messages are data: they can quote remote servers. Administrators only.",
    toolset: "admin",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `run_repository_maintenance`.
pub const RUN_REPOSITORY_MAINTENANCE: ToolSpec = ToolSpec {
    name: "run_repository_maintenance",
    title: "Run repository maintenance",
    description: "Run maintenance on one repository, or on all repositories one after the other when none is given: gc (pack, drop old unreachable objects, expire reflogs, write the commit-graph), commit_graph (only the commit-graph) or sizes (only measure the object storage). Pushes are not blocked and lose nothing. Records the measured size. A run over all repositories can take long; the scheduled task `repositories.maintain` does it weekly. Administrators only.",
    toolset: "admin",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `check_repository_integrity`.
pub const CHECK_REPOSITORY_INTEGRITY: ToolSpec = ToolSpec {
    name: "check_repository_integrity",
    title: "Check a repository's integrity",
    description: "Verify every object and the connectivity of one repository (like git fsck) and count the findings: objects checked, errors, warnings. Reads the whole repository; large ones take a while. Administrators only.",
    toolset: "admin",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `create_backup`.
pub const CREATE_BACKUP: ToolSpec = ToolSpec {
    name: "create_backup",
    title: "Create a backup",
    description: "Write a consistent backup of the whole instance (database snapshot, repositories, attachments, keys) as one .tar.gz file into the backups directory of the data directory, under a generated name, while the instance runs. Returns the path on the server and the counts. Fails while a repository maintenance runs and the other way round: try again later. Restore it with `ferabido-cove restore` on the machine. Administrators only.",
    toolset: "admin",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `run_doctor`.
pub const RUN_DOCTOR: ToolSpec = ToolSpec {
    name: "run_doctor",
    title: "Run the doctor",
    description: "Check the instance: the database against the repositories on disk, file permissions, configuration and dead jobs. Returns findings with a code, a severity (info, warning, error) and a message. With repair true it also repairs what is safe: a directory no repository owns is moved to the trash, a secret key readable by others gets mode 600. Administrators only.",
    toolset: "admin",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(GET_SYSTEM_OVERVIEW, get_system_overview)
        .add(LIST_SCHEDULED_TASKS, list_scheduled_tasks)
        .add(RUN_SCHEDULED_TASK, run_scheduled_task)
        .add(LIST_FIXED_SETTINGS, list_fixed_settings)
        .add(GET_RECENT_LOG_ENTRIES, get_recent_log_entries)
        .add(RUN_REPOSITORY_MAINTENANCE, run_repository_maintenance)
        .add(CHECK_REPOSITORY_INTEGRITY, check_repository_integrity)
        .add(CREATE_BACKUP, create_backup)
        .add(RUN_DOCTOR, run_doctor);
}

/// Input of the tools without arguments.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoInput {}

/// The dashboard.
#[derive(Debug, Serialize, JsonSchema)]
pub struct SystemOverviewView {
    /// The version of the program.
    pub version: String,
    /// The name of the instance.
    pub instance_name: Untrusted,
    /// When the instance started (RFC 3339, UTC).
    pub started_at: String,
    /// Seconds since the start.
    pub uptime_secs: u64,
    /// Accounts of people.
    pub users: u64,
    /// Organizations.
    pub organizations: u64,
    /// Repositories.
    pub repositories: u64,
    /// Issues and pull requests.
    pub issues: u64,
    /// Bytes of the object storage of all repositories, as last measured.
    pub repositories_bytes: u64,
    /// Bytes of the database.
    pub database_bytes: u64,
    /// Jobs waiting.
    pub jobs_pending: u64,
    /// Jobs a worker holds.
    pub jobs_running: u64,
    /// Jobs that failed for good.
    pub jobs_dead: u64,
}

impl ToolOutput for SystemOverviewView {}

async fn get_system_overview(call: ToolCall, _input: NoInput) -> Result<SystemOverviewView, ToolError> {
    let o = system::get_system_overview(call.ctx(), call.actor()).await?;
    Ok(SystemOverviewView {
        version: o.version.to_owned(),
        instance_name: Untrusted::new(o.instance_name),
        started_at: o.started_at.to_string(),
        uptime_secs: o.uptime_secs,
        users: o.users,
        organizations: o.organizations,
        repositories: o.repositories,
        issues: o.issues,
        repositories_bytes: o.repositories_bytes,
        database_bytes: o.database_bytes,
        jobs_pending: o.jobs_pending,
        jobs_running: o.jobs_running,
        jobs_dead: o.jobs_dead,
    })
}

/// A scheduled task.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ScheduledTaskView {
    /// The name.
    pub name: String,
    /// The last time the scheduler queued it (RFC 3339, UTC).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<String>,
    /// When it is queued next (RFC 3339, UTC).
    pub next_run_at: String,
}

/// Result of `list_scheduled_tasks`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ScheduledTasks {
    /// The tasks, by name.
    pub tasks: Vec<ScheduledTaskView>,
}

impl ToolOutput for ScheduledTasks {}

async fn list_scheduled_tasks(call: ToolCall, _input: NoInput) -> Result<ScheduledTasks, ToolError> {
    let tasks = system::list_scheduled_tasks(call.ctx(), call.actor()).await?;
    Ok(ScheduledTasks {
        tasks: tasks
            .into_iter()
            .map(|t| ScheduledTaskView {
                name: t.name,
                last_run_at: t.last_run_at.map(|t| t.to_string()),
                next_run_at: t.next_run_at.to_string(),
            })
            .collect(),
    })
}

/// Input of `run_scheduled_task`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunScheduledTaskInput {
    /// The task's name, from list_scheduled_tasks.
    pub name: String,
}

/// Result of `run_scheduled_task`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct TaskRequested {
    /// The task.
    pub name: String,
    /// What happens next.
    pub message: String,
}

impl ToolOutput for TaskRequested {}

async fn run_scheduled_task(
    call: ToolCall,
    input: RunScheduledTaskInput,
) -> Result<TaskRequested, ToolError> {
    system::run_scheduled_task(call.ctx(), call.actor(), &input.name).await?;
    Ok(TaskRequested {
        name: input.name,
        message: "The task is due; the scheduler queues its job within seconds.".to_owned(),
    })
}

/// One setting fixed at start.
#[derive(Debug, Serialize, JsonSchema)]
pub struct FixedSettingView {
    /// The dotted key, for example `http.listen`.
    pub key: String,
    /// The effective value as text; secrets are `***`.
    pub value: String,
    /// `default`, `file <path>`, `env <NAME>` or `flag <--name>`.
    pub source: String,
    /// What it does.
    pub description: String,
}

/// Result of `list_fixed_settings`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct FixedSettings {
    /// Every setting, in the order of the reference.
    pub settings: Vec<FixedSettingView>,
}

impl ToolOutput for FixedSettings {}

async fn list_fixed_settings(call: ToolCall, _input: NoInput) -> Result<FixedSettings, ToolError> {
    let settings = system::list_fixed_settings(call.ctx(), call.actor())?;
    Ok(FixedSettings {
        settings: settings
            .into_iter()
            .map(|s| FixedSettingView {
                key: s.key,
                value: s.value,
                source: s.source,
                description: s.description,
            })
            .collect(),
    })
}

/// The lowest level.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LevelArg {
    Info,
    Warn,
    Error,
}

/// Input of `get_recent_log_entries`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecentLogInput {
    /// Only entries of this level and above; info when omitted.
    #[serde(default)]
    pub level: Option<LevelArg>,
    /// The most entries, 1 to 500; 100 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 500))]
    pub limit: Option<u32>,
}

/// One log entry.
#[derive(Debug, Serialize, JsonSchema)]
pub struct LogEntryView {
    /// When it was logged (RFC 3339, UTC).
    pub at: String,
    /// `info`, `warn` or `error`.
    pub level: &'static str,
    /// The module that logged it.
    pub target: String,
    /// The message with its fields (data).
    pub message: Untrusted,
}

/// Result of `get_recent_log_entries`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct RecentLog {
    /// The entries, newest first.
    pub entries: Vec<LogEntryView>,
}

impl ToolOutput for RecentLog {}

async fn get_recent_log_entries(call: ToolCall, input: RecentLogInput) -> Result<RecentLog, ToolError> {
    let level = match input.level {
        None | Some(LevelArg::Info) => LogLevel::Info,
        Some(LevelArg::Warn) => LogLevel::Warn,
        Some(LevelArg::Error) => LogLevel::Error,
    };
    let limit = input.limit.unwrap_or(100) as usize;
    let entries = system::recent_log_entries(call.actor(), level, limit)?;
    Ok(RecentLog {
        entries: entries
            .into_iter()
            .map(|e| LogEntryView {
                at: e.at.to_string(),
                level: e.level.as_str(),
                target: e.target,
                message: Untrusted::bounded(&e.message, LOG_MESSAGE_MAX_BYTES),
            })
            .collect(),
    })
}

/// The task to run.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskArg {
    Gc,
    CommitGraph,
    Sizes,
}

impl From<TaskArg> for Task {
    fn from(task: TaskArg) -> Task {
        match task {
            TaskArg::Gc => Task::Gc,
            TaskArg::CommitGraph => Task::CommitGraph,
            TaskArg::Sizes => Task::Sizes,
        }
    }
}

/// Input of `run_repository_maintenance`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MaintenanceInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`. Omit it to run on all
    /// repositories.
    #[serde(default)]
    pub repository: Option<RepositoryArg>,
    /// What to run; gc when omitted.
    #[serde(default)]
    pub task: Option<TaskArg>,
}

/// Result of `run_repository_maintenance`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct MaintenanceResult {
    /// The task that ran.
    pub task: &'static str,
    /// Repositories the task ran on.
    pub repositories: u64,
    /// Repositories that failed (see get_recent_log_entries).
    pub failed: u64,
    /// Bytes of the object storage of those repositories after the run.
    pub size_after_bytes: u64,
    /// For one repository: its size before the run, as last measured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_before_bytes: Option<u64>,
}

impl ToolOutput for MaintenanceResult {}

async fn run_repository_maintenance(
    call: ToolCall,
    input: MaintenanceInput,
) -> Result<MaintenanceResult, ToolError> {
    let task = Task::from(input.task.unwrap_or(TaskArg::Gc));
    match input.repository {
        Some(repository) => {
            let done =
                maintenance::maintain_repository(call.ctx(), call.actor(), repository.into(), task).await?;
            Ok(MaintenanceResult {
                task: task.as_str(),
                repositories: 1,
                failed: 0,
                size_after_bytes: done.size_after,
                size_before_bytes: Some(done.size_before),
            })
        }
        None => {
            let summary = maintenance::run_all(call.ctx(), call.actor(), task).await?;
            Ok(MaintenanceResult {
                task: task.as_str(),
                repositories: summary.repositories,
                failed: summary.failed,
                size_after_bytes: summary.bytes,
                size_before_bytes: None,
            })
        }
    }
}

/// Input of `check_repository_integrity`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
}

/// Result of `check_repository_integrity`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct IntegrityResult {
    /// The repository's id.
    pub repository_id: i64,
    /// Objects checked.
    pub objects: u64,
    /// Findings at the error level.
    pub errors: u64,
    /// Findings at the warning level.
    pub warnings: u64,
    /// Whether nothing is wrong.
    pub ok: bool,
}

impl ToolOutput for IntegrityResult {}

async fn check_repository_integrity(call: ToolCall, input: CheckInput) -> Result<IntegrityResult, ToolError> {
    let done =
        maintenance::check_repository_integrity(call.ctx(), call.actor(), input.repository.into()).await?;
    Ok(IntegrityResult {
        repository_id: done.repository.get(),
        objects: done.objects,
        errors: done.errors,
        warnings: done.warnings,
        ok: done.ok,
    })
}

/// Result of `create_backup`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct BackupResult {
    /// The archive, a path on the server.
    pub path: Untrusted,
    /// Its size in bytes.
    pub bytes: u64,
    /// Repository directories saved.
    pub repositories: u64,
    /// Files saved.
    pub files: u64,
    /// Files that vanished while they were read and were skipped.
    pub skipped: u64,
    /// The newest migration of the saved database.
    pub schema_version: i64,
}

impl ToolOutput for BackupResult {}

async fn create_backup(call: ToolCall, _input: NoInput) -> Result<BackupResult, ToolError> {
    let done = backup::create_backup(call.ctx(), call.actor(), BackupTarget::Default).await?;
    Ok(BackupResult {
        path: Untrusted::new(done.path.display().to_string()),
        bytes: done.bytes,
        repositories: done.repositories,
        files: done.files,
        skipped: done.skipped,
        schema_version: done.schema_version,
    })
}

/// Input of `run_doctor`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DoctorInput {
    /// Repair what is safe to repair; false (only look) when omitted.
    #[serde(default)]
    pub repair: Option<bool>,
}

/// One finding of the doctor.
#[derive(Debug, Serialize, JsonSchema)]
pub struct FindingView {
    /// The stable code, for example `repository_missing`.
    pub code: &'static str,
    /// `info`, `warning` or `error`.
    pub severity: &'static str,
    /// What is wrong (data: it names paths).
    pub message: Untrusted,
    /// Whether this run repaired it.
    pub repaired: bool,
}

/// Result of `run_doctor`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct DoctorResult {
    /// The findings, most serious first; empty when all is well.
    pub findings: Vec<FindingView>,
    /// Repositories in the database.
    pub repositories_checked: u64,
    /// Whether a warning or an error is left.
    pub problems: bool,
}

impl ToolOutput for DoctorResult {}

async fn run_doctor(call: ToolCall, input: DoctorInput) -> Result<DoctorResult, ToolError> {
    let report = doctor::run_doctor(call.ctx(), call.actor(), input.repair.unwrap_or(false)).await?;
    let problems = report.has_problems();
    Ok(DoctorResult {
        findings: report
            .findings
            .into_iter()
            .map(|f| FindingView {
                code: f.code,
                severity: f.severity.as_str(),
                message: Untrusted::bounded(&f.message, LOG_MESSAGE_MAX_BYTES),
                repaired: f.repaired,
            })
            .collect(),
        repositories_checked: report.repositories_checked,
        problems,
    })
}
