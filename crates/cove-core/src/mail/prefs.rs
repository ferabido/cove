//! Which notification e-mails a user wants (E13.4).
//!
//! A user is mailed about a notification according to **why** they got it, grouped into three classes:
//!
//! | Class | Reasons | Default |
//! |---|---|---|
//! | `mentions` | `mentioned`, `assigned`: somebody addressed the user | on |
//! | `participating` | `subscribed`: a thread the user opened, commented on or follows | on |
//! | `watching` | `watching`: any activity of a repository the user watches | off |
//!
//! The default is Gitea's "only what concerns me" (its `onmention` and `enabled` choices both mail what
//! concerns the user; the busy "everything of what I watch" is opt-in here, because the owner of a
//! repository watches it automatically). The inbox is not affected: it always has every entry. Mail
//! goes only to a verified address of an active account (`addresses.rs`).

use cove_store::ids::UserId;
use cove_store::mail as store;
use serde::{Deserialize, Serialize};

use crate::actor::{Access, Actor};
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::notifications::{Reason, member};

/// A group of notifications a user can switch mail on or off for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailClass {
    /// Mentions and assignments.
    Mentions,
    /// Threads the user takes part in.
    Participating,
    /// Everything of the repositories the user watches.
    Watching,
}

impl MailClass {
    /// The stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mentions => "mentions",
            Self::Participating => "participating",
            Self::Watching => "watching",
        }
    }

    /// The class a notification reason belongs to.
    pub fn of(reason: Reason) -> Self {
        match reason {
            Reason::Mentioned | Reason::Assigned => Self::Mentions,
            Reason::Subscribed => Self::Participating,
            Reason::Watching => Self::Watching,
        }
    }

    fn parse(text: &str) -> Option<Self> {
        [Self::Mentions, Self::Participating, Self::Watching]
            .into_iter()
            .find(|class| class.as_str() == text)
    }

    /// Whether the class is on when the user chose nothing.
    pub fn default_enabled(self) -> bool {
        !matches!(self, Self::Watching)
    }
}

/// A user's notification mail preferences.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct MailPreferences {
    /// Mail about mentions and assignments.
    pub mentions: bool,
    /// Mail about threads the user takes part in.
    pub participating: bool,
    /// Mail about everything of the repositories the user watches.
    pub watching: bool,
}

impl Default for MailPreferences {
    fn default() -> Self {
        Self {
            mentions: MailClass::Mentions.default_enabled(),
            participating: MailClass::Participating.default_enabled(),
            watching: MailClass::Watching.default_enabled(),
        }
    }
}

impl MailPreferences {
    /// Whether mail is wanted for a notification with this `reason`.
    pub fn wants(&self, reason: Reason) -> bool {
        match MailClass::of(reason) {
            MailClass::Mentions => self.mentions,
            MailClass::Participating => self.participating,
            MailClass::Watching => self.watching,
        }
    }

    fn apply(&mut self, class: MailClass, enabled: bool) {
        match class {
            MailClass::Mentions => self.mentions = enabled,
            MailClass::Participating => self.participating = enabled,
            MailClass::Watching => self.watching = enabled,
        }
    }
}

/// Input of [`update_mail_preferences`]: classes left `None` stay as they are.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct UpdateMailPreferences {
    /// Mail about mentions and assignments.
    #[serde(default)]
    pub mentions: Option<bool>,
    /// Mail about threads the user takes part in.
    #[serde(default)]
    pub participating: Option<bool>,
    /// Mail about everything of the repositories the user watches.
    #[serde(default)]
    pub watching: Option<bool>,
}

pub(crate) async fn load(ctx: &Ctx, user: UserId) -> Result<MailPreferences, Error> {
    let mut prefs = MailPreferences::default();
    for (class, enabled) in store::preferences(ctx.store().reader(), user).await? {
        match MailClass::parse(&class) {
            Some(class) => prefs.apply(class, enabled),
            None => tracing::error!(class, "unknown mail preference class in the database"),
        }
    }
    Ok(prefs)
}

/// The signed-in user's notification mail preferences. A token needs `read:notification`.
///
/// Errors: `Unauthenticated`, `Forbidden` (a token without the scope, `System`, a deploy key).
pub async fn get_mail_preferences(ctx: &Ctx, actor: &Actor) -> Result<MailPreferences, Error> {
    let user = member(actor, Access::Read)?;
    load(ctx, user).await
}

/// Changes the signed-in user's notification mail preferences. A token needs `write:notification`.
///
/// Errors: `Unauthenticated`, `Forbidden`; `Invalid` `input` (`required`) when nothing is given.
pub async fn update_mail_preferences(
    ctx: &Ctx,
    actor: &Actor,
    input: UpdateMailPreferences,
) -> Result<MailPreferences, Error> {
    let id = member(actor, Access::Write)?;
    let changes = [
        (MailClass::Mentions, input.mentions),
        (MailClass::Participating, input.participating),
        (MailClass::Watching, input.watching),
    ];
    let mut v = Validation::new();
    if changes.iter().all(|(_, value)| value.is_none()) {
        v.check("input", Err(codes::REQUIRED));
    }
    v.finish()?;
    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    for (class, value) in changes {
        if let Some(enabled) = value {
            store::set_preference(uow.tx(), id, class.as_str(), enabled, now).await?;
        }
    }
    uow.commit().await?;
    load(ctx, id).await
}
