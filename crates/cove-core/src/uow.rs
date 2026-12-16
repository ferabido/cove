//! The unit of work of a command: one write transaction plus the events it publishes (E01.10).

use std::fmt;

use cove_store::{StoreError, Timestamp, WriteTx};

use crate::actor::ActorRef;
use crate::events::{Envelope, Event, EventBus};
use crate::security_log::{self, NewEntry};

/// One write transaction and the events recorded while it is open. From [`Ctx::write`](crate::Ctx::write).
///
/// - [`commit`](Self::commit) commits the transaction, then delivers the events.
/// - [`rollback`](Self::rollback), or dropping it, rolls back and discards the events: nobody hears of a
///   change that did not happen.
///
/// Keep it short: no git work and no network while it is open (docs/dev/database.md).
pub(crate) struct UnitOfWork {
    tx: WriteTx,
    events: Vec<Event>,
    audits: Vec<NewEntry>,
    actor: ActorRef,
    now: Timestamp,
    bus: EventBus,
}

impl fmt::Debug for UnitOfWork {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UnitOfWork")
            .field("events", &self.events)
            .field("actor", &self.actor)
            .field("now", &self.now)
            .finish_non_exhaustive()
    }
}

impl UnitOfWork {
    pub(crate) fn new(tx: WriteTx, actor: ActorRef, now: Timestamp, bus: EventBus) -> Self {
        Self {
            tx,
            events: Vec::new(),
            audits: Vec::new(),
            actor,
            now,
            bus,
        }
    }

    /// The transaction, as the executor for the query functions of `cove-store`.
    pub(crate) fn tx(&mut self) -> &mut WriteTx {
        &mut self.tx
    }

    /// The time of the command: use it for the timestamps the command writes. Events carry it too.
    pub(crate) fn now(&self) -> Timestamp {
        self.now
    }

    /// Records an event, delivered after a successful commit.
    pub(crate) fn publish(&mut self, event: Event) {
        self.events.push(event);
    }

    /// Records an entry of the security log, written in the same transaction (E20.2). Events of the kinds
    /// [`security_log::is_security_event`] selects are recorded without this.
    pub(crate) fn audit(&mut self, entry: NewEntry) {
        self.audits.push(entry);
    }

    /// Queues a background job in this transaction (E01.11): it exists exactly when the command commits, and
    /// a rolled-back command leaves no job. See [`crate::jobs`].
    pub(crate) async fn enqueue(
        &mut self,
        job: &cove_store::jobs::NewJob,
    ) -> Result<cove_store::jobs::Enqueued, StoreError> {
        cove_store::jobs::enqueue(&mut self.tx, job, self.now).await
    }

    /// Commits the transaction, then delivers the recorded events. When the commit fails, nothing is
    /// delivered.
    pub(crate) async fn commit(self) -> Result<(), StoreError> {
        let Self {
            mut tx,
            events,
            audits,
            actor,
            now,
            bus,
        } = self;
        // The security log: direct entries and the events it selects, in the same transaction.
        for entry in audits
            .into_iter()
            .chain(events.iter().filter_map(security_log::from_event))
        {
            security_log::insert(&mut tx, actor, now, entry).await?;
        }
        // The event feed and the webhook dispatch jobs: recorded in `tx` before the commit, so they exist
        // exactly when the change committed (transactional outbox).
        crate::hooks::outbox(&mut tx, actor, now, &events).await?;
        tx.commit().await?;
        bus.deliver(
            events
                .into_iter()
                .map(|event| Envelope::new(event, actor, now))
                .collect(),
        );
        Ok(())
    }

    /// Rolls back and discards the recorded events (dropping does the same).
    #[allow(
        dead_code,
        reason = "services roll back by returning early; the explicit form is for tests"
    )]
    pub(crate) async fn rollback(self) -> Result<(), StoreError> {
        self.tx.rollback().await
    }
}
