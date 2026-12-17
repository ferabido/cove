//! Cache invalidation between processes (M47, E14.17; docs/dev/multi-process.md).
//!
//! One process (the default) never needs it: a service that changes a value kept in memory updates the
//! memory itself. With several processes on one database, a change made by one is announced to the others,
//! which reload what they keep: the settings of the instance and its identity (name, public URL). The
//! relay is a trait so the transport can be PostgreSQL's `LISTEN`/`NOTIFY` (`cove_store::pg::relay`), or the
//! in-process [`LocalHub`] of tests.
//!
//! The relay only carries a *kind*; a receiver reloads from the database, so a lost or repeated message does
//! no harm and a message that arrives before the commit is visible cannot happen (it is sent after the
//! commit). When the connection of a relay is lost and restored, it delivers [`ALL`].

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

/// The instance settings (`instance::UpdateInstanceSettings`, the registration policy) changed.
pub const SETTINGS: &str = "settings";
/// The name or the public URL of the instance changed (the setup).
pub const IDENTITY: &str = "identity";
/// Everything may have changed (a connection was lost): reload all.
pub const ALL: &str = "all";

/// A boxed future.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// How processes tell each other that something they cache changed.
pub trait InvalidationRelay: Send + Sync + 'static {
    /// Announces `kind` to the **other** processes (not to this one).
    fn publish<'a>(&'a self, kind: &'a str) -> BoxFuture<'a, Result<(), String>>;

    /// A new stream of the kinds announced by other processes.
    fn subscribe(&self) -> UnboundedReceiver<String>;
}

/// An in-process stand-in for the database's notifications: every [`LocalRelay`] made by [`LocalHub::peer`]
/// hears what the others publish. For tests of the logic that does not need a PostgreSQL server.
#[derive(Clone, Default)]
pub struct LocalHub {
    peers: Arc<Mutex<HashMap<u64, Vec<UnboundedSender<String>>>>>,
    next: Arc<std::sync::atomic::AtomicU64>,
}

impl LocalHub {
    /// A new hub.
    pub fn new() -> Self {
        Self::default()
    }

    /// A relay that stands for one process.
    pub fn peer(&self) -> Arc<LocalRelay> {
        Arc::new(LocalRelay {
            hub: self.clone(),
            id: self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        })
    }
}

/// One process on a [`LocalHub`].
pub struct LocalRelay {
    hub: LocalHub,
    id: u64,
}

impl InvalidationRelay for LocalRelay {
    fn publish<'a>(&'a self, kind: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let peers = self.hub.peers.lock().unwrap_or_else(|e| e.into_inner());
            for (id, senders) in peers.iter() {
                if *id != self.id {
                    for sender in senders {
                        let _ = sender.send(kind.to_owned());
                    }
                }
            }
            Ok(())
        })
    }

    fn subscribe(&self) -> UnboundedReceiver<String> {
        let (sender, receiver) = unbounded_channel();
        self.hub
            .peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(self.id)
            .or_default()
            .push(sender);
        receiver
    }
}

/// Starts the task that reloads `ctx` when another process announces a change. It ends with the context.
pub(crate) fn listen(ctx: &crate::ctx::Ctx, relay: Arc<dyn InvalidationRelay>) {
    let weak = ctx.downgrade();
    let mut messages = relay.subscribe();
    tokio::spawn(async move {
        while let Some(kind) = messages.recv().await {
            let Some(ctx) = weak.upgrade() else { break };
            if let Err(error) = ctx.reload(&kind).await {
                tracing::warn!(%error, kind, "cannot reload after a change by another process");
            }
        }
    });
}
