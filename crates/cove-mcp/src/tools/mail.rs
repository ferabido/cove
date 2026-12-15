//! E-mail tools (E13.3, E13.4). `send_test_mail` is for administrators (toolset `admin`); the user's own
//! notification mail preferences are in the `notifications` toolset (the addresses follow with E13.5). The
//! rules are in `cove_core::mail`.

use cove_core::mail;
use cove_core::{Access, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::ToolOutput;
use crate::registry::{Budget, Effect, Registry, ToolSpec};

const WRITE_ADMIN: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Admin)];
const READ_NOTIFICATION: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Notification)];
const WRITE_NOTIFICATION: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Notification)];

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

/// `get_mail_preferences`.
pub const GET_MAIL_PREFERENCES: ToolSpec = ToolSpec {
    name: "get_mail_preferences",
    title: "Get notification mail preferences",
    description: "Show which of your notifications are also sent by e-mail. Three classes: mentions (you were mentioned or assigned), participating (threads you opened, commented on or follow) and watching (everything that happens in repositories you watch). The defaults are mentions on, participating on, watching off. Your inbox always has every notification, whatever these say.",
    toolset: "notifications",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_NOTIFICATION,
    budget: Budget::DEFAULT,
};

/// `update_mail_preferences`.
pub const UPDATE_MAIL_PREFERENCES: ToolSpec = ToolSpec {
    name: "update_mail_preferences",
    title: "Change notification mail preferences",
    description: "Switch the e-mail for a class of your notifications on or off: mentions, participating, watching (see get_mail_preferences). Classes you leave out keep their setting; give at least one. Returns all three.",
    toolset: "notifications",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: WRITE_NOTIFICATION,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(SEND_TEST_MAIL, send_test_mail)
        .add(GET_MAIL_PREFERENCES, get_mail_preferences)
        .add(UPDATE_MAIL_PREFERENCES, update_mail_preferences);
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

/// Input of `get_mail_preferences`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoInput {}

/// Input of `update_mail_preferences`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateMailPreferencesInput {
    /// E-mail about mentions and assignments.
    #[serde(default)]
    pub mentions: Option<bool>,
    /// E-mail about threads you take part in.
    #[serde(default)]
    pub participating: Option<bool>,
    /// E-mail about everything in the repositories you watch.
    #[serde(default)]
    pub watching: Option<bool>,
}

/// The notification mail preferences.
#[derive(Debug, Serialize, JsonSchema)]
pub struct MailPreferencesView {
    /// E-mail about mentions and assignments.
    pub mentions: bool,
    /// E-mail about threads you take part in.
    pub participating: bool,
    /// E-mail about everything in the repositories you watch.
    pub watching: bool,
}

impl From<mail::MailPreferences> for MailPreferencesView {
    fn from(prefs: mail::MailPreferences) -> Self {
        Self {
            mentions: prefs.mentions,
            participating: prefs.participating,
            watching: prefs.watching,
        }
    }
}

impl ToolOutput for MailPreferencesView {}

async fn get_mail_preferences(call: ToolCall, _input: NoInput) -> Result<MailPreferencesView, ToolError> {
    Ok(mail::get_mail_preferences(call.ctx(), call.actor()).await?.into())
}

async fn update_mail_preferences(
    call: ToolCall,
    input: UpdateMailPreferencesInput,
) -> Result<MailPreferencesView, ToolError> {
    let change = mail::UpdateMailPreferences {
        mentions: input.mentions,
        participating: input.participating,
        watching: input.watching,
    };
    Ok(mail::update_mail_preferences(call.ctx(), call.actor(), change)
        .await?
        .into())
}
