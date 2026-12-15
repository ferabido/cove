//! Handlers, registered by name.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde::de::DeserializeOwned;

/// A job as the handler sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    /// The id of the job row.
    pub id: i64,
    /// The name the handler is registered under.
    pub name: String,
    /// The payload (JSON text).
    pub payload: String,
    /// The number of this attempt, from 1.
    pub attempt: u32,
    /// The attempts the job gets in all.
    pub max_attempts: u32,
}

impl Job {
    /// The payload as `T`. A payload that does not fit is a permanent error: retrying cannot help.
    pub fn payload<T: DeserializeOwned>(&self) -> Result<T, JobError> {
        serde_json::from_str(&self.payload)
            .map_err(|error| JobError::permanent(format!("invalid payload for {}: {error}", self.name)))
    }

    /// Whether this is the last attempt.
    pub fn is_last_attempt(&self) -> bool {
        self.attempt >= self.max_attempts
    }
}

/// Why a handler failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum JobError {
    /// A failure that may pass (the network, a busy server): the job runs again after a backoff, until its
    /// attempts are used up. `after` replaces the backoff when the handler knows better (`Retry-After`).
    #[error("{message}")]
    Retryable {
        /// What went wrong; stored as the job's last error.
        message: String,
        /// When to try again, instead of the exponential backoff.
        after: Option<Duration>,
    },
    /// A failure that retrying cannot fix: the job is parked as dead at once.
    #[error("{message}")]
    Permanent {
        /// What went wrong; stored as the job's last error.
        message: String,
    },
}

impl JobError {
    /// A retryable failure with the default backoff.
    pub fn retryable(message: impl fmt::Display) -> Self {
        JobError::Retryable {
            message: message.to_string(),
            after: None,
        }
    }

    /// A retryable failure that asks to be tried again after `after`.
    pub fn retry_after(message: impl fmt::Display, after: Duration) -> Self {
        JobError::Retryable {
            message: message.to_string(),
            after: Some(after),
        }
    }

    /// A failure that is not retried.
    pub fn permanent(message: impl fmt::Display) -> Self {
        JobError::Permanent {
            message: message.to_string(),
        }
    }
}

type BoxFuture = Pin<Box<dyn Future<Output = Result<(), JobError>> + Send>>;
pub(crate) type Handler<C> = Arc<dyn Fn(C, Job) -> BoxFuture + Send + Sync>;

/// The handlers of an instance, by job name. Built once at start and given to [`Runner::start`](crate::Runner::start).
pub struct Registry<C> {
    handlers: HashMap<String, Handler<C>>,
}

impl<C> Default for Registry<C> {
    fn default() -> Self {
        Self {
            handlers: HashMap::new(),
        }
    }
}

impl<C> fmt::Debug for Registry<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut names: Vec<_> = self.handlers.keys().collect();
        names.sort();
        f.debug_struct("Registry").field("handlers", &names).finish()
    }
}

impl<C: Clone + Send + Sync + 'static> Registry<C> {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `handler` for jobs named `name`. A second registration of a name replaces the first.
    ///
    /// ```ignore
    /// registry.register("mail.send", |ctx: Ctx, job: Job| async move {
    ///     let mail: Mail = job.payload()?;
    ///     send(&ctx, mail).await.map_err(JobError::retryable)
    /// });
    /// ```
    pub fn register<F, Fut>(&mut self, name: impl Into<String>, handler: F) -> &mut Self
    where
        F: Fn(C, Job) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), JobError>> + Send + 'static,
    {
        self.handlers.insert(
            name.into(),
            Arc::new(move |ctx, job| Box::pin(handler(ctx, job)) as BoxFuture),
        );
        self
    }

    /// Whether a handler is registered for `name`.
    pub fn contains(&self, name: &str) -> bool {
        self.handlers.contains_key(name)
    }

    pub(crate) fn get(&self, name: &str) -> Option<Handler<C>> {
        self.handlers.get(name).cloned()
    }
}
