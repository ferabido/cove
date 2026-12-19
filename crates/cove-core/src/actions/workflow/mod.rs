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
//! reusable workflows from other repositories (`uses: owner/repo/.gitea/workflows/x.yml@ref`) are not
//! expanded: the first stays one job with its matrix as written, the second is a problem of the file.
//!
//! # Reusable workflows
//!
//! Gitea 1.24 does not plan a job with `uses:` at all (later versions of Gitea expand a local call on the
//! server, which is what is done here). A job `build` with `uses: ./.gitea/workflows/x.yml` becomes the jobs
//! of `x.yml` (which must have `on: workflow_call`), keyed `build/<job>` and named `build / <job>`. The
//! inputs are the declared defaults overridden by `with:`; `inputs.NAME` in the called jobs is replaced by
//! its value when planning, because the runner knows no inputs of a call. The called jobs with no `needs` get
//! those of the caller, a job that needs `build` waits for all of them, and `if:` of the caller applies to
//! all. Not supported (the file is a problem with the reason, never dropped silently): other repositories,
//! `strategy` on the caller, calls nested deeper than four levels or in a cycle. Not carried: `outputs` of
//! the call, and `needs.<job>` inside the called workflow reads the key `build/<job>`.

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
