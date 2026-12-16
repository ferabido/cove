//! Service budgets (E24.3, `docs/dev/budgets.md`): a test server with a reference repository imported into
//! it, and assertions of time, query count and result size against one table of limits.
//!
//! ```no_run
//! # async fn example() {
//! use cove_test::budget::BudgetHarness;
//!
//! let Some(h) = BudgetHarness::start().await else { return };
//! // `name` must exist in both profiles of `crates/cove-test/budgets.toml`.
//! let listed = h
//!     .check("repos.list", async {
//!         let page = cove_core::repos::list_repositories(
//!             h.server.services(),
//!             &h.actor(),
//!             Default::default(),
//!             cove_core::PageRequest::first(),
//!         )
//!         .await
//!         .unwrap();
//!         let bytes = cove_test::budget::json_size(&page);
//!         (page, bytes)
//!     })
//!     .await;
//! assert_eq!(listed.items.len(), 1);
//! # }
//! ```
//!
//! The limits live in `budgets.toml` next to this crate's manifest, one table per profile: `ci` (the medium
//! repository, generous limits) and `local` (the large repository, the real limits). The profile comes from
//! `COVE_TEST_BUDGET_PROFILE` (`ci`, the default, or `local`). Set `COVE_TEST_BUDGET_REPORT=<file>` to append every
//! measurement as one JSON line, which is how limits are calibrated.

use std::collections::BTreeMap;
use std::future::Future;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use cove_core::Actor;
use cove_core::repos::{self, CreateRepository, Repository, Visibility};
use cove_core::users::{self, CreateUser, UserRef};
use serde::Deserialize;

use crate::clients::GitClient;
use crate::reference::{self, RefSize, ReferenceRepo};
use crate::server::TestServer;

/// Environment variable selecting the profile.
pub const PROFILE_VAR: &str = "COVE_TEST_BUDGET_PROFILE";
/// Environment variable naming a file that receives one JSON line per measurement.
pub const REPORT_VAR: &str = "COVE_TEST_BUDGET_REPORT";

const TABLE: &str = include_str!("../budgets.toml");

/// Which limits apply and which reference repository is imported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    /// The medium repository, generous limits: runs in CI.
    Ci,
    /// The large repository, the real limits: runs on a workstation.
    Local,
}

impl Profile {
    /// From `COVE_TEST_BUDGET_PROFILE`; `ci` when unset. Panics on an unknown value.
    pub fn from_env() -> Profile {
        match std::env::var(PROFILE_VAR).as_deref() {
            Err(_) | Ok("") | Ok("ci") => Profile::Ci,
            Ok("local") => Profile::Local,
            Ok(other) => panic!("{PROFILE_VAR}={other}: expected `ci` or `local`"),
        }
    }

    /// `ci` or `local`.
    pub fn name(self) -> &'static str {
        match self {
            Profile::Ci => "ci",
            Profile::Local => "local",
        }
    }
}

/// The limits of one named budget. A limit that is absent is not checked.
#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    /// Wall-clock milliseconds.
    pub ms: Option<u64>,
    /// Queries the store ran meanwhile (all tasks of the server).
    pub queries: Option<u64>,
    /// Size of the result in bytes (what the check passes as the size).
    pub bytes: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileTable {
    repository: String,
    limits: BTreeMap<String, Limits>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    ci: ProfileTable,
    local: ProfileTable,
}

/// The table of limits of one profile.
#[derive(Debug)]
pub struct Budgets {
    profile: Profile,
    table: ProfileTable,
}

impl Budgets {
    /// Loads the table for `profile`.
    pub fn load(profile: Profile) -> Budgets {
        let file: File = toml::from_str(TABLE).expect("budgets.toml is valid");
        let table = match profile {
            Profile::Ci => file.ci,
            Profile::Local => file.local,
        };
        Budgets { profile, table }
    }

    /// The profile.
    pub fn profile(&self) -> Profile {
        self.profile
    }

    /// The reference repository this profile imports.
    pub fn size(&self) -> RefSize {
        RefSize::parse(&self.table.repository).expect("budgets.toml names a known repository size")
    }

    /// The limits of `name`; panics with the known names when there is none.
    pub fn limits(&self, name: &str) -> Limits {
        match self.table.limits.get(name) {
            Some(limits) => *limits,
            None => panic!(
                "no budget `{name}` in the {} profile of budgets.toml; known: {:?}",
                self.profile.name(),
                self.table.limits.keys().collect::<Vec<_>>()
            ),
        }
    }

    /// Every budget name of this profile.
    pub fn names(&self) -> Vec<&str> {
        self.table.limits.keys().map(String::as_str).collect()
    }
}

/// What a check measured.
#[derive(Clone, Copy, Debug)]
pub struct Measurement {
    /// Wall-clock time.
    pub elapsed: Duration,
    /// Queries run by the store meanwhile.
    pub queries: u64,
    /// Size of the result in bytes, as reported by the measured code.
    pub bytes: u64,
}

/// A test server with a reference repository imported as `alice/reference` (public), and the limits of the
/// selected profile.
pub struct BudgetHarness {
    /// The server.
    pub server: TestServer,
    /// The isolated git client.
    pub git: GitClient,
    /// The limits of the selected profile.
    pub budgets: Budgets,
    /// The prepared reference repository that was imported.
    pub reference: ReferenceRepo,
    /// The imported repository.
    pub repo: Repository,
    /// The owner's name (`alice`).
    pub owner: String,
}

impl BudgetHarness {
    /// Starts a server, prepares (or reuses) the reference repository of the profile and imports it as
    /// `alice/reference`. `None` when the `git` client is missing (a notice is printed, as for every client
    /// test; `COVE_TEST_REQUIRE_CLIENTS=1` makes it a failure).
    pub async fn start() -> Option<BudgetHarness> {
        Self::start_with(Profile::from_env()).await
    }

    /// [`start`](Self::start) with an explicit profile.
    pub async fn start_with(profile: Profile) -> Option<BudgetHarness> {
        let git = GitClient::find()?;
        let budgets = Budgets::load(profile);
        let reference = reference::ensure(&git, &reference::default_dir(), budgets.size());
        let server = TestServer::start().await;
        let ctx = server.services();
        users::create_user(
            ctx,
            &Actor::System,
            CreateUser {
                name: "alice".into(),
                email: "alice@example.org".into(),
                ..Default::default()
            },
        )
        .await
        .expect("create alice");
        let repo = repos::create_repository(
            ctx,
            &Actor::System,
            CreateRepository {
                owner: Some(UserRef::Name("alice".into())),
                name: "reference".into(),
                visibility: Visibility::Public,
                ..Default::default()
            },
        )
        .await
        .expect("create the repository");
        let dir = cove_git::repo_path(server.data_dir().join("repos"), repo.id.get());
        // Import the way tests populate repositories: a mirror push into the repository's directory.
        git.run(
            &reference.path,
            ["push", "-q", "--mirror", dir.to_str().expect("utf-8 path")],
        );
        Some(BudgetHarness {
            server,
            git,
            budgets,
            reference,
            repo,
            owner: "alice".into(),
        })
    }

    /// The repository's directory on the server.
    pub fn repo_dir(&self) -> PathBuf {
        cove_git::repo_path(self.server.data_dir().join("repos"), self.repo.id.get())
    }

    /// The HTTP clone URL of the repository.
    pub fn clone_url(&self) -> String {
        self.server.url(&format!("/{}/reference.git", self.owner))
    }

    /// The actor the checks run as: the owner.
    pub fn actor(&self) -> Actor {
        Actor::System
    }

    /// Runs `run`, asserts the budget `name` and returns the value. `run` returns its value and the size of
    /// the result in bytes ([`json_size`] for structured results, a length for raw ones, `0` when the budget
    /// has no size limit). Panics with the measurement when a limit is exceeded.
    #[track_caller]
    pub fn check<T, F>(&self, name: &str, run: F) -> impl Future<Output = T>
    where
        F: Future<Output = (T, u64)>,
    {
        let caller = std::panic::Location::caller();
        let limits = self.budgets.limits(name);
        let profile = self.budgets.profile();
        let name = name.to_owned();
        async move {
            let before = self.server.store().query_total();
            let started = Instant::now();
            let (value, bytes) = run.await;
            let elapsed = started.elapsed();
            let queries = self.server.store().query_total() - before;
            let measured = Measurement {
                elapsed,
                queries,
                bytes,
            };
            report(profile, &name, &limits, &measured);
            let ms = elapsed.as_millis() as u64;
            let over = |what: &str, got: u64, max: Option<u64>| {
                if let Some(max) = max {
                    assert!(
                        got <= max,
                        "budget `{name}` ({}) exceeded at {caller}: {what} {got} > {max} \
                         (measured {ms} ms, {queries} queries, {bytes} bytes)",
                        profile.name()
                    );
                }
            };
            over("time in ms", ms, limits.ms);
            over("queries", queries, limits.queries);
            over("result bytes", bytes, limits.bytes);
            value
        }
    }
}

#[allow(
    clippy::print_stdout,
    reason = "the measurement is the output of a budget test"
)]
fn report(profile: Profile, name: &str, limits: &Limits, m: &Measurement) {
    let line = format!(
        "{{\"profile\":\"{}\",\"name\":\"{name}\",\"ms\":{},\"queries\":{},\"bytes\":{},\
         \"limit_ms\":{},\"limit_queries\":{},\"limit_bytes\":{}}}",
        profile.name(),
        m.elapsed.as_millis(),
        m.queries,
        m.bytes,
        opt(limits.ms),
        opt(limits.queries),
        opt(limits.bytes),
    );
    println!("budget {line}");
    if let Some(file) = std::env::var_os(REPORT_VAR)
        && let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(file)
    {
        let _ = writeln!(f, "{line}");
    }
}

fn opt(v: Option<u64>) -> String {
    v.map_or("null".into(), |v| v.to_string())
}

/// The size in bytes of `value` serialized as JSON: the result size of a structured service result.
pub fn json_size<T: serde::Serialize>(value: &T) -> u64 {
    serde_json::to_vec(value).map_or(0, |v| v.len() as u64)
}

/// The total size in bytes of the files below `dir` (a clone's pack size, a work tree).
pub fn dir_size(dir: &Path) -> u64 {
    let mut total = 0;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        total += if meta.is_dir() {
            dir_size(&entry.path())
        } else {
            meta.len()
        };
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_profiles_hold_the_same_budgets() {
        let ci = Budgets::load(Profile::Ci);
        let local = Budgets::load(Profile::Local);
        assert_eq!(ci.names(), local.names());
        assert_eq!(ci.size(), RefSize::Medium);
        assert_eq!(local.size(), RefSize::Large);
    }
}
