//! What every application page needs for its header: the instance name, who is signed in, the CSRF token
//! of the sign-out form and where the sign-in link leads. The template side is `layout/app.html`.

use cove_auth_web::{REDIRECT_PARAMETER, SIGN_IN_PATH, Viewer};
use cove_core::Ctx;
use cove_core::notifications;
use cove_core::users::{self, UserRef};

/// The signed-in user as the header shows them.
pub(crate) struct ShellUser {
    pub(crate) name: String,
    /// The letter in the avatar.
    pub(crate) initial: String,
    /// Administrator of the instance (the menu offers the administration).
    pub(crate) is_admin: bool,
}

/// The data of the header of a page.
pub(crate) struct Shell {
    pub(crate) instance_name: String,
    pub(crate) user: Option<ShellUser>,
    pub(crate) csrf: String,
    pub(crate) sign_in_url: String,
    /// The navigation entry to mark as the current page.
    pub(crate) active: &'static str,
    /// No navigation and no user menu (sign-in, setup, consent).
    pub(crate) minimal: bool,
    /// A narrow content column (forms).
    pub(crate) narrow: bool,
    /// The unread notifications of the signed-in user, for the counter in the header (E13.7): one query
    /// (`notifications::get_notification_counts`); 0 without a user.
    pub(crate) unread: i64,
}

impl Shell {
    /// The header of a page for `viewer` at `path` (path and query, for the way back after signing in).
    /// Costs two queries when somebody is signed in: their name and their unread counter.
    pub(crate) async fn new(ctx: &Ctx, viewer: &Viewer, path: &str, active: &'static str) -> Shell {
        let user = match viewer.user_id() {
            Some(id) => users::get_user(ctx, viewer.actor(), UserRef::Id(id))
                .await
                .ok()
                .map(|user| ShellUser {
                    is_admin: user.private.as_ref().is_some_and(|p| p.is_admin),
                    initial: user
                        .name
                        .chars()
                        .next()
                        .map(|c| c.to_uppercase().collect())
                        .unwrap_or_default(),
                    name: user.name,
                }),
            None => None,
        };
        let unread = match user {
            Some(_) => notifications::get_notification_counts(ctx, viewer.actor(), false)
                .await
                .map_or(0, |counts| counts.unread),
            None => 0,
        };
        Shell {
            instance_name: ctx.instance_name(),
            user,
            csrf: viewer.csrf().as_str().to_owned(),
            sign_in_url: sign_in_url(path),
            active,
            minimal: false,
            narrow: false,
            unread,
        }
    }

    /// A header without navigation, for pages outside the application (setup, sign-in).
    pub(crate) fn minimal(ctx: &Ctx, csrf: &str) -> Shell {
        Shell {
            instance_name: ctx.instance_name(),
            user: None,
            csrf: csrf.to_owned(),
            sign_in_url: SIGN_IN_PATH.to_owned(),
            active: "",
            minimal: true,
            narrow: true,
            unread: 0,
        }
    }

    pub(crate) fn narrow(mut self) -> Shell {
        self.narrow = true;
        self
    }
}

/// The sign-in page, returning to `path` afterwards.
pub(crate) fn sign_in_url(path: &str) -> String {
    let query = serde_urlencoded::to_string([(REDIRECT_PARAMETER, path)]).unwrap_or_default();
    format!("{SIGN_IN_PATH}?{query}")
}
