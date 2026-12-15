//! E-mail tools (E13.3). `send_test_mail` is for administrators (toolset `admin`); the user's own mail tools
//! (addresses, notification mail preferences) are added with E13.4 and E13.5. The rules are in
//! `cove_core::mail`.

use cove_core::mail;
use cove_core::{Access, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::ToolOutput;
use crate::registry::{Budget, Effect, Registry, ToolSpec};

const WRITE_ADMIN: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Admin)];

/// `send_test_mail`.
pub const SEND_TEST_MAIL: ToolSpec = ToolSpec {
    name: "send_test_mail",
    title: "Send a test e-mail",
    description: "Queue a test e-mail to an address, to check that the instance's mail settings work. The message is delivered by a background job with retries: use list_jobs (name mail.send) to see whether it was delivered (the job disappears) or failed (a dead job with the error). Fails with a conflict when the instance sends no e-mail (mail.enabled is off). Administrators only.",
    toolset: "admin",
    effect: Effect::Write { idempotent: false },
    open_world: true,
    scopes: WRITE_ADMIN,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry.add(SEND_TEST_MAIL, send_test_mail);
}

/// Input of `send_test_mail`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SendTestMailInput {
    /// The address to send the test message to.
    pub to: String,
}

/// Result of `send_test_mail`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct TestMailQueued {
    /// The address the message goes to.
    pub to: String,
    /// What happens next.
    pub message: String,
}

impl ToolOutput for TestMailQueued {}

async fn send_test_mail(call: ToolCall, input: SendTestMailInput) -> Result<TestMailQueued, ToolError> {
    mail::send_test_mail(call.ctx(), call.actor(), &input.to).await?;
    Ok(TestMailQueued {
        to: input.to.trim().to_owned(),
        message: "The test message is queued as a background job (mail.send). It is delivered within seconds; a failure shows as a dead job in list_jobs.".to_owned(),
    })
}
