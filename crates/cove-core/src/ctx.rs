//! The service context: what every service needs, built once at start.

use std::fmt;
use std::sync::Arc;

use cove_store::{Store, StoreError, Timestamp};

use crate::actor::Actor;
use crate::clock::{Clock, SystemClock};
use crate::events::EventBus;
use crate::uow::UnitOfWork;
use crate::users::PasswordParams;
use crate::users::password::{self, Passwords};

/// The context of the services: the store, the event bus, the clock and the instance parameters the
/// services need. Built once at start by the wiring (`rgit-cove`'s `app.rs`) with [`Ctx::builder`] and
/// passed by reference to every service. Cheap to clone.
#[derive(Clone)]
pub struct Ctx {
    inner: Arc<Inner>,
}

struct Inner {
    store: Store,
    events: EventBus,
    clock: Arc<dyn Clock>,
    passwords: Passwords,
}

impl fmt::Debug for Ctx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ctx")
            .field("store", &self.inner.store)
            .field("events", &self.inner.events)
            .field("clock", &self.inner.clock)
            .field("passwords", &self.inner.passwords)
            .finish()
    }
}

impl Ctx {
    /// Starts building a context on an open store.
    pub fn builder(store: Store) -> CtxBuilder {
        CtxBuilder {
            store,
            events: EventBus::default(),
            clock: Arc::new(SystemClock),
            initial_password_params: PasswordParams::DEFAULT,
        }
    }

    /// The event bus (to wait for running subscribers at shutdown).
    pub fn events(&self) -> &EventBus {
        &self.inner.events
    }

    /// The current time of the context's clock.
    pub fn now(&self) -> Timestamp {
        self.inner.clock.now()
    }

    /// The store. Only services use it; interfaces have no way to the database.
    pub(crate) fn store(&self) -> &Store {
        &self.inner.store
    }

    /// The password hasher with the instance's parameters.
    pub(crate) fn passwords(&self) -> &Passwords {
        &self.inner.passwords
    }

    /// Starts the unit of work of a command by `actor`: a write transaction (waiting while another is
    /// open) whose events are delivered after its commit. The command's time is read from the clock now.
    pub(crate) async fn write(&self, actor: &Actor) -> Result<UnitOfWork, StoreError> {
        let tx = self.inner.store.write().await?;
        Ok(UnitOfWork::new(
            tx,
            actor.reference(),
            self.now(),
            self.inner.events.clone(),
        ))
    }
}

/// Builds a [`Ctx`]; from [`Ctx::builder`].
pub struct CtxBuilder {
    store: Store,
    events: EventBus,
    clock: Arc<dyn Clock>,
    initial_password_params: PasswordParams,
}

impl fmt::Debug for CtxBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CtxBuilder").finish_non_exhaustive()
    }
}

impl CtxBuilder {
    /// The event bus with the subscribers registered at start (default: no subscribers).
    pub fn events(mut self, events: EventBus) -> Self {
        self.events = events;
        self
    }

    /// The clock (default: the system clock). Tests pass a [`ManualClock`](crate::ManualClock).
    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// The password hashing parameters a new instance starts with (default
    /// [`PasswordParams::DEFAULT`]). Used only when the database has none yet; afterwards the stored ones
    /// apply. Tests pass cheap ones.
    pub fn initial_password_params(mut self, params: PasswordParams) -> Self {
        self.initial_password_params = params;
        self
    }

    /// Builds the context. Reads the instance parameters the services need from the database, storing
    /// the initial ones on a new instance.
    pub async fn build(self) -> Result<Ctx, CtxError> {
        let params =
            password::load_params(&self.store, self.initial_password_params, self.clock.now()).await?;
        Ok(Ctx {
            inner: Arc::new(Inner {
                store: self.store,
                events: self.events,
                clock: self.clock,
                passwords: Passwords::new(params),
            }),
        })
    }
}

/// Why the context could not be built at start.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum CtxError {
    /// The database failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// An instance setting stored in the database cannot be read or is out of range.
    #[error("the instance setting {key} in the database is invalid")]
    InvalidSetting {
        /// The `meta` key.
        key: &'static str,
    },
}
