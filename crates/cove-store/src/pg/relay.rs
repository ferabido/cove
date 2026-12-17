//! Tells the other processes on one PostgreSQL database that something they cache changed
//! (`NOTIFY`/`LISTEN`; docs/dev/multi-process.md). The message is a *kind* (`settings`, `identity`, ...); a
//! receiver reloads from the database. A process does not hear its own messages. When the listening
//! connection is lost and comes back, messages may have been lost: every subscriber then gets `all`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sqlx::postgres::{PgListener, PgPool};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::task::JoinHandle;

use super::PgError;

/// What a subscriber receives when messages may have been lost.
pub const ALL: &str = "all";

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct Shared {
    pool: PgPool,
    channel: String,
    origin: String,
    subscribers: Mutex<Vec<UnboundedSender<String>>>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for Shared {
    fn drop(&mut self) {
        if let Some(task) = self.task.get_mut().unwrap_or_else(|e| e.into_inner()).take() {
            task.abort();
        }
    }
}

/// One process's end of the relay. Cheap to clone.
#[derive(Clone)]
pub struct PgRelay {
    shared: Arc<Shared>,
}

impl PgRelay {
    /// Starts listening on the channel of the pool's current schema (instances in different schemas of one
    /// database do not hear each other).
    pub async fn start(pool: PgPool) -> Result<Self, PgError> {
        let schema: String = sqlx::query_scalar("SELECT current_schema()::text")
            .fetch_one(&pool)
            .await?;
        // A channel name is an identifier of at most 63 bytes.
        let channel: String = format!("cove_{schema}").chars().take(63).collect();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let origin = format!(
            "{}-{nanos}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let mut listener = PgListener::connect_with(&pool).await?;
        listener.listen(&channel).await?;
        let shared = Arc::new(Shared {
            pool,
            channel,
            origin,
            subscribers: Mutex::new(Vec::new()),
            task: Mutex::new(None),
        });
        let weak = Arc::downgrade(&shared);
        let task = tokio::spawn(async move {
            loop {
                let received = listener.try_recv().await;
                let Some(shared) = weak.upgrade() else { break };
                match received {
                    Ok(Some(notification)) => {
                        if let Some((origin, kind)) = notification.payload().split_once(' ')
                            && origin != shared.origin
                        {
                            shared.deliver(kind);
                        }
                    }
                    // The connection was lost and re-established: messages may have been lost.
                    Ok(None) => shared.deliver(ALL),
                    Err(error) => {
                        tracing::warn!(%error, "the invalidation listener failed; retrying");
                        drop(shared);
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                }
            }
        });
        *shared.task.lock().unwrap_or_else(|e| e.into_inner()) = Some(task);
        Ok(Self { shared })
    }

    /// Tells the other processes `kind` (a short word without spaces).
    pub async fn publish(&self, kind: &str) -> Result<(), PgError> {
        if kind.is_empty() || kind.contains(char::is_whitespace) || kind.len() > 200 {
            return Err(PgError::Other(format!("`{kind}` is not a valid message kind")));
        }
        sqlx::query("SELECT pg_notify($1, $2)")
            .bind(&self.shared.channel)
            .bind(format!("{} {kind}", self.shared.origin))
            .execute(&self.shared.pool)
            .await?;
        Ok(())
    }

    /// A new stream of the kinds announced by other processes.
    pub fn subscribe(&self) -> UnboundedReceiver<String> {
        let (sender, receiver) = unbounded_channel();
        self.shared
            .subscribers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(sender);
        receiver
    }

    /// The channel name (for diagnostics).
    pub fn channel(&self) -> &str {
        &self.shared.channel
    }
}

impl Shared {
    fn deliver(&self, kind: &str) {
        let mut subscribers = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        subscribers.retain(|s| s.send(kind.to_owned()).is_ok());
    }
}

impl std::fmt::Debug for PgRelay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgRelay")
            .field("channel", &self.shared.channel)
            .finish()
    }
}

/// Cuts the listening connections of the sessions that listen on `channel` (tests of the recovery after a
/// lost connection): returns how many were cut.
pub async fn terminate_listeners(pool: &PgPool, channel: &str) -> Result<u64, PgError> {
    let cut: Vec<bool> = sqlx::query_scalar(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
         WHERE query = $1 AND pid <> pg_backend_pid()",
    )
    .bind(format!("LISTEN \"{channel}\""))
    .fetch_all(pool)
    .await?;
    Ok(cut.into_iter().filter(|c| *c).count() as u64)
}
