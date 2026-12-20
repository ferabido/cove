//! `ferabido-cove mcp` (E03.6): MCP on standard input and output, for clients that start a local process
//! (docs/concept/03-mcp.md, "Transports"; the client configurations are in docs/mcp/clients.md).
//!
//! - **Bridge** (`--url <server>/mcp [--token-file <file>]`). Relays every message between stdio and the
//!   streamable HTTP endpoint of an instance, here or on another machine (`bridge`). The access token
//!   comes from a file, never from an argument (it would land in the shell history and in `ps`) and
//!   never from a `COVE_*` variable (those are settings). Without a token file the bridge connects
//!   anonymously.
//! - **Local administrator** (`--local`). An MCP session as `Actor::System` on the instance of the data
//!   directory (`--data-dir` or the configured one), like `ferabido-cove admin`: on a stopped instance this
//!   process opens the data directory (holding the instance lock while the session lasts, so the server
//!   cannot start meanwhile) and serves the session itself; on a running instance it asks the server for
//!   an MCP session on the control socket ([`crate::control`]) and relays stdio to it. Whoever can open
//!   the data directory or the socket is the administrator of the instance anyway
//!   (docs/concept/08-security.md, "Local administration").
//!
//! Standard output carries protocol messages only; errors and logs go to standard error. The exit code
//! is 0 when the client closed standard input (or on SIGINT/SIGTERM), 1 when the session could not be
//! opened or the instance ended it, 2 when logging cannot be set up.

pub(crate) mod bridge;
pub(crate) mod sse;

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::{ArgGroup, Args};
use cove_core::Actor;
use cove_mcp::{Caller, MCP_PATH, StreamError};
use cove_store::Store;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::admin::ops::{BAD_REQUEST, Secret};
use crate::app;
use crate::config::{Loaded, LogSettings, Settings, Source};
use crate::control::{self, ControlClient, McpChannel};
use crate::datadir::{DataDir, DataDirError};
use crate::{http, logging};

/// `ferabido-cove mcp`: the arguments. Exactly one of `--url` and `--local`.
#[derive(Debug, Args)]
#[command(group(ArgGroup::new("mode").required(true).args(["url", "local"])))]
pub struct McpArgs {
    /// Relay to the MCP endpoint at this URL, for example `https://git.example.org/mcp` (a URL without a
    /// path gets /mcp).
    #[arg(long, value_name = "URL")]
    pub url: Option<String>,
    /// Read the access token for --url from this file (one token on one line). Without it the bridge
    /// connects anonymously.
    #[arg(long, value_name = "PATH", requires = "url", conflicts_with = "local")]
    pub token_file: Option<PathBuf>,
    /// Serve an administrator session of the instance on this machine (the one of --data-dir): no token,
    /// the permissions of the operating system user who owns its data directory.
    #[arg(long)]
    pub local: bool,
}

/// The `claude mcp add` command that connects Claude Code to the MCP endpoint of the instance at
/// `base_url`, with a placeholder for the access token.
pub fn claude_code_hint(base_url: &str) -> String {
    format!(
        "claude mcp add --transport http ferabido {}{MCP_PATH} --header \"Authorization: Bearer <access token>\"",
        base_url.trim_end_matches('/')
    )
}

/// Runs `ferabido-cove mcp ...` on the process's standard streams and returns the exit code.
pub fn main(loaded: &Loaded, args: McpArgs) -> ExitCode {
    // Only warnings and errors unless a level was asked for; all of it goes to stderr.
    let level = match loaded.sources.get("log.level") {
        Some(Source::Default) | None => "warn".to_owned(),
        Some(_) => loaded.settings.log.level.clone(),
    };
    if let Err(e) = logging::init(&LogSettings {
        format: loaded.settings.log.format,
        level,
    }) {
        let _ = writeln!(std::io::stderr(), "error: {e}");
        return ExitCode::from(2);
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "error: cannot start the async runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    let result = runtime.block_on(run(&loaded.settings, args));
    // A read of standard input may still block a thread of the runtime: do not wait for it.
    runtime.shutdown_background();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            let _ = writeln!(std::io::stderr(), "error: {message}");
            ExitCode::FAILURE
        }
    }
}

async fn run(settings: &Settings, args: McpArgs) -> Result<(), String> {
    let signal = http::shutdown_signal();
    if let Some(url) = args.url {
        let token = args.token_file.as_deref().map(read_token).transpose()?;
        let endpoint = bridge::Endpoint::new(&url, token)?;
        return bridge::run(endpoint, tokio::io::stdin(), tokio::io::stdout(), signal).await;
    }
    let path = &settings.data_dir;
    if !path.exists() {
        return Err(format!(
            "the data directory {} does not exist; start the server once, or pass --data-dir",
            path.display()
        ));
    }
    match DataDir::open(path) {
        Ok(data_dir) => local_stopped(settings, data_dir, signal).await,
        Err(DataDirError::Locked(_)) => local_running(path, signal).await,
        Err(e) => Err(e.to_string()),
    }
}

/// The access token in `path`: one token on one line. Warns when others may read the file.
fn read_token(path: &Path) -> Result<Secret, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read the token file {}: {e}", path.display()))?;
    let token = text.trim();
    if token.is_empty() {
        return Err(format!("the token file {} is empty", path.display()));
    }
    if token.contains(char::is_whitespace) {
        return Err(format!(
            "the token file {} must hold one access token on one line",
            path.display()
        ));
    }
    if let Ok(meta) = std::fs::metadata(path)
        && meta.permissions().mode() & 0o077 != 0
    {
        let _ = writeln!(
            std::io::stderr(),
            "warning: other users may read the token file {} (mode {:o}); `chmod 600` it",
            path.display(),
            meta.permissions().mode() & 0o777
        );
    }
    Ok(Secret::new(token))
}

/// `--local` on a stopped instance: this process opens the store and serves the session itself.
async fn local_stopped(
    settings: &Settings,
    data_dir: DataDir,
    signal: impl Future<Output = ()>,
) -> Result<(), String> {
    let options = crate::app::store_options(settings, &data_dir).map_err(|e| e.to_string())?;
    let store = Store::open(options).await.map_err(|e| chain(&e))?;
    if let Some(backup) = &store.migration_report().backup {
        let _ = writeln!(
            std::io::stderr(),
            "database migrated to schema version {} (copy before: {})",
            store.migration_report().schema_version,
            backup.display()
        );
    }
    // The git executor lives inside the context's repository storage; the command does not close it.
    let ctx = match app::build_ctx(
        settings,
        &data_dir,
        &store,
        settings.http.listen,
        None,
        None,
        crate::app::Connectors::default(),
    )
    .await
    {
        Ok((ctx, _git)) => ctx,
        Err(e) => {
            store.close().await;
            return Err(format!("cannot set up the services: {}", chain(&e)));
        }
    };
    let mcp = app::build_mcp(settings, &ctx);
    let session = mcp.serve_stream(
        Caller::Fixed(Actor::System),
        tokio::io::stdin(),
        tokio::io::stdout(),
    );
    tokio::pin!(session, signal);
    let ended = tokio::select! {
        ended = &mut session => ended,
        () = &mut signal => {
            mcp.shutdown();
            session.await
        }
    };
    if tokio::time::timeout(Duration::from_secs(30), ctx.events().wait_idle())
        .await
        .is_err()
    {
        tracing::warn!("event subscribers still running when the session ended");
    }
    store.close().await;
    drop(data_dir);
    match ended {
        Ok(_) | Err(StreamError::ShuttingDown) => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

/// `--local` on a running instance: an MCP session on its control socket, relayed to stdio.
async fn local_running(data_dir: &Path, signal: impl Future<Output = ()>) -> Result<(), String> {
    let socket = control::socket_path(data_dir);
    let client = ControlClient::connect(&socket).await.map_err(|e| {
        format!(
            "a running ferabido-cove instance is using {}, but its control socket {} cannot be reached: {e}",
            data_dir.display(),
            socket.display()
        )
    })?;
    let channel = match client.into_mcp_session().await {
        Ok(Ok(channel)) => channel,
        Ok(Err(error)) if error.code == BAD_REQUEST => {
            return Err(
                "the running instance offers no MCP session on its control socket (it runs an older \
                 ferabido-cove); use the ferabido-cove binary of the running instance"
                    .to_owned(),
            );
        }
        Ok(Err(error)) => {
            return Err(error
                .message
                .unwrap_or_else(|| format!("refused: {}", error.code)));
        }
        Err(e) => return Err(format!("the control socket failed: {e}")),
    };
    relay(channel, tokio::io::stdin(), tokio::io::stdout(), signal).await
}

/// The error when the instance ends a session the client still uses.
const ENDED_BY_INSTANCE: &str = "the instance ended the MCP session (it is shutting down)";

/// How copying one direction ended.
enum Pumped {
    /// The reading side ended.
    InputEnded,
    /// Reading failed.
    InputFailed,
    /// Writing failed: the other side is gone.
    OutputFailed,
}

/// Copies `from` to `to`, flushing after every read, until `from` ends or either side fails.
async fn pump(from: &mut (impl AsyncRead + Unpin), to: &mut (impl AsyncWrite + Unpin)) -> Pumped {
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = match from.read(&mut buf).await {
            Ok(0) => return Pumped::InputEnded,
            Ok(n) => n,
            Err(_) => return Pumped::InputFailed,
        };
        if to.write_all(&buf[..n]).await.is_err() || to.flush().await.is_err() {
            return Pumped::OutputFailed;
        }
    }
}

/// Relays the client's stdio and the MCP session on the control socket until the client closes its
/// input and the server has ended the session, the server ends it first, or a signal arrives.
async fn relay(
    channel: McpChannel,
    mut input: impl AsyncRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
    signal: impl Future<Output = ()>,
) -> Result<(), String> {
    let McpChannel { mut read, mut write } = channel;
    let up = async {
        let pumped = pump(&mut input, &mut write).await;
        // The end of the client's input ends the session: the server sees the end of its input.
        let _ = write.shutdown().await;
        pumped
    };
    let down = pump(&mut read, &mut output);
    tokio::pin!(up, down, signal);
    let mut client_done = false;
    loop {
        tokio::select! {
            () = &mut signal => return Ok(()),
            pumped = &mut up, if !client_done => match pumped {
                // Forwarding a message failed: the instance closed the session first.
                Pumped::OutputFailed => return Err(ENDED_BY_INSTANCE.to_owned()),
                Pumped::InputEnded | Pumped::InputFailed => client_done = true,
            },
            pumped = &mut down => return match pumped {
                // The client is gone (its output closed), or it closed its input and the server
                // finished the session.
                Pumped::OutputFailed => Ok(()),
                Pumped::InputEnded | Pumped::InputFailed if client_done => Ok(()),
                Pumped::InputEnded | Pumped::InputFailed => Err(ENDED_BY_INSTANCE.to_owned()),
            },
        }
    }
}

/// `message: cause: cause ...`
fn chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_claude_code_hint_names_the_endpoint() {
        assert_eq!(
            claude_code_hint("http://localhost:3000/"),
            "claude mcp add --transport http ferabido http://localhost:3000/mcp --header \"Authorization: Bearer <access token>\""
        );
    }

    #[test]
    fn token_files_hold_one_token() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("token");
        std::fs::write(&file, "cove_abc\n").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(read_token(&file).unwrap().expose(), "cove_abc");
        std::fs::write(&file, "\n").unwrap();
        assert!(read_token(&file).unwrap_err().contains("is empty"));
        std::fs::write(&file, "cove_a\ncove_b\n").unwrap();
        assert!(
            read_token(&file)
                .unwrap_err()
                .contains("one access token on one line")
        );
        let missing = tmp.path().join("missing");
        assert!(
            read_token(&missing)
                .unwrap_err()
                .starts_with("cannot read the token file")
        );
    }
}
