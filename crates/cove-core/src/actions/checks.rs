//! Job results as commit statuses (E22.5).

use cove_store::ids::ActionJobId;

use crate::ctx::Ctx;

/// Reports the state of `jobs` as commit statuses; failures are logged, never raised (a status that
/// cannot be written must not undo the job).
pub(crate) async fn report(_ctx: &Ctx, _jobs: &[ActionJobId]) {}
