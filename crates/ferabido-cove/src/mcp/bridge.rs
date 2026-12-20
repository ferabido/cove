//! The stdio bridge of `ferabido-cove mcp --url`: a transparent relay between MCP's stdio transport (one
//! JSON-RPC message per line on standard input and output) and an instance's streamable HTTP endpoint.
//!
//! - **Messages are relayed as they are.** Each line from the client is POSTed to the endpoint; the
//!   messages of the answer (a JSON body or an event stream with progress, log messages and the
//!   response) are written to standard output as they arrive. The bridge reads only what it needs: the
//!   session id, the negotiated protocol revision, and which message answers which request.
//! - **Order.** A message is sent once the server has accepted the previous one (its response headers
//!   arrived), so `notifications/initialized` reaches the server before the next request; answers stream
//!   back concurrently, so a long tool call does not hold up a cancellation.
//! - **Session.** The `Mcp-Session-Id` of the `initialize` answer and the negotiated
//!   `MCP-Protocol-Version` go with every later request. After `notifications/initialized` the bridge
//!   opens the server's event stream (GET) for messages outside a request, such as
//!   `notifications/tools/list_changed`. When the session expired (404), the bridge opens a new one with
//!   the client's `initialize` request, tells the client that the tool list changed (the toolsets are
//!   back to the defaults) and sends the message again. When the client closes its input, the bridge
//!   waits for the answers in flight and ends the session (DELETE).
//! - **Errors.** A request the endpoint refuses (no connection, 401, 403, another status) is answered
//!   with a JSON-RPC error that says why; the same text goes to standard error. Standard output carries
//!   protocol messages only. Redirects are not followed: the token goes only to the URL given.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderValue, LOCATION};
use reqwest::{RequestBuilder, Response, StatusCode, Url};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, JoinSet};

use super::sse;
use crate::admin::ops::Secret;

/// The session header of the streamable HTTP transport.
const SESSION_HEADER: &str = "mcp-session-id";
/// The protocol revision header of the streamable HTTP transport.
const PROTOCOL_HEADER: &str = "mcp-protocol-version";
/// The largest message in either direction.
const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
/// The most of an error body that is quoted in a message.
const MAX_ERROR_BODY: usize = 512;
/// JSON-RPC code of the errors the bridge answers with (an implementation-defined server error).
const BRIDGE_ERROR: i64 = -32000;
/// How long the bridge waits for a connection and for the end of the session (DELETE).
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
/// The longest pause between attempts to reopen the server's event stream.
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// The request id of the `initialize` the bridge sends itself when a session expired.
const RENEW_ID: &str = "ferabido-cove-bridge-renew";

/// Where the bridge connects: the endpoint's URL and the access token.
#[derive(Debug)]
pub(crate) struct Endpoint {
    url: Url,
    token: Option<Secret>,
}

impl Endpoint {
    /// Checks the URL (http or https; a URL without a path gets `/mcp`). Warns on standard error when a
    /// token would travel unencrypted to another machine.
    pub(crate) fn new(url: &str, token: Option<Secret>) -> Result<Endpoint, String> {
        let mut url = Url::parse(url).map_err(|e| format!("--url {url:?} is not a URL: {e}"))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(format!(
                "--url must be an http or https URL, not {}:",
                url.scheme()
            ));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err("--url must not carry credentials; pass the access token with --token-file".into());
        }
        if url.path().is_empty() || url.path() == "/" {
            url.set_path(cove_mcp::MCP_PATH);
        }
        let host = url.host_str().unwrap_or_default();
        let loopback = host == "localhost"
            || host
                .trim_start_matches('[')
                .trim_end_matches(']')
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback());
        if url.scheme() == "http" && !loopback && token.is_some() {
            warn(&format!(
                "the access token travels unencrypted to {}; use https",
                url.host_str().unwrap_or_default()
            ));
        }
        Ok(Endpoint { url, token })
    }
}

/// Relays between `input`/`output` and the endpoint until the input ends or `stop` completes.
pub(crate) async fn run(
    endpoint: Endpoint,
    input: impl AsyncRead + Unpin,
    output: impl AsyncWrite + Unpin + Send + 'static,
    stop: impl Future<Output = ()>,
) -> Result<(), String> {
    let (out, lines) = mpsc::unbounded_channel();
    let writer = tokio::spawn(write_lines(lines, output));
    let bridge = Bridge::new(endpoint, out)?;
    let mut input = BufReader::new(input);
    let mut inflight = JoinSet::new();
    let mut line = Vec::new();
    tokio::pin!(stop);
    loop {
        line.clear();
        let read = tokio::select! {
            () = &mut stop => break,
            read = read_line(&mut input, &mut line) => read,
        };
        while inflight.try_join_next().is_some() {}
        match read {
            Ok(Read::End) | Err(_) => {
                // Answers still on their way are written before the session ends.
                tokio::select! {
                    () = &mut stop => {}
                    () = async { while inflight.join_next().await.is_some() {} } => {}
                }
                break;
            }
            Ok(Read::TooLong) => {
                warn(&format!(
                    "a message from the client is larger than {MAX_MESSAGE_BYTES} bytes; dropped"
                ));
                bridge.answer_error(
                    Some(Value::Null),
                    -32600,
                    "Invalid Request: the message is too large",
                );
            }
            Ok(Read::Line) => {
                let text = String::from_utf8_lossy(&line);
                let text = text.trim();
                if !text.is_empty() {
                    tokio::select! {
                        () = &mut stop => break,
                        () = bridge.forward(text, &mut inflight) => {}
                    }
                }
            }
        }
        if bridge.output_closed() {
            break;
        }
    }
    inflight.abort_all();
    while inflight.join_next().await.is_some() {}
    bridge.close().await;
    drop(bridge);
    let _ = writer.await;
    Ok(())
}

/// Writes each line and a newline to `output`, flushing after each, until the senders are gone or
/// writing fails.
async fn write_lines(mut lines: mpsc::UnboundedReceiver<String>, mut output: impl AsyncWrite + Unpin) {
    while let Some(mut line) = lines.recv().await {
        line.push('\n');
        if output.write_all(line.as_bytes()).await.is_err() || output.flush().await.is_err() {
            lines.close();
            return;
        }
    }
}

enum Read {
    Line,
    End,
    TooLong,
}

/// Reads one line (without a limit on what is skipped of a line that is too long).
async fn read_line(
    input: &mut BufReader<impl AsyncRead + Unpin>,
    line: &mut Vec<u8>,
) -> std::io::Result<Read> {
    let read = (&mut *input)
        .take(MAX_MESSAGE_BYTES as u64 + 1)
        .read_until(b'\n', line)
        .await?;
    if read == 0 {
        return Ok(Read::End);
    }
    if line.len() > MAX_MESSAGE_BYTES && line.last() != Some(&b'\n') {
        // Skip the rest of the line.
        let mut rest = Vec::new();
        loop {
            rest.clear();
            let n = (&mut *input).take(64 * 1024).read_until(b'\n', &mut rest).await?;
            if n == 0 || rest.last() == Some(&b'\n') {
                break;
            }
        }
        return Ok(Read::TooLong);
    }
    Ok(Read::Line)
}

/// Writes a warning to standard error.
fn warn(message: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "warning: {message}");
}

/// Writes an error to standard error.
fn report(message: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "error: {message}");
}

/// The id of a request (a message with `method` and `id`); `None` for notifications and responses.
fn request_id(message: &Value) -> Option<Value> {
    (message.get("method").is_some())
        .then(|| message.get("id").cloned())
        .flatten()
}

/// Whether `message` answers the request `id`.
fn answers(message: &Value, id: &Value) -> bool {
    message.get("id") == Some(id) && (message.get("result").is_some() || message.get("error").is_some())
}

/// Why a POST failed.
enum Failure {
    /// No answer: the connection failed.
    Transport(String),
    /// An answer other than 2xx.
    Status {
        status: StatusCode,
        body: String,
        location: Option<String>,
    },
}

#[derive(Clone)]
struct Bridge {
    inner: Arc<Inner>,
}

struct Inner {
    http: reqwest::Client,
    url: Url,
    authorization: Option<HeaderValue>,
    out: mpsc::UnboundedSender<String>,
    state: Mutex<State>,
    /// Held while an expired session is replaced.
    renewing: tokio::sync::Mutex<()>,
    /// The task that reads the server's event stream.
    listener: Mutex<Option<JoinHandle<()>>>,
}

#[derive(Default)]
struct State {
    /// The session id of the endpoint.
    session: Option<String>,
    /// The negotiated protocol revision.
    protocol: Option<String>,
    /// The client's `initialize` request, to open a new session when this one expired.
    initialize: Option<Value>,
}

impl Bridge {
    fn new(endpoint: Endpoint, out: mpsc::UnboundedSender<String>) -> Result<Bridge, String> {
        let authorization = match &endpoint.token {
            Some(token) => {
                let mut value = HeaderValue::from_str(&format!("Bearer {}", token.expose()))
                    .map_err(|_| "the token file holds characters an access token cannot have".to_owned())?;
                value.set_sensitive(true);
                Some(value)
            }
            None => None,
        };
        let http = reqwest::Client::builder()
            .user_agent(concat!("ferabido-cove-mcp-bridge/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(CONNECT_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| format!("cannot set up the HTTP client: {e}"))?;
        Ok(Bridge {
            inner: Arc::new(Inner {
                http,
                url: endpoint.url,
                authorization,
                out,
                state: Mutex::new(State::default()),
                renewing: tokio::sync::Mutex::new(()),
                listener: Mutex::new(None),
            }),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn output_closed(&self) -> bool {
        self.inner.out.is_closed()
    }

    /// Writes a message to the client.
    fn emit(&self, line: String) {
        let _ = self.inner.out.send(line);
    }

    /// Answers the request `id` (when there is one) with an error.
    fn answer_error(&self, id: Option<Value>, code: i64, message: &str) {
        if let Some(id) = id {
            let error = json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}});
            self.emit(error.to_string());
        }
    }

    /// Reports a failure on standard error and answers the request `id` with it.
    fn fail(&self, id: Option<Value>, message: &str) {
        report(message);
        self.answer_error(id, BRIDGE_ERROR, message);
    }

    /// Sends one message of the client and starts delivering its answer.
    async fn forward(&self, text: &str, inflight: &mut JoinSet<()>) {
        let message: Value = match serde_json::from_str(text) {
            Ok(message) => message,
            Err(e) => {
                warn(&format!("a message from the client is not JSON: {e}"));
                self.answer_error(Some(Value::Null), -32700, "Parse error");
                return;
            }
        };
        let id = request_id(&message);
        let method = message.get("method").and_then(Value::as_str).unwrap_or_default();
        if method == "initialize"
            && let Some(id) = id
        {
            self.initialize(text, message.clone(), id).await;
            return;
        }
        match self.send(text).await {
            Ok(response) => {
                if method == "notifications/initialized" {
                    self.start_listener();
                }
                let bridge = self.clone();
                inflight.spawn(async move { bridge.deliver(response, id).await });
            }
            Err(failure) => self.fail(id, &self.describe(&failure)),
        }
    }

    /// Opens the session: the client's `initialize`, answered before the next message is read.
    async fn initialize(&self, text: &str, message: Value, id: Value) {
        if let Some(listener) = self.take_listener() {
            listener.abort();
        }
        {
            let mut state = self.state();
            state.session = None;
            state.protocol = None;
            state.initialize = Some(message);
        }
        let response = match self.post_checked(text, None, true).await {
            Ok(response) => response,
            Err(failure) => return self.fail(Some(id), &self.describe(&failure)),
        };
        let session = session_of(&response);
        let mut answered = false;
        let mut protocol = None;
        let read = self
            .read_messages(response, |line, message| {
                if answers(&message, &id) {
                    answered = true;
                    protocol = protocol_of(&message);
                }
                self.emit(line);
            })
            .await;
        if protocol.is_some() {
            let mut state = self.state();
            state.session = session;
            state.protocol = protocol;
        }
        match read {
            // An error answer of the server reached the client already.
            _ if answered => {}
            Err(message) => self.fail(Some(id), &message),
            Ok(()) => self.fail(
                Some(id),
                "the MCP endpoint closed the stream before answering the request",
            ),
        }
    }

    /// POSTs a message in the current session; opens a new session when it expired and sends again.
    async fn send(&self, text: &str) -> Result<Response, Failure> {
        let session = self.state().session.clone();
        let response = self.post(text, session.as_deref(), false).await?;
        if response.status() == StatusCode::NOT_FOUND
            && let Some(expired) = session
            && self.renew(&expired).await
        {
            let session = self.state().session.clone();
            return self.post_checked(text, session.as_deref(), false).await;
        }
        check(response).await
    }

    /// The headers every request of the session carries.
    fn headers(&self, request: RequestBuilder, session: Option<&str>, initialize: bool) -> RequestBuilder {
        let mut request = request;
        if let Some(authorization) = &self.inner.authorization {
            request = request.header(AUTHORIZATION, authorization.clone());
        }
        if let Some(session) = session {
            request = request.header(SESSION_HEADER, session);
        }
        if !initialize && let Some(protocol) = self.state().protocol.clone() {
            request = request.header(PROTOCOL_HEADER, protocol);
        }
        request
    }

    /// [`Bridge::post`], with any status but 2xx as a failure.
    async fn post_checked(
        &self,
        text: &str,
        session: Option<&str>,
        initialize: bool,
    ) -> Result<Response, Failure> {
        check(self.post(text, session, initialize).await?).await
    }

    async fn post(&self, text: &str, session: Option<&str>, initialize: bool) -> Result<Response, Failure> {
        let request = self
            .inner
            .http
            .post(self.inner.url.clone())
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, "application/json, text/event-stream")
            .body(text.to_owned());
        self.headers(request, session, initialize)
            .send()
            .await
            .map_err(|e| Failure::Transport(chain(&e)))
    }

    /// Writes the messages of an answer to the client; answers the request `id` with an error when the
    /// answer ends without its response.
    async fn deliver(&self, response: Response, id: Option<Value>) {
        if matches!(response.status(), StatusCode::ACCEPTED | StatusCode::NO_CONTENT) {
            if id.is_some() {
                self.fail(id, "the MCP endpoint accepted the request without answering it");
            }
            return;
        }
        let mut answered = false;
        let read = self
            .read_messages(response, |line, message| {
                if id.as_ref().is_some_and(|id| answers(&message, id)) {
                    answered = true;
                }
                self.emit(line);
            })
            .await;
        if let Err(message) = read {
            if !answered {
                self.fail(id, &message);
            } else {
                warn(&message);
            }
        } else if !answered && id.is_some() {
            self.fail(
                id,
                "the MCP endpoint closed the stream before answering the request",
            );
        }
    }

    /// Reads the messages of an answer (a JSON body or an event stream) and hands each, as a line and
    /// parsed, to `each`.
    async fn read_messages(
        &self,
        mut response: Response,
        mut each: impl FnMut(String, Value),
    ) -> Result<(), String> {
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if content_type.starts_with("text/event-stream") {
            let mut parser = sse::Parser::new(MAX_MESSAGE_BYTES);
            loop {
                let chunk = match response.chunk().await {
                    Ok(Some(chunk)) => chunk,
                    Ok(None) => return Ok(()),
                    Err(e) => return Err(format!("the MCP endpoint's stream broke off: {}", chain(&e))),
                };
                let events = parser
                    .push(&chunk)
                    .map_err(|_| "the MCP endpoint sent a message that is too large".to_owned())?;
                for event in events {
                    if let Some((line, message)) = message_line(&event.data) {
                        each(line, message);
                    }
                }
            }
        }
        if content_type.starts_with("application/json") {
            let mut body = Vec::new();
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|e| format!("cannot read the MCP endpoint's answer: {}", chain(&e)))?
            {
                if body.len() + chunk.len() > MAX_MESSAGE_BYTES {
                    return Err("the MCP endpoint sent a message that is too large".to_owned());
                }
                body.extend_from_slice(&chunk);
            }
            if let Some((line, message)) = message_line(&String::from_utf8_lossy(&body)) {
                each(line, message);
            }
            return Ok(());
        }
        Err(format!(
            "the MCP endpoint answered with {content_type:?}, not JSON or an event stream; is the URL an MCP endpoint (<server>/mcp)?"
        ))
    }

    /// Opens a new session after `expired` expired, with the client's `initialize`. Returns whether a
    /// session is open now.
    async fn renew(&self, expired: &str) -> bool {
        let _renewing = self.inner.renewing.lock().await;
        let initialize = {
            let state = self.state();
            if state.session.as_deref() != Some(expired) {
                // Another message renewed it meanwhile.
                return state.session.is_some();
            }
            state.initialize.clone()
        };
        let Some(mut initialize) = initialize else {
            return false;
        };
        if let Some(listener) = self.take_listener() {
            listener.abort();
        }
        initialize["id"] = json!(RENEW_ID);
        let response = match self.post_checked(&initialize.to_string(), None, true).await {
            Ok(response) => response,
            Err(failure) => {
                report(&format!(
                    "the MCP session expired and no new one could be opened: {}",
                    self.describe(&failure)
                ));
                return false;
            }
        };
        let Some(session) = session_of(&response) else {
            return false;
        };
        let id = json!(RENEW_ID);
        let mut protocol = None;
        let read = self
            .read_messages(response, |_, message| {
                if answers(&message, &id) {
                    protocol = protocol_of(&message);
                }
            })
            .await;
        if read.is_err() || protocol.is_none() {
            report("the MCP session expired and the server did not open a new one");
            return false;
        }
        {
            let mut state = self.state();
            state.session = Some(session.clone());
            state.protocol = protocol;
        }
        let initialized = json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string();
        if let Err(failure) = self.post_checked(&initialized, Some(&session), false).await {
            report(&format!(
                "the MCP session expired and the new one could not be started: {}",
                self.describe(&failure)
            ));
            return false;
        }
        self.start_listener();
        warn("the MCP session had expired; a new one was opened (the toolsets are back to the defaults)");
        self.emit(json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}).to_string());
        true
    }

    fn take_listener(&self) -> Option<JoinHandle<()>> {
        self.inner
            .listener
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    /// Starts reading the server's event stream of the current session (replacing an older reader).
    fn start_listener(&self) {
        let Some(session) = self.state().session.clone() else {
            return;
        };
        let bridge = self.clone();
        let task = tokio::spawn(async move { bridge.listen(session).await });
        let old = self
            .inner
            .listener
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(task);
        if let Some(old) = old {
            old.abort();
        }
    }

    /// Reads the server's event stream of `session` and writes its messages to the client; reopens it
    /// when it ends, until the server says it has none (405) or the session is gone.
    async fn listen(self, session: String) {
        let mut backoff = Duration::from_secs(1);
        loop {
            if self.state().session.as_deref() != Some(session.as_str()) {
                return;
            }
            let request = self
                .inner
                .http
                .get(self.inner.url.clone())
                .header(ACCEPT, "text/event-stream");
            let pause = match self.headers(request, Some(&session), false).send().await {
                Ok(response)
                    if matches!(
                        response.status(),
                        StatusCode::METHOD_NOT_ALLOWED | StatusCode::NOT_FOUND
                    ) =>
                {
                    return;
                }
                Ok(response) if response.status().is_success() => {
                    backoff = Duration::from_secs(1);
                    let _ = self.read_messages(response, |line, _| self.emit(line)).await;
                    Duration::from_secs(1)
                }
                Ok(_) | Err(_) => {
                    let pause = backoff;
                    backoff = (backoff * 2).min(MAX_BACKOFF);
                    pause
                }
            };
            tokio::time::sleep(pause).await;
        }
    }

    /// Stops reading the event stream and ends the session.
    async fn close(&self) {
        if let Some(listener) = self.take_listener() {
            listener.abort();
            let _ = listener.await;
        }
        let session = self.state().session.take();
        if let Some(session) = session {
            let request = self.inner.http.delete(self.inner.url.clone());
            let request = self.headers(request, Some(&session), false);
            let _ = tokio::time::timeout(CLOSE_TIMEOUT, request.send()).await;
        }
    }

    /// The English message of a failed POST.
    fn describe(&self, failure: &Failure) -> String {
        let url = &self.inner.url;
        match failure {
            Failure::Transport(cause) => format!("cannot reach the MCP endpoint {url}: {cause}"),
            Failure::Status { status, body, .. } if *status == StatusCode::UNAUTHORIZED => {
                if self.inner.authorization.is_some() {
                    format!("the MCP endpoint refused the access token ({status}): {body}")
                } else {
                    format!("the MCP endpoint needs an access token ({status}); pass --token-file: {body}")
                }
            }
            Failure::Status {
                status,
                location: Some(location),
                ..
            } if status.is_redirection() => {
                format!("the MCP endpoint {url} redirects to {location} ({status}); pass that URL as --url")
            }
            Failure::Status { status, .. } if *status == StatusCode::NOT_FOUND => {
                format!(
                    "there is no MCP endpoint at {url} ({status}); the endpoint of an instance is <server>/mcp"
                )
            }
            Failure::Status { status, body, .. } if body.is_empty() => {
                format!("the MCP endpoint answered {status}")
            }
            Failure::Status { status, body, .. } => format!("the MCP endpoint answered {status}: {body}"),
        }
    }
}

/// A 2xx answer, or the failure with the start of the body.
async fn check(response: Response) -> Result<Response, Failure> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let location = response
        .headers()
        .get(LOCATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let mut response = response;
    let mut body = Vec::new();
    while body.len() < MAX_ERROR_BODY {
        match response.chunk().await {
            Ok(Some(chunk)) => body.extend_from_slice(&chunk),
            _ => break,
        }
    }
    body.truncate(MAX_ERROR_BODY);
    let body: String = String::from_utf8_lossy(&body)
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    Err(Failure::Status {
        status,
        body: body.trim().to_owned(),
        location,
    })
}

/// The session id an answer assigns.
fn session_of(response: &Response) -> Option<String> {
    response
        .headers()
        .get(SESSION_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

/// The protocol revision of an `initialize` result.
fn protocol_of(message: &Value) -> Option<String> {
    message
        .get("result")?
        .get("protocolVersion")?
        .as_str()
        .map(str::to_owned)
}

/// A message of the server as one line and parsed; `None` for empty data (priming events) and data that
/// is no JSON (reported).
fn message_line(data: &str) -> Option<(String, Value)> {
    let data = data.trim();
    if data.is_empty() {
        return None;
    }
    match serde_json::from_str::<Value>(data) {
        // The stdio transport allows no newline inside a message: such data is written compactly.
        Ok(message) if data.contains(['\n', '\r']) => Some((message.to_string(), message)),
        Ok(message) => Some((data.to_owned(), message)),
        Err(_) => {
            warn("the MCP endpoint sent data that is no JSON; dropped");
            None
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
    fn endpoints_are_http_urls_of_the_mcp_path() {
        let url = |text: &str| Endpoint::new(text, None).map(|e| e.url.to_string());
        assert_eq!(
            url("https://git.example.org").unwrap(),
            "https://git.example.org/mcp"
        );
        assert_eq!(
            url("http://127.0.0.1:3000/").unwrap(),
            "http://127.0.0.1:3000/mcp"
        );
        assert_eq!(
            url("http://[::1]:3000/forge/mcp").unwrap(),
            "http://[::1]:3000/forge/mcp"
        );
        assert!(
            url("ftp://git.example.org/mcp")
                .unwrap_err()
                .contains("http or https")
        );
        assert!(
            url("https://me:secret@git.example.org/mcp")
                .unwrap_err()
                .contains("credentials")
        );
        assert!(url("git.example.org/mcp").unwrap_err().contains("is not a URL"));
    }

    #[test]
    fn messages_are_requests_notifications_or_answers() {
        let request = json!({"jsonrpc": "2.0", "id": 7, "method": "tools/list"});
        assert_eq!(request_id(&request), Some(json!(7)));
        let notification = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        assert_eq!(request_id(&notification), None);
        let answer = json!({"jsonrpc": "2.0", "id": 7, "result": {}});
        assert_eq!(request_id(&answer), None);
        assert!(answers(&answer, &json!(7)));
        assert!(!answers(&answer, &json!("7")));
        assert!(!answers(&request, &json!(7)));
    }

    #[test]
    fn server_messages_become_single_lines() {
        assert_eq!(message_line("  "), None);
        let (line, message) = message_line("{\n \"id\": 1,\n \"result\": {}\n}").unwrap();
        assert_eq!(line, r#"{"id":1,"result":{}}"#);
        assert_eq!(message["id"], 1);
        assert_eq!(message_line(r#"{"id":2}"#).unwrap().0, r#"{"id":2}"#);
        assert_eq!(message_line("not json"), None);
    }
}
