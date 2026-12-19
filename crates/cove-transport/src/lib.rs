//! Git transport interfaces: smart HTTP and the built-in SSH server. An interface crate: it translates
//! requests into calls of `cove-core` and holds no rules (ADR 0003). Filled from M03.
//!
//! - [`auth`]: who is calling, and may they (E06.4).
//! - [`smart_http`]: `GET /{owner}/{repo}[.git]/info/refs` and `POST .../git-upload-pack` (E06.2), and the same for `git-receive-pack` (E06.3).
//! - [`lfs`]: Git LFS over HTTP (E19.1): the batch API and the basic transfer.
//! - [`packages`]: the generic packages and the container registry (`/v2`) (E23.2, E23.3).
//! - [`results`]: the artifact and cache services of the jobs of Actions (E22.8, E22.9).
//! - [`runner`]: the runner protocol of Actions (E22.1), `/api/actions/runner.v1.RunnerService/*`.
//! - [`ssh`]: the built-in SSH server (E06.7); git over SSH follows in E06.9.

pub mod artifacts_v3;
pub mod auth;
pub mod formats;
pub mod lfs;
pub mod packages;
pub mod results;
pub mod runner;
pub mod smart_http;
pub mod ssh;
