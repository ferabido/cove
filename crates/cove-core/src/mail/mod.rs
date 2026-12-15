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

mod render;

use cove_store::StoreError;
use cove_store::jobs::NewJob;
use serde::{Deserialize, Serialize};

use crate::actor::{Access, Actor};
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::instance::administer;
use crate::uow::UnitOfWork;
use crate::users::rules::check_email;

pub use render::{Prepared, prepare};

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
    use super::render::{golden, render};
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
}
