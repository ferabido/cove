//! Language statistics (E07.19): which languages the default branch of a repository is written in.
//! Developer documentation: `docs/dev/code.md`, section "Language statistics".
//!
//! A job ([`JOB`]) walks the tree of the tip of the default branch (`cove_git::code::scan_files`), detects the
//! language of every file by its name (`table.rs`), honours the `linguist-*` attributes of the commit's own
//! `.gitattributes` files and stores the result as JSON in the repository's row, so the repository summary
//! ([`Repository::languages`](crate::repos::Repository::languages), and with it MCP `get_repository`) reads it
//! with the row and costs no query. The job is queued by a subscriber of the event bus ([`LanguageTracker`])
//! after pushes to the default branch and after a repository was updated (which includes a changed
//! default branch).
//!
//! | Attribute | Effect |
//! |---|---|
//! | `linguist-vendored` | the file does not count (default: files below `node_modules`, `vendor`, `third_party`, ...) |
//! | `linguist-generated` | the file does not count (default: lock files, `*.min.js`, `*.pb.go`, ...) |
//! | `linguist-documentation` | the file does not count (default: files below `docs`, `examples`, ...) |
//! | `linguist-language=<name>` | the file counts as that language, whatever its name says |
//! | `linguist-detectable` | `true`: data and prose languages count too; `false`: the file does not count |
//!
//! `=false` and `-attribute` switch a default off. Only programming and markup languages count unless
//! `linguist-language` or `linguist-detectable` says otherwise. Bytes are the sizes of the blobs.

mod table;

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use cove_git::code::{LinguistAttributes, ScanFiles, ScannedFile};
use cove_store::ids::RepoId;
use cove_store::jobs::NewJob;
use serde::{Deserialize, Serialize};

use crate::actor::Actor;
use crate::ctx::{Ctx, WeakCtx};
use crate::deadline::library_deadline;
use crate::error::Error;
use crate::events::{Envelope, Event, EventBusBuilder};
use crate::repos::RepoRef;

use table::Kind;

/// The name of the job that computes the statistics; register [`run_job`] under it.
pub const JOB: &str = "languages.compute";

/// The walk looks at this many tree entries at most (the result says when it stopped).
pub const MAX_ENTRIES: usize = 500_000;
/// The longest the job may take for one repository.
const SCAN_TIMEOUT: Duration = Duration::from_secs(120);
/// At most this many languages are stored (the largest).
const MAX_LANGUAGES: usize = 30;

/// One language in the statistics.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanguageShare {
    /// The language's name (`Rust`, `C++`).
    pub name: String,
    /// The share's colour as `rrggbb` (grey when the language is not in the table).
    pub color: String,
    /// The size of its files in bytes.
    pub bytes: u64,
    /// How many files.
    pub files: u64,
}

/// The statistics of a repository as stored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanguageStats {
    /// The commit they were computed for.
    pub commit: String,
    /// The branch that was the default then.
    pub branch: String,
    /// When they were computed, Unix milliseconds.
    pub computed_at: i64,
    /// The walk stopped at [`MAX_ENTRIES`]: the shares are of what it saw.
    pub truncated: bool,
    /// The languages, largest first (at most 30).
    pub languages: Vec<LanguageShare>,
}

impl LanguageStats {
    /// The sum of the bytes of the languages shown.
    pub fn total_bytes(&self) -> u64 {
        self.languages.iter().map(|l| l.bytes).sum()
    }

    /// The share of `bytes` in the total, in percent with one decimal.
    pub fn percent(&self, bytes: u64) -> f64 {
        let total = self.total_bytes();
        if total == 0 {
            return 0.0;
        }
        ((bytes as f64 / total as f64) * 1000.0).round() / 10.0
    }
}

/// The statistics in a repository's row (`None`: not computed, or unreadable).
pub(crate) fn parse(stored: &str) -> Option<LanguageStats> {
    if stored.is_empty() {
        return None;
    }
    serde_json::from_str(stored).ok()
}

const OTHER_COLOR: &str = "ededed";

fn flag(attribute: Option<bool>, default: bool) -> bool {
    attribute.unwrap_or(default)
}

/// The language a file counts as, or `None` when it does not count.
fn classify(file: &ScannedFile) -> Option<(String, String)> {
    if file.size == 0 {
        return None;
    }
    let attrs: &LinguistAttributes = &file.attributes;
    let path = file.path.as_str();
    if flag(attrs.vendored, table::default_vendored(path))
        || flag(attrs.generated, table::default_generated(path))
        || flag(attrs.documentation, table::default_documentation(path))
        || attrs.detectable == Some(false)
    {
        return None;
    }
    if let Some(name) = &attrs.language {
        return Some(match table::by_name(name) {
            Some(language) => (language.name.to_owned(), language.color.to_owned()),
            None => (name.clone(), OTHER_COLOR.to_owned()),
        });
    }
    let language = table::detect(path)?;
    match language.kind {
        Kind::Programming | Kind::Markup => {}
        Kind::Data | Kind::Prose if attrs.detectable == Some(true) => {}
        Kind::Data | Kind::Prose => return None,
    }
    Some((language.name.to_owned(), language.color.to_owned()))
}

/// The shares of a set of files: largest first, ties by name, at most [`MAX_LANGUAGES`].
pub(crate) fn summarize(files: &[ScannedFile]) -> Vec<LanguageShare> {
    let mut shares: Vec<LanguageShare> = Vec::new();
    for file in files {
        let Some((name, color)) = classify(file) else {
            continue;
        };
        match shares.iter_mut().find(|s| s.name == name) {
            Some(share) => {
                share.bytes += file.size;
                share.files += 1;
            }
            None => shares.push(LanguageShare {
                name,
                color,
                bytes: file.size,
                files: 1,
            }),
        }
    }
    shares.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
    shares.truncate(MAX_LANGUAGES);
    shares
}

// ---------------------------------------------------------------------------------------------------
// Computing and storing

/// What [`compute`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Computed {
    /// The repository is gone.
    Gone,
    /// The stored statistics are for the current tip already.
    Current,
    /// New statistics were stored.
    Stored,
    /// There is nothing to count (no default branch yet); stored statistics were removed.
    Cleared,
}

/// Computes and stores the statistics of the default branch of repository `id`. **Internal**: no actor, no
/// permission check; the job calls it.
///
/// A push that arrives while the walk runs finds the job queued or running and does not queue another one,
/// so after storing the result the tip is looked at again and, if it moved, the walk is repeated (at most
/// three times in a row).
///
/// Errors: `DeadlineExceeded` when the walk took longer than the budget; `Internal`.
pub async fn compute(ctx: &Ctx, id: RepoId) -> Result<Computed, Error> {
    let mut outcome = Computed::Current;
    for _ in 0..3 {
        let Some(row) = cove_store::repos::get(ctx.store().reader(), id).await? else {
            return Ok(Computed::Gone);
        };
        let spec = format!("refs/heads/{}", row.default_branch);
        let tip = match ctx
            .repos()
            .resolve_revision(id.get(), &spec, library_deadline(Duration::from_secs(10)))
            .await
        {
            Ok(rev) => rev,
            Err(cove_git::GitError::RevisionNotFound | cove_git::GitError::NotFound) => {
                if row.languages.is_empty() {
                    return Ok(if outcome == Computed::Current {
                        Computed::Cleared
                    } else {
                        outcome
                    });
                }
                store(ctx, id, "").await?;
                return Ok(Computed::Cleared);
            }
            Err(error) => return Err(git_failed(id, &error)),
        };
        let commit = tip.commit.to_hex();
        if parse(&row.languages)
            .is_some_and(|stats| stats.commit == commit && stats.branch == row.default_branch)
        {
            return Ok(outcome);
        }
        let scan = ctx
            .repos()
            .scan_files(
                id.get(),
                ScanFiles {
                    rev: commit.clone(),
                    max_entries: MAX_ENTRIES,
                },
                library_deadline(SCAN_TIMEOUT),
            )
            .await
            .map_err(|e| git_failed(id, &e))?;
        let stats = LanguageStats {
            commit,
            branch: row.default_branch.clone(),
            computed_at: ctx.now().as_unix_millis(),
            truncated: scan.truncated,
            languages: summarize(&scan.files),
        };
        let json = serde_json::to_string(&stats).map_err(|_| Error::Internal)?;
        store(ctx, id, &json).await?;
        outcome = Computed::Stored;
    }
    Ok(outcome)
}

async fn store(ctx: &Ctx, id: RepoId, json: &str) -> Result<(), Error> {
    let mut uow = ctx.write(&Actor::System).await?;
    cove_store::repos::set_languages(uow.tx(), id, json).await?;
    uow.commit().await?;
    Ok(())
}

fn git_failed(id: RepoId, error: &cove_git::GitError) -> Error {
    if matches!(error, cove_git::GitError::DeadlineExceeded) {
        tracing::warn!(repo = %id, "the language statistics ran out of time");
        return Error::DeadlineExceeded;
    }
    tracing::error!(repo = %id, error = %error, "cannot compute the language statistics");
    Error::Internal
}

/// The payload of the job [`JOB`].
#[derive(Serialize, Deserialize)]
struct Payload {
    repo: i64,
}

/// Queues the job for a repository (not twice while one is pending or running).
pub async fn queue(ctx: &Ctx, id: RepoId) -> Result<(), Error> {
    let job = NewJob::new(JOB)
        .payload(&Payload { repo: id.get() })
        .map_err(|_| Error::Internal)?
        .unique(format!("{JOB}:{}", id.get()))
        .max_attempts(3);
    crate::jobs::enqueue(ctx, &Actor::System, &job).await?;
    Ok(())
}

/// Why [`run_job`] failed: whether trying again can help.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobFailure {
    /// A later attempt may succeed.
    pub retryable: bool,
    /// What went wrong, for the job's `last_error`.
    pub message: String,
}

/// The handler of the job [`JOB`]; `payload` is the job's JSON text. A repository that is gone is success.
pub async fn run_job(ctx: &Ctx, payload: &str) -> Result<(), JobFailure> {
    let Payload { repo } = serde_json::from_str(payload).map_err(|e| JobFailure {
        retryable: false,
        message: format!("invalid payload: {e}"),
    })?;
    match compute(ctx, RepoId::new(repo)).await {
        Ok(_) => Ok(()),
        Err(e) => Err(JobFailure {
            retryable: matches!(e, Error::DeadlineExceeded | Error::Internal),
            message: e.to_string(),
        }),
    }
}

/// The statistics of a repository the actor may read: `None` until the job has run.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (the access rules of the repository).
pub async fn get_languages(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<Option<LanguageStats>, Error> {
    let repo = crate::repos::get_repository(ctx, actor, repo).await?;
    Ok(repo.languages)
}

// ---------------------------------------------------------------------------------------------------
// The subscriber

#[derive(Default)]
struct Inner {
    ctx: OnceLock<WeakCtx>,
}

/// The event subscriber that queues the job: made before the context (the bus is part of it), registered
/// with [`subscribe`](Self::subscribe) and bound to the context with [`bind`](Self::bind) once that exists.
/// Cheap to clone.
#[derive(Clone, Default)]
pub struct LanguageTracker {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for LanguageTracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LanguageTracker")
            .field("bound", &self.inner.ctx.get().is_some())
            .finish()
    }
}

impl LanguageTracker {
    /// A tracker that is not bound yet; until [`bind`](Self::bind) it ignores events.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers the task subscriber `languages`: a push that changed the default branch (or set it) and
    /// every update of a repository queue the job.
    pub fn subscribe(&self, builder: EventBusBuilder) -> EventBusBuilder {
        let tracker = self.clone();
        builder.task("languages", move |envelope| {
            let tracker = tracker.clone();
            async move { tracker.handle(&envelope).await }
        })
    }

    /// Tells the tracker which context to work on (it holds it weakly).
    pub fn bind(&self, ctx: &Ctx) {
        let _ = self.inner.ctx.set(ctx.downgrade());
    }

    async fn handle(&self, envelope: &Envelope) -> crate::events::SubscriberResult {
        let Some(ctx) = self.inner.ctx.get().and_then(WeakCtx::upgrade) else {
            return Ok(());
        };
        let id = match &envelope.event {
            Event::RepositoryPushed(pushed) => {
                if pushed.default_branch.is_none() {
                    let Some(row) = cove_store::repos::get(ctx.store().reader(), pushed.repository).await?
                    else {
                        return Ok(());
                    };
                    let tip = format!("refs/heads/{}", row.default_branch);
                    if !pushed.refs.iter().any(|r| r.name == tip) {
                        return Ok(());
                    }
                }
                pushed.repository
            }
            Event::RepositoryUpdated(updated) => updated.repository,
            _ => return Ok(()),
        };
        queue(&ctx, id).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, size: u64, attributes: LinguistAttributes) -> ScannedFile {
        ScannedFile {
            path: path.to_owned(),
            size,
            attributes,
        }
    }

    fn plain(path: &str, size: u64) -> ScannedFile {
        file(path, size, LinguistAttributes::default())
    }

    #[test]
    fn languages_are_found_by_extension_and_file_name() {
        let shares = summarize(&[
            plain("src/main.rs", 300),
            plain("src/lib.rs", 100),
            plain("web/app.TS", 50),
            plain("Makefile", 20),
            plain("build/Dockerfile", 10),
            plain("x/y/.bashrc", 5),
        ]);
        let names: Vec<_> = shares
            .iter()
            .map(|s| (s.name.as_str(), s.bytes, s.files))
            .collect();
        assert_eq!(
            names,
            [
                ("Rust", 400, 2),
                ("TypeScript", 50, 1),
                ("Makefile", 20, 1),
                ("Dockerfile", 10, 1),
                ("Shell", 5, 1)
            ]
        );
    }

    #[test]
    fn data_prose_unknown_and_empty_files_do_not_count() {
        let shares = summarize(&[
            plain("README.md", 100),
            plain("data.json", 100),
            plain("notes.txt", 100),
            plain("blob.xyz", 100),
            plain("empty.rs", 0),
            plain("noext", 100),
            plain(".rs", 100),
            plain("a.rs", 7),
        ]);
        assert_eq!(shares.len(), 1);
        assert_eq!(shares[0].name, "Rust");
    }

    #[test]
    fn vendored_generated_and_documentation_files_do_not_count_by_default() {
        let shares = summarize(&[
            plain("src/a.js", 10),
            plain("node_modules/x/index.js", 1000),
            plain("vendor/lib.c", 1000),
            plain("static/app.min.js", 1000),
            plain("proto/api.pb.go", 1000),
            plain("docs/example.py", 1000),
            plain("examples/demo.rs", 1000),
            plain("package-lock.json", 1000),
        ]);
        assert_eq!(shares.len(), 1);
        assert_eq!((shares[0].name.as_str(), shares[0].bytes), ("JavaScript", 10));
    }

    #[test]
    fn attributes_override_the_defaults() {
        let vendored = LinguistAttributes {
            vendored: Some(true),
            ..Default::default()
        };
        let not_vendored = LinguistAttributes {
            vendored: Some(false),
            ..Default::default()
        };
        let generated = LinguistAttributes {
            generated: Some(true),
            ..Default::default()
        };
        let documentation = LinguistAttributes {
            documentation: Some(true),
            ..Default::default()
        };
        let language = LinguistAttributes {
            language: Some("c".into()),
            ..Default::default()
        };
        let unknown_language = LinguistAttributes {
            language: Some("Brainfuck".into()),
            ..Default::default()
        };
        let detectable = LinguistAttributes {
            detectable: Some(true),
            ..Default::default()
        };
        let not_detectable = LinguistAttributes {
            detectable: Some(false),
            ..Default::default()
        };
        let shares = summarize(&[
            file("lib/own.rs", 10, vendored),
            file("vendor/kept.rs", 20, not_vendored),
            file("gen.rs", 30, generated),
            file("src/doc.rs", 40, documentation),
            file("table.inc", 50, language),
            file("x.bf", 60, unknown_language),
            file("config.json", 70, detectable),
            file("hidden.rs", 80, not_detectable),
        ]);
        let result: Vec<_> = shares.iter().map(|s| (s.name.as_str(), s.bytes)).collect();
        assert_eq!(result, [("JSON", 70), ("Brainfuck", 60), ("C", 50), ("Rust", 20)]);
    }

    #[test]
    fn stored_statistics_round_trip_and_garbage_is_ignored() {
        assert_eq!(parse(""), None);
        assert_eq!(parse("{nonsense"), None);
        let stats = LanguageStats {
            commit: "abc".into(),
            branch: "main".into(),
            computed_at: 5,
            truncated: false,
            languages: summarize(&[plain("a.rs", 3)]),
        };
        assert_eq!(parse(&serde_json::to_string(&stats).unwrap()), Some(stats));
    }
}
