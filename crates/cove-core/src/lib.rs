//! Services of rgit-cove: every business rule as a command or query that takes an `Actor`, checks
//! permissions, validates and returns structured data (docs/concept/02-architecture.md,
//! docs/dev/services.md).
//!
//! - [`Ctx`]: the context of the services (store, event bus, clock), built once at start.
//! - [`events`]: typed domain events, delivered after the commit by the in-process [`EventBus`].

mod actor;
mod clock;
mod ctx;
pub mod events;
mod uow;

#[cfg(test)]
mod tests;

pub use actor::ActorRef;
pub use clock::{Clock, ManualClock, SystemClock};
pub use cove_store::Timestamp;
pub use ctx::{Ctx, CtxBuilder, CtxError};
pub use events::{Event, EventBus, EventBusBuilder};
