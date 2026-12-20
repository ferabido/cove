//! The stdio transport (E03.6): one MCP session over a byte stream with the framing of MCP's stdio
//! transport, one JSON-RPC message per line in each direction.
//!
//! [`Mcp::serve_stream`] runs the session on any reader and writer: the standard streams of
//! `ferabido-cove mcp --local` on a stopped instance, or a connection of the control socket that a client
//! turned into an MCP session on a running one. The caller is fixed for the whole session
//! ([`Caller::Fixed`]); there are no per-request credentials on this transport.
//!
//! The session ends when the input ends (the client closed its end), when writing fails, or at
//! [`Mcp::shutdown`]. A line longer than [`McpConfig::max_request_bytes`](crate::McpConfig) is
//! discarded and answered with an error; the session stays open.

use rmcp::ServiceExt;
use rmcp::service::{QuitReason, ServerInitializeError};
use rmcp::transport::async_rw::AsyncRwTransport;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::server::{Caller, Mcp};

/// Why a session over a byte stream did not start.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StreamError {
    /// The client did not open the session: the input ended or carried no `initialize` request.
    #[error("the client did not initialize an MCP session: {0}")]
    Initialize(String),
    /// The server shut down before the session started.
    #[error("the server is shutting down")]
    ShuttingDown,
}

/// How a session over a byte stream ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum StreamEnd {
    /// The client closed its end of the stream.
    Closed,
    /// The server shut down ([`Mcp::shutdown`]).
    ShutDown,
}

impl Mcp {
    /// Serves one MCP session to the client at the other end of `read` and `write` (the stdio transport's
    /// framing) with `caller` as the actor of every request. Returns when the session ends.
    pub async fn serve_stream<R, W>(
        &self,
        caller: Caller,
        read: R,
        write: W,
    ) -> Result<StreamEnd, StreamError>
    where
        R: AsyncRead + Send + Unpin + 'static,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        let transport = AsyncRwTransport::new_server(read, write)
            .with_max_line_length(self.config().max_request_bytes.max(1));
        let shutdown = self.shutdown_token().child_token();
        let running = match self
            .session(caller)
            .serve_with_ct(transport, shutdown.clone())
            .await
        {
            Ok(running) => running,
            Err(ServerInitializeError::Cancelled) => return Err(StreamError::ShuttingDown),
            Err(error) => return Err(StreamError::Initialize(error.to_string())),
        };
        let reason = running.waiting().await;
        Ok(match reason {
            Ok(QuitReason::Cancelled) if shutdown.is_cancelled() => StreamEnd::ShutDown,
            Ok(QuitReason::JoinError(error)) | Err(error) => {
                tracing::warn!(%error, "an MCP session over a stream failed");
                StreamEnd::Closed
            }
            Ok(_) => StreamEnd::Closed,
        })
    }
}
