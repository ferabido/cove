//! The consent page's connection to whatever asks for consent (OAuth's authorization endpoint, M18).
//!
//! The flow that needs consent keeps the pending request and sends the browser to
//! `/user/consent?request=<id>`. The page asks the [`ConsentHandler`] what the request is
//! ([`ConsentHandler::pending`]), shows the client's name, the scopes and the repositories with
//! "Approve" and "Deny", and posts the decision back to the handler ([`ConsentHandler::decide`]), whose
//! [`ConsentOutcome`] says where the browser goes next.

use std::future::Future;
use std::pin::Pin;

use cove_core::{Actor, Ctx, Error};

/// A boxed future, for the object-safe methods of [`ConsentHandler`].
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What the consent page shows. Texts are shown as given (escaped), so they come from the instance's
/// records (a registered client's name), never from the request's URL alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsentRequest {
    /// The application asking for access.
    pub client_name: String,
    /// The scopes it asks for, in their text form (`read:repository`).
    pub scopes: Vec<String>,
    /// Where the browser goes after the decision: the host of the client's redirect address (with the port),
    /// or the scheme of an app's address. Shown so users see where their approval is sent.
    pub redirect_host: String,
    /// The repositories it would be restricted to (`owner/name`); empty when not restricted.
    pub repositories: Vec<String>,
}

/// Where the browser goes after a decision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConsentOutcome {
    /// To this URL (`303 See Other`), for example the client's redirect URI with the code or the error.
    Redirect(String),
    /// Nowhere: the page says that access was granted or denied.
    Done {
        /// Whether the user approved.
        approved: bool,
    },
}

/// The flow behind the consent page. The actor is the signed-in user deciding.
pub trait ConsentHandler: Send + Sync + 'static {
    /// The pending request `request` for `actor`. `NotFound` when there is none (unknown, expired or
    /// someone else's): the page answers `404`.
    fn pending<'a>(
        &'a self,
        ctx: &'a Ctx,
        actor: &'a Actor,
        request: &'a str,
    ) -> BoxFuture<'a, Result<ConsentRequest, Error>>;

    /// Records the decision on `request` and says where the browser goes.
    fn decide<'a>(
        &'a self,
        ctx: &'a Ctx,
        actor: &'a Actor,
        request: &'a str,
        approved: bool,
    ) -> BoxFuture<'a, Result<ConsentOutcome, Error>>;
}
