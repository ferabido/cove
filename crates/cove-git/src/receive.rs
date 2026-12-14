//! Receiving pushes: the callbacks of the library's `receive-pack` as a trait without rgit types (E06.5).
//!
//! `rgit::serve::receive_pack` calls [`rgit::serve::ReceiveHooks`] at the places where git runs hook
//! scripts. The server never runs scripts; it implements [`PushHooks`] (in `cove-core`, where the rules
//! are) and [`RepoStorage::receive_pack`](crate::RepoStorage::receive_pack) adapts it to the library.
//!
//! The callbacks are **synchronous** and run on the blocking thread of the serving lane. An implementation
//! that needs async work (the database) bridges it with `tokio::runtime::Handle::block_on` on that
//! thread, which is allowed there and never blocks an async worker.

use std::sync::Arc;

use rgit::serve::{HookContext, HookUpdate, HookVerdict, ReceiveHooks};

use crate::ObjectId;

/// One reference a push changes. `None` stands for "does not exist": `old` of a creation, `new` of a
/// deletion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefUpdate {
    /// The full reference name as the client sent it (`refs/heads/main`).
    pub name: String,
    /// The value before the push.
    pub old: Option<ObjectId>,
    /// The value after the push.
    pub new: Option<ObjectId>,
}

impl RefUpdate {
    fn from_hook(update: &HookUpdate) -> RefUpdate {
        let some = |id: rgit::ObjectId| (!id.is_null()).then(|| ObjectId::from_rgit(id));
        RefUpdate {
            name: update.name.clone(),
            old: some(update.old),
            new: some(update.new),
        }
    }

    /// The branch name for a name below `refs/heads/`.
    #[must_use]
    pub fn branch(&self) -> Option<&str> {
        self.name.strip_prefix("refs/heads/")
    }
}

/// What a callback can see and say.
pub struct PushContext<'a> {
    /// The push options the client sent (`git push -o`).
    pub push_options: &'a [String],
    hook: &'a HookContext<'a>,
}

impl PushContext<'_> {
    /// Sends a line to the pushing user; git shows it as `remote: <text>`.
    pub fn message(&self, text: &str) {
        self.hook.message(text);
    }
}

/// The verdict of `pre_receive`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushVerdict {
    /// Go on.
    Accept,
    /// Refuse the whole push; the text reaches the client (`remote: <text>`), nothing is stored.
    Refuse(String),
}

/// The callbacks of a push, for one request (the implementation knows who pushes and where). Every
/// method accepts by default.
pub trait PushHooks: Send + Sync + 'static {
    /// Before anything is stored permanently, with every reference of the push. A refusal refuses the
    /// whole push.
    fn pre_receive(&self, ctx: &PushContext<'_>, updates: &[RefUpdate]) -> PushVerdict {
        let _ = (ctx, updates);
        PushVerdict::Accept
    }

    /// After the references changed (only those that did); the status report to the client follows.
    fn post_receive(&self, ctx: &PushContext<'_>, updates: &[RefUpdate]) {
        let _ = (ctx, updates);
    }
}

/// Hooks that accept everything.
#[derive(Debug, Clone, Copy, Default)]
pub struct AcceptAll;

impl PushHooks for AcceptAll {}

/// Adapts [`PushHooks`] to the library's callbacks.
pub(crate) struct Adapter(pub(crate) Arc<dyn PushHooks>);

fn convert(updates: &[HookUpdate]) -> Vec<RefUpdate> {
    updates.iter().map(RefUpdate::from_hook).collect()
}

impl ReceiveHooks for Adapter {
    fn pre_receive(&self, ctx: &HookContext<'_>, updates: &[HookUpdate]) -> HookVerdict {
        let context = PushContext {
            push_options: ctx.push_options,
            hook: ctx,
        };
        match self.0.pre_receive(&context, &convert(updates)) {
            PushVerdict::Accept => HookVerdict::Accept,
            PushVerdict::Refuse(text) => {
                ctx.message(&text);
                HookVerdict::Refuse
            }
        }
    }

    fn post_receive(&self, ctx: &HookContext<'_>, updates: &[HookUpdate]) {
        let context = PushContext {
            push_options: ctx.push_options,
            hook: ctx,
        };
        self.0.post_receive(&context, &convert(updates));
    }
}
