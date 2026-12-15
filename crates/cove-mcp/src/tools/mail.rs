//! E-mail tools (E13.3, E13.4). `send_test_mail` is for administrators (toolset `admin`); the user's own
//! notification mail preferences are in the `notifications` toolset; the e-mail addresses of an account
//! (E13.5) are in the `users` toolset. The rules are in `cove_core::mail`.

use cove_core::mail;
use cove_core::users::UserRef;
use cove_core::{Access, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::ToolOutput;
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::users::UserArg;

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

const READ_USER: &[Scope] = &[
    Scope::Category(Access::Read, ScopeCategory::User),
    Scope::Category(Access::Read, ScopeCategory::Admin),
];
const WRITE_USER: &[Scope] = &[
    Scope::Category(Access::Write, ScopeCategory::User),
    Scope::Category(Access::Write, ScopeCategory::Admin),
];

macro_rules! address_tool {
    ($const:ident, $name:literal, $title:literal, $description:literal, $effect:expr, $scopes:expr) => {
        #[doc = concat!("`", $name, "`.")]
        pub const $const: ToolSpec = ToolSpec {
            name: $name,
            title: $title,
            description: $description,
            toolset: "users",
            effect: $effect,
            open_world: false,
            scopes: $scopes,
            budget: Budget::DEFAULT,
        };
    };
}

address_tool!(
    LIST_EMAIL_ADDRESSES,
    "list_email_addresses",
    "List e-mail addresses",
    "List the e-mail addresses of your account (or of another user: everyone sees the verified addresses that user made public, administrators see all). Each has an id, whether it is the primary one, whether it is verified and whether it is public. Only a verified primary address receives notification mail.",
    Effect::Read,
    READ_USER
);
address_tool!(
    ADD_EMAIL_ADDRESS,
    "add_email_address",
    "Add an e-mail address",
    "Add an e-mail address to your account. It stays unverified until you follow the link mailed to it (resend_email_verification sends another); administrators add verified addresses to other users. At most 10 addresses per account; an address belongs to one account only (conflict email_taken).",
    Effect::Write { idempotent: false },
    WRITE_USER
);
address_tool!(
    REMOVE_EMAIL_ADDRESS,
    "remove_email_address",
    "Remove an e-mail address",
    "Remove an additional e-mail address by id. The primary address cannot be removed (conflict primary_email): make another one primary first. The address can be added again (and has to be verified again).",
    Effect::Write { idempotent: false },
    WRITE_USER
);
address_tool!(
    SET_PRIMARY_EMAIL_ADDRESS,
    "set_primary_email_address",
    "Set the primary e-mail address",
    "Make a verified address the primary one of the account (conflict unverified_email for one that is not verified). Notifications and sign-in by address use it; the old primary address stays as an additional one.",
    Effect::Write { idempotent: true },
    WRITE_USER
);
address_tool!(
    SET_EMAIL_ADDRESS_VISIBILITY,
    "set_email_address_visibility",
    "Set the visibility of an e-mail address",
    "Choose whether others see an address of your account on your profile (public true) or only you and administrators do (false, the default). Only verified addresses are ever shown.",
    Effect::Write { idempotent: true },
    WRITE_USER
);
address_tool!(
    RESEND_EMAIL_VERIFICATION,
    "resend_email_verification",
    "Resend the verification mail",
    "Mail a new verification link to an unverified address of your account. Limited to a few per hour per address; conflict mail_disabled when the instance sends no e-mail.",
    Effect::Write { idempotent: false },
    WRITE_USER
);

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(LIST_EMAIL_ADDRESSES, list_email_addresses)
        .add(ADD_EMAIL_ADDRESS, add_email_address)
        .add(REMOVE_EMAIL_ADDRESS, remove_email_address)
        .add(SET_PRIMARY_EMAIL_ADDRESS, set_primary_email_address)
        .add(SET_EMAIL_ADDRESS_VISIBILITY, set_email_address_visibility)
        .add(RESEND_EMAIL_VERIFICATION, resend_email_verification);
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

/// Whose addresses: a user name or id; yourself when omitted.
fn whose(call: &ToolCall, user: Option<UserArg>) -> Result<UserRef, ToolError> {
    match user {
        Some(user) => Ok(user.into()),
        None => call
            .actor()
            .user_id()
            .map(UserRef::Id)
            .ok_or(ToolError::from(cove_core::Error::Forbidden)),
    }
}

/// Input of `list_email_addresses`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListEmailAddressesInput {
    /// Whose addresses: a user name or id; default yourself.
    #[serde(default)]
    pub user: Option<UserArg>,
}

/// Input of `add_email_address`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddEmailAddressInput {
    /// The address.
    pub email: String,
    /// The account: a user name or id. Administrators only; default yourself.
    #[serde(default)]
    pub user: Option<UserArg>,
}

/// Input of the tools that act on one address.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EmailAddressIdInput {
    /// The address id, from list_email_addresses.
    pub email: i64,
    /// The account: a user name or id. Administrators only; default yourself.
    #[serde(default)]
    pub user: Option<UserArg>,
}

/// Input of `set_email_address_visibility`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetEmailVisibilityInput {
    /// The address id, from list_email_addresses.
    pub email: i64,
    /// Whether others see the address on your profile.
    pub public: bool,
    /// The account: a user name or id. Administrators only; default yourself.
    #[serde(default)]
    pub user: Option<UserArg>,
}

/// An e-mail address of an account.
#[derive(Debug, Serialize, JsonSchema)]
pub struct EmailAddressView {
    /// The id, for the other tools.
    pub id: i64,
    /// The address.
    pub email: String,
    /// The primary address: notifications go to it.
    pub primary: bool,
    /// Whether the owner proved the address.
    pub verified: bool,
    /// Whether others see it on the profile.
    pub public: bool,
}

impl From<mail::EmailAddress> for EmailAddressView {
    fn from(a: mail::EmailAddress) -> Self {
        Self {
            id: a.id,
            email: a.email,
            primary: a.primary,
            verified: a.verified,
            public: a.public,
        }
    }
}

impl ToolOutput for EmailAddressView {}

/// The addresses of an account.
#[derive(Debug, Serialize, JsonSchema)]
pub struct EmailAddressList {
    /// The addresses, the primary one first.
    pub addresses: Vec<EmailAddressView>,
}

impl ToolOutput for EmailAddressList {}

/// The result of a change.
#[derive(Debug, Serialize, JsonSchema)]
pub struct EmailChanged {
    /// What happened.
    pub message: String,
}

impl ToolOutput for EmailChanged {}

fn changed(message: &str) -> EmailChanged {
    EmailChanged {
        message: message.to_owned(),
    }
}

async fn list_email_addresses(
    call: ToolCall,
    input: ListEmailAddressesInput,
) -> Result<EmailAddressList, ToolError> {
    let user = whose(&call, input.user)?;
    let addresses = mail::list_email_addresses(call.ctx(), call.actor(), user).await?;
    Ok(EmailAddressList {
        addresses: addresses.into_iter().map(Into::into).collect(),
    })
}

async fn add_email_address(
    call: ToolCall,
    input: AddEmailAddressInput,
) -> Result<EmailAddressView, ToolError> {
    let user = whose(&call, input.user)?;
    let added = mail::add_email_address(call.ctx(), call.actor(), user, &input.email).await?;
    Ok(added.into())
}

async fn remove_email_address(call: ToolCall, input: EmailAddressIdInput) -> Result<EmailChanged, ToolError> {
    let user = whose(&call, input.user)?;
    mail::remove_email_address(call.ctx(), call.actor(), user, input.email).await?;
    Ok(changed("The address is removed."))
}

async fn set_primary_email_address(
    call: ToolCall,
    input: EmailAddressIdInput,
) -> Result<EmailChanged, ToolError> {
    let user = whose(&call, input.user)?;
    mail::set_primary_email_address(call.ctx(), call.actor(), user, input.email).await?;
    Ok(changed("The address is the primary one."))
}

async fn set_email_address_visibility(
    call: ToolCall,
    input: SetEmailVisibilityInput,
) -> Result<EmailChanged, ToolError> {
    let user = whose(&call, input.user)?;
    mail::set_email_address_visibility(call.ctx(), call.actor(), user, input.email, input.public).await?;
    Ok(changed("The visibility is set."))
}

async fn resend_email_verification(
    call: ToolCall,
    input: EmailAddressIdInput,
) -> Result<EmailChanged, ToolError> {
    let user = whose(&call, input.user)?;
    mail::resend_verification(call.ctx(), call.actor(), user, input.email).await?;
    Ok(changed(
        "A verification link is on its way, if the address was not verified yet.",
    ))
}
