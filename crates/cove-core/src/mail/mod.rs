//! E-mail as the services see it (E13.3 to E13.5). Developer documentation: `docs/dev/mail.md`.
//!
//! The services never send mail themselves. They **queue a job** `mail.send` whose payload is an
//! [`Outgoing`]: the recipient's address, the language and a structured [`Content`] (what happened, the
//! names, the link; no finished text). The worker of the server (`rgit-cove`'s `jobs.rs`) calls
//! [`prepare`], which renders the subject, the text and the HTML body in the recipient's language and adds the
//! threading and unsubscribe headers, and delivers the result through the mailer (`cove-mail`).
//!
//! - [`MailPolicy`]: whether the instance sends mail at all and the default language (settings `mail.*`).
//! - `queue` / `queue_in`: queue a message (outside or inside a unit of work).
//! - [`send_test_mail`]: the administrators' test message.
//! - `render.rs`: the templates, English and German, as plain functions (golden tests in `tests/golden`).

pub mod accounts;
mod addresses;
pub mod notify;
mod notify_templates;
pub mod prefs;
mod render;
mod throttle;
pub mod unsubscribe;

use cove_store::StoreError;
#[cfg(test)]
use cove_store::Timestamp;
use cove_store::jobs::NewJob;
use serde::{Deserialize, Serialize};

use crate::actor::{Access, Actor};
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::instance::administer;
use crate::uow::UnitOfWork;
use crate::users::rules::check_email;

pub use accounts::{
    EmailAddress, LinkInfo, MAX_ADDRESSES, add_email_address, check_password_reset, describe_verification,
    list_email_addresses, purge_mail_tokens, remove_email_address, request_password_reset,
    resend_verification, reset_password, set_email_address_visibility, set_primary_email_address,
    verify_email_address,
};
pub use notify::{NotificationMail, NotifyEvent, attach};
pub use prefs::{
    MailClass, MailPreferences, UpdateMailPreferences, get_mail_preferences, update_mail_preferences,
};
pub use render::{Prepared, prepare};
pub(crate) use throttle::MailThrottle;
pub use unsubscribe::UnsubscribeTarget;

/// The name of the job that delivers one message.
pub const JOB: &str = "mail.send";

/// Delivery attempts of a message when the settings do not say otherwise.
pub const DEFAULT_MAX_ATTEMPTS: u32 = 8;

/// How the instance sends e-mail (the settings `mail.*`, as far as the services need them).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MailPolicy {
    /// Mail is sent. Off: nothing is queued.
    pub enabled: bool,
    /// The language of messages to users who chose none.
    pub default_language: Language,
    /// Delivery attempts of one message.
    pub max_attempts: u32,
}

impl Default for MailPolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            default_language: Language::En,
            max_attempts: DEFAULT_MAX_ATTEMPTS,
        }
    }
}

/// A language mails are written in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    /// English.
    #[default]
    En,
    /// German.
    De,
}

impl Language {
    /// The language of a tag (`de`, `de-AT`, `en_GB`, ...); `None` for one we have no templates for.
    pub fn parse(tag: &str) -> Option<Self> {
        let primary = tag
            .trim()
            .split(['-', '_'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        match primary.as_str() {
            "en" => Some(Self::En),
            "de" => Some(Self::De),
            _ => None,
        }
    }

    /// The tag.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::De => "de",
        }
    }
}

/// One message to one recipient, as the job queue stores it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Outgoing {
    /// The recipient's address. The only address in the message's headers.
    pub to: String,
    /// The language of the text.
    pub language: Language,
    /// What to say.
    pub content: Content,
}

/// What a message says, without the words.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Content {
    /// The administrators' test message.
    Test {
        /// The administrator who asked.
        requested_by: String,
    },
    /// A notification about an issue or pull request (E13.4).
    Notification(notify::NotificationMail),
    /// The link that verifies an address (E13.5). The token is the secret; the job holds it until it is
    /// sent (dead jobs are visible to administrators only).
    VerifyAddress {
        /// The user name.
        name: String,
        /// The token of the link.
        token: String,
        /// How long the link works, for the text.
        valid_hours: u32,
    },
    /// The link that resets a password (E13.5).
    PasswordReset {
        /// The user name.
        name: String,
        /// The token of the link.
        token: String,
        /// How long the link works, for the text.
        valid_minutes: u32,
    },
    /// The notice that a password was changed with a reset link (E13.5).
    PasswordChanged {
        /// The user name.
        name: String,
    },
}

impl Outgoing {
    /// A message to `to` in `language`.
    pub fn new(to: impl Into<String>, language: Language, content: Content) -> Self {
        Self {
            to: to.into(),
            language,
            content,
        }
    }

    /// The job for this message. `unique` makes a second queueing of the same key a no-op while the
    /// first is waiting or running.
    pub(crate) fn job(&self, policy: &MailPolicy, unique: Option<String>) -> Result<NewJob, Error> {
        let mut job = NewJob::new(JOB)
            .payload(self)
            .map_err(|error| {
                tracing::error!(%error, "a mail payload cannot be serialized");
                Error::Internal
            })?
            .max_attempts(policy.max_attempts.max(1));
        if let Some(key) = unique {
            job = job.unique(key);
        }
        Ok(job)
    }
}

/// Queues `message` in the unit of work of the change that causes it, so the message exists exactly when
/// the change committed. Without `mail.enabled` it queues nothing and returns `false`.
pub(crate) async fn queue_in(
    ctx: &Ctx,
    uow: &mut UnitOfWork,
    message: &Outgoing,
    unique: Option<String>,
) -> Result<bool, Error> {
    if !ctx.mail_enabled() {
        return Ok(false);
    }
    let job = message.job(ctx.mail_policy(), unique)?;
    uow.enqueue(&job).await.map_err(|e: StoreError| Error::from(e))?;
    Ok(true)
}

/// Queues `message` in a transaction of its own (a sink, a handler). Without `mail.enabled` it queues
/// nothing and returns `false`.
pub(crate) async fn queue(ctx: &Ctx, message: &Outgoing, unique: Option<String>) -> Result<bool, Error> {
    if !ctx.mail_enabled() {
        return Ok(false);
    }
    let mut uow = ctx.write(&Actor::System).await?;
    let queued = queue_in(ctx, &mut uow, message, unique).await?;
    uow.commit().await?;
    Ok(queued)
}

/// Queues a test message to `to`, so an administrator sees whether the mail settings work. The message is
/// delivered by the worker like any other (with retries); a dead job shows the error in `list_jobs`.
/// Administrators and `System` (a token needs `write:admin`).
///
/// Errors: `Unauthenticated`, `Forbidden`; `Invalid` on `to`; `Conflict` `mail_disabled` (`mail.enabled` is
/// off).
pub async fn send_test_mail(ctx: &Ctx, actor: &Actor, to: &str) -> Result<(), Error> {
    administer(actor, Access::Write)?;
    let to = to.trim();
    let mut v = Validation::new();
    v.check("to", check_email(to));
    v.finish()?;
    if !ctx.mail_enabled() {
        return Err(Error::conflict(codes::MAIL_DISABLED));
    }
    let requested_by = actor
        .user_id()
        .map_or_else(|| "system".to_owned(), |user| format!("user {}", user.get()));
    let message = Outgoing::new(
        to,
        ctx.mail_policy().default_language,
        Content::Test { requested_by },
    );
    queue(ctx, &message, None).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::render::{self, golden, render};
    use super::*;

    #[test]
    fn the_test_message_in_both_languages() {
        for lang in [Language::En, Language::De] {
            let out = Outgoing::new(
                "root@example.org",
                lang,
                Content::Test {
                    requested_by: "user 1".into(),
                },
            );
            golden::check("test", &render(&golden::site(), &out), lang);
        }
    }

    #[test]
    fn languages_are_found_by_their_tags() {
        assert_eq!(Language::parse("de"), Some(Language::De));
        assert_eq!(Language::parse("de-AT"), Some(Language::De));
        assert_eq!(Language::parse("EN_gb"), Some(Language::En));
        assert_eq!(Language::parse("fr"), None);
        assert_eq!(Language::parse(""), None);
    }

    fn sample(
        event: NotifyEvent,
        reason: crate::notifications::Reason,
        pull_request: bool,
    ) -> NotificationMail {
        let excerpt = match event {
            NotifyEvent::Opened | NotifyEvent::Commented | NotifyEvent::Mentioned => {
                Some("Line one with <b>markup</b> & \"quotes\".\n\nLine three, mentioning @alice.".to_owned())
            }
            NotifyEvent::ReviewApproved
            | NotifyEvent::ReviewChangesRequested
            | NotifyEvent::ReviewCommented => {
                Some("Looks fine to me, apart from the name of `frobnicate`.".to_owned())
            }
            _ => None,
        };
        NotificationMail {
            event,
            reason,
            pull_request,
            repository: "acme/widgets".to_owned(),
            number: 12,
            title: "Widgets crash on <start>".to_owned(),
            actor: "Bob Builder".to_owned(),
            excerpt,
            url: "https://forge.example.org/acme/widgets/issues/12#comment-34".to_owned(),
            thread: 77,
            event_key: "c34".to_owned(),
            unsubscribe_url: "https://forge.example.org/unsubscribe?token=3.77.SIGNATURE".to_owned(),
            preferences_url: "https://forge.example.org/user/settings/notifications".to_owned(),
            at: Timestamp::from_unix_millis(1_797_163_200_000),
        }
    }

    #[test]
    fn every_notification_template_in_both_languages() {
        use crate::notifications::Reason::{Assigned, Mentioned, Subscribed, Watching};
        let cases = [
            ("notify-opened", NotifyEvent::Opened, Watching, false),
            ("notify-commented", NotifyEvent::Commented, Subscribed, false),
            ("notify-mentioned", NotifyEvent::Mentioned, Mentioned, false),
            ("notify-assigned", NotifyEvent::Assigned, Assigned, false),
            ("notify-closed", NotifyEvent::Closed, Subscribed, false),
            ("notify-reopened", NotifyEvent::Reopened, Subscribed, false),
            ("notify-pr-opened", NotifyEvent::Opened, Watching, true),
            ("notify-pr-commented", NotifyEvent::Commented, Subscribed, true),
            (
                "notify-pr-approved",
                NotifyEvent::ReviewApproved,
                Subscribed,
                true,
            ),
            (
                "notify-pr-changes",
                NotifyEvent::ReviewChangesRequested,
                Subscribed,
                true,
            ),
            (
                "notify-pr-reviewed",
                NotifyEvent::ReviewCommented,
                Subscribed,
                true,
            ),
            ("notify-pr-merged", NotifyEvent::Merged, Subscribed, true),
            ("notify-pr-closed", NotifyEvent::Closed, Subscribed, true),
            ("notify-pr-reopened", NotifyEvent::Reopened, Watching, true),
        ];
        for lang in [Language::En, Language::De] {
            for (name, event, reason, pull_request) in cases {
                let out = Outgoing::new(
                    "carol@example.org",
                    lang,
                    Content::Notification(sample(event, reason, pull_request)),
                );
                let prepared = render(&golden::site(), &out);
                assert_eq!(prepared.to, "carol@example.org");
                golden::check(name, &prepared, lang);
            }
        }
    }

    #[test]
    fn the_account_templates_in_both_languages() {
        let cases = [
            (
                "account-verify",
                Content::VerifyAddress {
                    name: "alice".into(),
                    token: "TOKEN".into(),
                    valid_hours: 72,
                },
            ),
            (
                "account-reset",
                Content::PasswordReset {
                    name: "alice".into(),
                    token: "TOKEN".into(),
                    valid_minutes: 60,
                },
            ),
            (
                "account-changed",
                Content::PasswordChanged { name: "alice".into() },
            ),
        ];
        for lang in [Language::En, Language::De] {
            for (name, content) in &cases {
                let out = Outgoing::new("alice@example.org", lang, content.clone());
                let prepared = render(&golden::site(), &out);
                assert!(prepared.list_unsubscribe.is_none() && prepared.message_id.is_none());
                golden::check(name, &prepared, lang);
            }
        }
    }

    #[test]
    fn user_text_is_escaped_in_the_html_and_never_a_header() {
        let mut n = sample(
            NotifyEvent::Commented,
            crate::notifications::Reason::Subscribed,
            false,
        );
        n.title = "Line\r\nBcc: victim@example.org <script>".to_owned();
        let out = Outgoing::new("carol@example.org", Language::En, Content::Notification(n));
        let p = render(&golden::site(), &out);
        assert!(
            !p.subject.contains('\n') && !p.subject.contains('\r'),
            "{:?}",
            p.subject
        );
        assert!(!p.html.contains("<script>") && p.html.contains("&lt;script&gt;"));
        assert!(!p.html.contains("<b>markup</b>"));
    }

    #[test]
    fn message_ids_use_the_host_of_the_instance_without_port() {
        let site = |url: &str| render::Site {
            name: "F".into(),
            base_url: url.into(),
        };
        let out = Outgoing::new(
            "c@example.org",
            Language::En,
            Content::Notification(sample(
                NotifyEvent::Opened,
                crate::notifications::Reason::Watching,
                false,
            )),
        );
        let id = |url: &str| render(&site(url), &out).message_id.unwrap();
        assert_eq!(id("https://git.example.org"), "<cove-t77@git.example.org>");
        assert_eq!(id("http://localhost:3000/prefix"), "<cove-t77@localhost>");
        assert_eq!(id("http://[::1]:3000"), "<cove-t77@--1>");
        assert_eq!(
            id("https://user:pw@git.example.org:8443"),
            "<cove-t77@git.example.org>"
        );
    }
}
