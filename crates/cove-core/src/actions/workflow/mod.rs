//! Workflow files (E22.2): reading, trigger matching and planning into the jobs a runner receives.
//!
//! Workflows are GitHub Actions YAML as Gitea reads them, from `.gitea/workflows` or, when that directory
//! does not exist, `.github/workflows` ([`WORKFLOW_DIRS`]).
//!
//! | Part | What |
//! |---|---|
//! | [`node`] | the YAML as an ordered tree and its JSON text (JSON is YAML, so the payload needs no emitter) |
//! | [`expr`] | the expression language of `${{ }}` and `if:` |
//! | [`trigger`] | `on:` and the branch, tag and path filters of `push` and `pull_request` |
//! | [`plan`] | matrix expansion, `needs`, `runs-on`, `if`, concurrency, and the one-job workflow of each planned job |
//!
//! Planning is pure: it takes the text of a file and the event, and returns the jobs. Storing runs is
//! [`super::runs`].
//!
//! # What is not planned on the server
//!
//! A matrix that depends on the outputs of an earlier job (`matrix: ${{ fromJSON(needs.x.outputs.m) }}`),
//! reusable workflows (`uses:` at job level) and `workflow_call` are not expanded: the first stays one job
//! with its matrix as written, the second is left out and reported as a problem of the file.

pub mod cron;
pub mod expr;
pub mod node;
pub mod plan;
pub mod trigger;

pub use node::{Node, WorkflowError};
pub use plan::{Concurrency, Plan, PlanContext, PlannedJob, Workflow};

/// The directories workflows are read from, in order; only the first that exists is used.
pub const WORKFLOW_DIRS: [&str; 2] = [".gitea/workflows", ".github/workflows"];

/// Whether a file name in a workflow directory is a workflow (`.yml` or `.yaml`).
pub fn is_workflow_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".yml") || lower.ends_with(".yaml")
}
