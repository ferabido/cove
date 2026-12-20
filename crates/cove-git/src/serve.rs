//! Serving fetches: the serving lane (E06.2, docs/dev/git.md, "The serving lane").
//!
//! `ferabido::serve::upload_pack` is a blocking call over a `Read` and a `Write`. The lane runs it on tokio's
//! blocking pool, behind a semaphore of its own (`max_concurrent_packs`, never shared with the executor's
//! short calls, so a few big clones cannot starve a `facts` call), and connects it to async I/O:
//!
//! ```text
//! request body stream --pump task--> bounded channel --> ChannelReader --(gzip)--> library
//! library --> ChunkWriter --> bounded channel --> ResponseStream (the HTTP response body)
//! ```
//!
//! Both channels are bounded, so a slow client slows the pack down and memory stays flat: at most
//! [`OUTPUT_CHANNEL_CHUNKS`] chunks of [`CHUNK_BYTES`] wait on the way out, [`INPUT_CHANNEL_CHUNKS`] chunks
//! of the request on the way in.
//!
//! Every request has one [`Cancel`] token. It fires when the deadline passes, when the response stream
//! is dropped (the client went away) and when a write to the response fails. The library stops at its
//! next check and the permit is given back when it really ended. Each request runs inside
//! `catch_unwind`: a panic ends that request (the client gets an error, the log an `error` line with the
//! panic text), the thread, the permit and every other request are unaffected.
//!
//! The API has no ferabido types: [`UploadRequest`] in, [`UploadResponse`] out.

use std::io::{self, Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use ferabido::Cancel;
use futures_core::Stream;
use tokio::sync::{Semaphore, TryAcquireError, mpsc};
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

use crate::executor::Deadline;
use crate::{GitError, RepoKey};

/// The size of a chunk of the response body: the writer collects the library's small writes up to this.
pub const CHUNK_BYTES: usize = 32 * 1024;
/// Chunks of the response that may wait for the client (back-pressure beyond that).
pub const OUTPUT_CHANNEL_CHUNKS: usize = 4;
/// Chunks of the request body that may wait for the library.
pub const INPUT_CHANNEL_CHUNKS: usize = 4;
/// The most a request body may hold after decompression. Wants, haves and shallow lines are small; this
/// stops a compression bomb.
pub const MAX_REQUEST_BYTES: u64 = 64 * 1024 * 1024;
/// What a push body may carry beyond the pack: the commands and the push options.
pub(crate) const PUSH_BODY_SLACK: u64 = 8 * 1024 * 1024;
/// How long a request waits for a free pack permit before it is answered with [`GitError::Busy`].
pub const QUEUE_TIMEOUT: Duration = Duration::from_secs(60);

/// The request body: a stream of chunks, as an HTTP server hands it over.
pub type RequestBody = Pin<Box<dyn Stream<Item = Result<Bytes, io::Error>> + Send>>;

/// A body without data.
pub fn empty_body() -> RequestBody {
    Box::pin(EmptyBody)
}

/// A request body from any stream of chunks, such as an HTTP server's body: errors become
/// [`io::Error`]s.
pub fn body_from_stream<S, E>(stream: S) -> RequestBody
where
    S: Stream<Item = Result<Bytes, E>> + Send + 'static,
    E: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    Box::pin(MapErr {
        inner: Box::pin(stream),
    })
}

struct MapErr<S> {
    inner: Pin<Box<S>>,
}

impl<S, E> Stream for MapErr<S>
where
    S: Stream<Item = Result<Bytes, E>>,
    E: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    type Item = Result<Bytes, io::Error>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.inner
            .as_mut()
            .poll_next(cx)
            .map(|item| item.map(|r| r.map_err(io::Error::other)))
    }
}

struct EmptyBody;

impl Stream for EmptyBody {
    type Item = Result<Bytes, io::Error>;
    fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Ready(None)
    }
}

/// What a client asks of `git-upload-pack`.
pub struct UploadRequest {
    /// The `Git-Protocol` header (`version=2`, ...), if the client sent one.
    pub git_protocol: Option<String>,
    /// Which half of smart HTTP.
    pub kind: UploadKind,
    /// The request body (empty for [`UploadKind::Advertise`]).
    pub body: RequestBody,
    /// The body is gzip-compressed (`Content-Encoding: gzip`).
    pub gzip: bool,
}

impl UploadRequest {
    /// `GET info/refs?service=git-upload-pack`.
    #[must_use]
    pub fn advertise(git_protocol: Option<String>) -> UploadRequest {
        UploadRequest {
            git_protocol,
            kind: UploadKind::Advertise,
            body: empty_body(),
            gzip: false,
        }
    }

    /// `POST git-upload-pack` with `body`.
    #[must_use]
    pub fn rpc(git_protocol: Option<String>, gzip: bool, body: RequestBody) -> UploadRequest {
        UploadRequest {
            git_protocol,
            kind: UploadKind::Rpc,
            body,
            gzip,
        }
    }
}

impl UploadRequest {
    /// A whole conversation over one connection (git over SSH): `body` is what the client sends, the
    /// response is what goes back, starting with the advertisement. `git_protocol` is the value of the
    /// `GIT_PROTOCOL` variable the client sent.
    #[must_use]
    pub fn stateful(git_protocol: Option<String>, body: RequestBody) -> UploadRequest {
        UploadRequest {
            git_protocol,
            kind: UploadKind::Stateful,
            body,
            gzip: false,
        }
    }
}

impl std::fmt::Debug for UploadRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UploadRequest")
            .field("git_protocol", &self.git_protocol)
            .field("kind", &self.kind)
            .field("gzip", &self.gzip)
            .finish_non_exhaustive()
    }
}

/// The two requests of smart HTTP for fetching.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UploadKind {
    /// The reference advertisement (`GET info/refs`). For protocol v0 and v1 the response starts with the
    /// `# service=git-upload-pack` header, for v2 it does not (that is the capability advertisement).
    Advertise,
    /// One round of the conversation (`POST git-upload-pack`).
    Rpc,
    /// The whole conversation on one connection (git over SSH): the library's stateful mode, the
    /// advertisement included, no `# service=` header, the body is the client's standard input.
    Stateful,
}

/// The response of a fetch: the body as a stream. Dropping it cancels the work.
#[derive(Debug)]
pub struct UploadResponse {
    stream: ResponseStream,
}

impl UploadResponse {
    /// The body stream.
    #[must_use]
    pub fn into_stream(self) -> ResponseStream {
        self.stream
    }
}

type Item = Result<Bytes, GitError>;

/// The response body: chunks as the library produces them. It ends with an error when the library failed
/// after the first byte (the HTTP layer then closes the connection without a clean end). Dropping it
/// cancels the request.
#[derive(Debug)]
pub struct ResponseStream {
    first: Option<Bytes>,
    rx: mpsc::Receiver<Item>,
    signal: Signal,
}

impl Stream for ResponseStream {
    type Item = Result<Bytes, io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if let Some(first) = self.first.take() {
            return Poll::Ready(Some(Ok(first)));
        }
        match self.rx.poll_recv(cx) {
            Poll::Ready(Some(Ok(chunk))) => Poll::Ready(Some(Ok(chunk))),
            Poll::Ready(Some(Err(e))) => {
                let kind = match e {
                    GitError::DeadlineExceeded => io::ErrorKind::TimedOut,
                    _ => io::ErrorKind::Other,
                };
                Poll::Ready(Some(Err(io::Error::new(kind, e.to_string()))))
            }
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for ResponseStream {
    fn drop(&mut self) {
        // The client went away (or the response ended: then the job is done and this does nothing).
        self.signal.fire();
    }
}

/// The two cancellations of a request: the library's token and the async side's.
#[derive(Clone, Debug)]
struct Signal {
    cancel: Cancel,
    token: CancellationToken,
}

impl Signal {
    fn new() -> Signal {
        Signal {
            cancel: Cancel::new(),
            token: CancellationToken::new(),
        }
    }

    /// Stops the work of the request: the library at its next check, the pump and the timer at once.
    fn fire(&self) {
        self.cancel.cancel();
        self.token.cancel();
    }

    /// The job has ended: stops the helper tasks (the library has nothing left to cancel).
    fn finish(&self) {
        self.token.cancel();
    }
}

/// A snapshot of the serving lane's counters, for the metrics endpoint (M09).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ServeStats {
    /// Requests started.
    pub requests: u64,
    /// Requests running now (holding a permit).
    pub in_flight: usize,
    /// The most requests that ran at the same time.
    pub peak_in_flight: usize,
    /// The bound ([`ExecutorOptions::max_concurrent_packs`](crate::ExecutorOptions::max_concurrent_packs)).
    pub max_concurrent: usize,
    /// Requests that found no free permit and waited.
    pub permit_waits: u64,
    /// Requests refused because no permit became free in time.
    pub busy: u64,
    /// Requests that ended with [`GitError::DeadlineExceeded`].
    pub deadline_exceeded: u64,
    /// Requests cancelled because the client went away.
    pub cancelled: u64,
    /// Requests whose job panicked.
    pub panics: u64,
}

/// The serving lane of a [`GitExecutor`](crate::GitExecutor).
pub(crate) struct Lane {
    permits: Arc<Semaphore>,
    max: usize,
    counters: Counters,
}

#[derive(Default)]
struct Counters {
    requests: AtomicU64,
    in_flight: AtomicUsize,
    peak: AtomicUsize,
    permit_waits: AtomicU64,
    busy: AtomicU64,
    deadline_exceeded: AtomicU64,
    cancelled: AtomicU64,
    panics: AtomicU64,
}

impl Lane {
    pub(crate) fn new(max_concurrent: usize) -> Lane {
        let max = max_concurrent.max(1);
        Lane {
            permits: Arc::new(Semaphore::new(max)),
            max,
            counters: Counters::default(),
        }
    }

    pub(crate) fn close(&self) {
        self.permits.close();
    }

    pub(crate) fn stats(&self) -> ServeStats {
        let c = &self.counters;
        ServeStats {
            requests: c.requests.load(Ordering::Relaxed),
            in_flight: c.in_flight.load(Ordering::Relaxed),
            peak_in_flight: c.peak.load(Ordering::Relaxed),
            max_concurrent: self.max,
            permit_waits: c.permit_waits.load(Ordering::Relaxed),
            busy: c.busy.load(Ordering::Relaxed),
            deadline_exceeded: c.deadline_exceeded.load(Ordering::Relaxed),
            cancelled: c.cancelled.load(Ordering::Relaxed),
            panics: c.panics.load(Ordering::Relaxed),
        }
    }

    /// Runs `job` on the blocking pool, as described in the module documentation, and returns once the
    /// job has produced its first byte of output or ended. An error before the first byte is the error
    /// of the call (the HTTP layer can still answer with a status); later errors end the stream.
    pub(crate) async fn serve<F>(
        self: &Arc<Self>,
        op: &'static str,
        key: Option<RepoKey>,
        deadline: Deadline,
        body: RequestBody,
        gzip: bool,
        job: F,
    ) -> Result<UploadResponse, GitError>
    where
        F: FnOnce(&mut dyn Read, &mut (dyn Write + Send), &Cancel) -> Result<(), GitError> + Send + 'static,
    {
        self.serve_limited(op, key, deadline, body, gzip, MAX_REQUEST_BYTES, job)
            .await
    }

    /// [`Lane::serve`] with a limit for the (decoded) request body of its own: a push carries a pack.
    #[allow(
        clippy::too_many_arguments,
        reason = "the lane's one entry point, all parts are distinct"
    )]
    pub(crate) async fn serve_limited<F>(
        self: &Arc<Self>,
        op: &'static str,
        key: Option<RepoKey>,
        deadline: Deadline,
        body: RequestBody,
        gzip: bool,
        max_body_bytes: u64,
        job: F,
    ) -> Result<UploadResponse, GitError>
    where
        F: FnOnce(&mut dyn Read, &mut (dyn Write + Send), &Cancel) -> Result<(), GitError> + Send + 'static,
    {
        let span = tracing::info_span!("git_serve", op, repo = tracing::field::Empty);
        if let Some(RepoKey(id)) = key {
            span.record("repo", id);
        }
        self.counters.requests.fetch_add(1, Ordering::Relaxed);
        let signal = Signal::new();
        // Dropping this future (the client left while the request waited) cancels what was started.
        let mut guard = DropGuard {
            signal: Some(signal.clone()),
            lane: Arc::clone(self),
        };
        if deadline.is_past() {
            guard.disarm();
            return Err(self.deadline_exceeded());
        }
        let permit = self.acquire(deadline).await.inspect_err(|_| guard.disarm())?;

        let (out_tx, mut out_rx) = mpsc::channel::<Item>(OUTPUT_CHANNEL_CHUNKS);
        let (in_tx, in_rx) = mpsc::channel::<Result<Bytes, io::Error>>(INPUT_CHANNEL_CHUNKS);
        spawn_timer(deadline, signal.clone());
        spawn_pump(body, in_tx, signal.clone());

        let lane = Arc::clone(self);
        let job_signal = signal.clone();
        let job_span = span.clone();
        tokio::task::spawn_blocking(move || {
            // Held until the job really ends, also after the client gave up.
            let _permit = permit;
            let _span = job_span.enter();
            let _flight = InFlight::enter(&lane.counters);
            let cancel = job_signal.cancel.clone();
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                if cancel.is_cancelled() {
                    return Err(GitError::Cancelled);
                }
                let reader = ChannelReader::new(in_rx, cancel.clone());
                let mut input: Box<dyn Read> = if gzip {
                    Box::new(flate2::read::GzDecoder::new(reader))
                } else {
                    Box::new(reader)
                };
                let mut limited = Limited::new(&mut input, max_body_bytes);
                let mut writer = ChunkWriter::new(out_tx.clone(), job_signal.clone());
                job(&mut limited, &mut writer, &cancel)?;
                writer.finish().map_err(|_| GitError::Cancelled)
            }));
            let result = match outcome {
                Ok(result) => result,
                Err(panic) => {
                    lane.counters.panics.fetch_add(1, Ordering::Relaxed);
                    tracing::error!(panic = %panic_text(&*panic), "a git serving job panicked");
                    Err(GitError::Library("internal error".into()))
                }
            };
            job_signal.finish();
            if let Err(e) = result {
                let deadline_passed = deadline.is_past();
                let e = match e {
                    GitError::Cancelled if deadline_passed => GitError::DeadlineExceeded,
                    e => e,
                };
                match &e {
                    GitError::DeadlineExceeded => {
                        lane.counters.deadline_exceeded.fetch_add(1, Ordering::Relaxed);
                        tracing::debug!("git serving request hit its deadline");
                    }
                    GitError::Cancelled => {
                        lane.counters.cancelled.fetch_add(1, Ordering::Relaxed);
                        tracing::debug!("git serving request cancelled");
                    }
                    other => tracing::debug!(error = %other, "git serving request failed"),
                }
                // A closed receiver (the client left) is fine.
                let _ = out_tx.blocking_send(Err(e));
            }
        });

        let first = out_rx.recv().instrument(span).await;
        guard.disarm();
        match first {
            Some(Err(e)) => Err(e),
            Some(Ok(chunk)) => Ok(UploadResponse {
                stream: ResponseStream {
                    first: Some(chunk),
                    rx: out_rx,
                    signal,
                },
            }),
            // The job ended without output: an empty body.
            None => Ok(UploadResponse {
                stream: ResponseStream {
                    first: None,
                    rx: out_rx,
                    signal,
                },
            }),
        }
    }

    async fn acquire(&self, deadline: Deadline) -> Result<tokio::sync::OwnedSemaphorePermit, GitError> {
        match Arc::clone(&self.permits).try_acquire_owned() {
            Ok(permit) => Ok(permit),
            Err(TryAcquireError::Closed) => Err(GitError::Closed),
            Err(TryAcquireError::NoPermits) => {
                self.counters.permit_waits.fetch_add(1, Ordering::Relaxed);
                let wait = deadline.remaining().min(QUEUE_TIMEOUT);
                match tokio::time::timeout(wait, Arc::clone(&self.permits).acquire_owned()).await {
                    Ok(Ok(permit)) => Ok(permit),
                    Ok(Err(_closed)) => Err(GitError::Closed),
                    Err(_elapsed) if deadline.is_past() => Err(self.deadline_exceeded()),
                    Err(_elapsed) => {
                        self.counters.busy.fetch_add(1, Ordering::Relaxed);
                        Err(GitError::Busy)
                    }
                }
            }
        }
    }

    fn deadline_exceeded(&self) -> GitError {
        self.counters.deadline_exceeded.fetch_add(1, Ordering::Relaxed);
        GitError::DeadlineExceeded
    }
}

/// Cancels a request whose `serve` future was dropped before the job started.
struct DropGuard {
    signal: Option<Signal>,
    lane: Arc<Lane>,
}

impl DropGuard {
    fn disarm(&mut self) {
        self.signal = None;
    }
}

impl Drop for DropGuard {
    fn drop(&mut self) {
        if let Some(signal) = self.signal.take() {
            signal.fire();
            self.lane.counters.cancelled.fetch_add(1, Ordering::Relaxed);
        }
    }
}

struct InFlight<'a>(&'a Counters);

impl<'a> InFlight<'a> {
    fn enter(counters: &'a Counters) -> InFlight<'a> {
        let now = counters.in_flight.fetch_add(1, Ordering::Relaxed) + 1;
        counters.peak.fetch_max(now, Ordering::Relaxed);
        InFlight(counters)
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::Relaxed);
    }
}

fn panic_text(panic: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = panic.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = panic.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-text panic".to_owned()
    }
}

/// Fires the signal when the deadline passes.
fn spawn_timer(deadline: Deadline, signal: Signal) {
    tokio::spawn(async move {
        tokio::select! {
            () = tokio::time::sleep(deadline.remaining()) => signal.fire(),
            () = signal.token.cancelled() => {}
        }
    });
}

/// Moves the request body into the bounded channel, one chunk at a time, so a slow library slows the
/// client. Ends on the end of the body, an error, or the signal.
fn spawn_pump(mut body: RequestBody, tx: mpsc::Sender<Result<Bytes, io::Error>>, signal: Signal) {
    tokio::spawn(async move {
        loop {
            let next = tokio::select! {
                biased;
                () = signal.token.cancelled() => return,
                next = std::future::poll_fn(|cx| body.as_mut().poll_next(cx)) => next,
            };
            match next {
                None => return,
                Some(Ok(chunk)) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    tokio::select! {
                        biased;
                        () = signal.token.cancelled() => return,
                        sent = tx.send(Ok(chunk)) => if sent.is_err() { return },
                    }
                }
                Some(Err(e)) => {
                    // The client's connection broke while it was sending.
                    let _ = tx.send(Err(e)).await;
                    signal.fire();
                    return;
                }
            }
        }
    });
}

/// A blocking `Read` over the channel of the request body.
struct ChannelReader {
    rx: mpsc::Receiver<Result<Bytes, io::Error>>,
    current: Bytes,
    cancel: Cancel,
}

impl ChannelReader {
    fn new(rx: mpsc::Receiver<Result<Bytes, io::Error>>, cancel: Cancel) -> ChannelReader {
        ChannelReader {
            rx,
            current: Bytes::new(),
            cancel,
        }
    }
}

impl Read for ChannelReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        while self.current.is_empty() {
            match self.rx.blocking_recv() {
                Some(Ok(chunk)) => self.current = chunk,
                Some(Err(e)) => return Err(e),
                None if self.cancel.is_cancelled() => {
                    // Not `Interrupted`: standard read loops (`read_exact`) retry that kind forever.
                    return Err(io::Error::new(
                        io::ErrorKind::ConnectionAborted,
                        "request cancelled",
                    ));
                }
                None => return Ok(0),
            }
        }
        let n = buf.len().min(self.current.len());
        buf[..n].copy_from_slice(&self.current[..n]);
        bytes::Buf::advance(&mut self.current, n);
        Ok(n)
    }
}

/// A `Read` that fails (not a silent end) after `limit` bytes.
struct Limited<'a> {
    inner: &'a mut Box<dyn Read>,
    left: u64,
}

impl<'a> Limited<'a> {
    fn new(inner: &'a mut Box<dyn Read>, limit: u64) -> Limited<'a> {
        Limited { inner, left: limit }
    }
}

impl Read for Limited<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 {
            // A body of exactly the limit is fine; one byte more is not.
            let mut probe = [0u8; 1];
            return match self.inner.read(&mut probe)? {
                0 => Ok(0),
                _ => Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "request body too large",
                )),
            };
        }
        let max = usize::try_from(self.left).unwrap_or(usize::MAX).min(buf.len());
        let n = self.inner.read(&mut buf[..max])?;
        self.left -= n as u64;
        Ok(n)
    }
}

/// A blocking `Write` that collects the library's writes into chunks and sends them through the bounded
/// channel; a send that fails means the client is gone, which cancels the request.
struct ChunkWriter {
    tx: mpsc::Sender<Item>,
    buf: Vec<u8>,
    signal: Signal,
}

impl ChunkWriter {
    fn new(tx: mpsc::Sender<Item>, signal: Signal) -> ChunkWriter {
        ChunkWriter {
            tx,
            buf: Vec::with_capacity(CHUNK_BYTES),
            signal,
        }
    }

    fn send(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let chunk = Bytes::from(std::mem::replace(&mut self.buf, Vec::with_capacity(CHUNK_BYTES)));
        if self.tx.blocking_send(Ok(chunk)).is_err() {
            self.signal.fire();
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "client went away"));
        }
        Ok(())
    }

    fn finish(mut self) -> io::Result<()> {
        self.send()
    }
}

impl Write for ChunkWriter {
    fn write(&mut self, mut data: &[u8]) -> io::Result<usize> {
        let total = data.len();
        while !data.is_empty() {
            let room = CHUNK_BYTES - self.buf.len();
            let n = room.min(data.len());
            self.buf.extend_from_slice(&data[..n]);
            data = &data[n..];
            if self.buf.len() >= CHUNK_BYTES {
                self.send()?;
            }
        }
        Ok(total)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.send()
    }
}

/// The `# service=git-upload-pack` header of a v0 or v1 advertisement over HTTP: a pkt-line and a flush.
pub(crate) const SERVICE_HEADER: &[u8] = b"001e# service=git-upload-pack\n0000";

/// The `# service=git-receive-pack` header of an advertisement over HTTP. A push is always served as
/// protocol v0 or v1 (git clients do not ask for v2 when pushing), so the header is always sent.
pub(crate) const RECEIVE_SERVICE_HEADER: &[u8] = b"001f# service=git-receive-pack\n0000";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GitExecutor;

    fn lane(n: usize) -> Arc<Lane> {
        Arc::new(Lane::new(n))
    }

    fn far() -> Deadline {
        Deadline::after(Duration::from_secs(60))
    }

    async fn drain(stream: ResponseStream) -> Result<Vec<u8>, io::Error> {
        let mut stream = stream;
        let mut out = Vec::new();
        while let Some(chunk) = std::future::poll_fn(|cx| Pin::new(&mut stream).poll_next(cx)).await {
            out.extend_from_slice(&chunk?);
        }
        Ok(out)
    }

    #[tokio::test]
    async fn a_job_streams_its_output() {
        let lane = lane(2);
        let response = lane
            .serve("test", None, far(), empty_body(), false, |_, out, _| {
                out.write_all(b"hello ")?;
                out.write_all(b"world")?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(drain(response.into_stream()).await.unwrap(), b"hello world");
        // The job's guard is dropped on its blocking thread, possibly after the caller got the answer.
        eventually("the lane is idle", || lane.stats().in_flight == 0).await;
    }

    #[tokio::test]
    async fn the_request_body_reaches_the_job_also_gzipped() {
        use flate2::{Compression, write::GzEncoder};
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(b"want abc\n").unwrap();
        let zipped = Bytes::from(enc.finish().unwrap());
        let body: RequestBody = Box::pin(OnceStream(Some(zipped)));
        let lane = lane(1);
        let response = lane
            .serve("test", None, far(), body, true, |input, out, _| {
                let mut text = Vec::new();
                input
                    .read_to_end(&mut text)
                    .map_err(|e| GitError::Library(e.to_string()))?;
                out.write_all(&text)?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(drain(response.into_stream()).await.unwrap(), b"want abc\n");
    }

    struct OnceStream(Option<Bytes>);
    impl Stream for OnceStream {
        type Item = Result<Bytes, io::Error>;
        fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            Poll::Ready(self.0.take().map(Ok))
        }
    }

    #[tokio::test]
    async fn an_error_before_the_first_byte_is_the_error_of_the_call() {
        let lane = lane(1);
        let err = lane
            .serve("test", None, far(), empty_body(), false, |_, _, _| {
                Err(GitError::NotFound)
            })
            .await
            .unwrap_err();
        assert!(matches!(err, GitError::NotFound), "{err}");
        eventually("the lane is idle", || lane.stats().in_flight == 0).await;
    }

    #[tokio::test]
    async fn an_error_after_output_ends_the_stream_with_an_error() {
        let lane = lane(1);
        let response = lane
            .serve("test", None, far(), empty_body(), false, |_, out, _| {
                out.write_all(b"partial")?;
                out.flush()?;
                Err(GitError::Library("broken".into()))
            })
            .await
            .unwrap();
        assert!(drain(response.into_stream()).await.is_err());
    }

    #[tokio::test]
    async fn a_panic_ends_only_that_request() {
        let lane = lane(1);
        let err = lane
            .serve(
                "test",
                None,
                far(),
                empty_body(),
                false,
                |_, _, _| -> Result<(), GitError> { panic!("injected panic") },
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, GitError::Library(ref m) if m == "internal error"),
            "{err}"
        );
        assert_eq!(lane.stats().panics, 1);
        // The guard of the panicked job is dropped while its thread unwinds, possibly after the caller
        // got the error (CI, M33).
        eventually("the lane is idle", || lane.stats().in_flight == 0).await;
        // The single permit is free again and the lane serves on.
        let response = lane
            .serve("test", None, far(), empty_body(), false, |_, out, _| {
                out.write_all(b"still alive")?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(drain(response.into_stream()).await.unwrap(), b"still alive");
    }

    #[tokio::test]
    async fn a_panic_after_output_ends_the_stream() {
        let lane = lane(1);
        let response = lane
            .serve(
                "test",
                None,
                far(),
                empty_body(),
                false,
                |_, out, _| -> Result<(), GitError> {
                    out.write_all(b"x")?;
                    out.flush()?;
                    panic!("late panic")
                },
            )
            .await
            .unwrap();
        assert!(drain(response.into_stream()).await.is_err());
        assert_eq!(lane.stats().panics, 1);
    }

    /// Waits until `condition` holds (polling), for at most five seconds.
    async fn eventually(what: &str, condition: impl Fn() -> bool) {
        for _ in 0..500 {
            if condition() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for: {what}");
    }

    #[tokio::test]
    async fn dropping_the_response_cancels_the_job_and_frees_the_permit() {
        let lane = lane(1);
        let started = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&started);
        let response = lane
            .serve("test", None, far(), empty_body(), false, move |_, out, cancel| {
                // An endless pack: only a cancellation or a failed write ends it.
                let chunk = vec![7u8; CHUNK_BYTES];
                while !cancel.is_cancelled() {
                    out.write_all(&chunk)?;
                    seen.fetch_add(1, Ordering::Relaxed);
                }
                Err(GitError::Cancelled)
            })
            .await
            .unwrap();
        assert_eq!(lane.stats().in_flight, 1);
        drop(response);
        eventually("the permit is free", || lane.stats().in_flight == 0).await;
        assert!(lane.stats().cancelled >= 1);
        // The only permit works again.
        let again = lane
            .serve("test", None, far(), empty_body(), false, |_, out, _| {
                out.write_all(b"ok")?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(drain(again.into_stream()).await.unwrap(), b"ok");
        // Back-pressure held while nobody read: the job could not run far ahead.
        assert!(started.load(Ordering::Relaxed) <= OUTPUT_CHANNEL_CHUNKS + 3);
    }

    #[tokio::test]
    async fn the_deadline_cancels_a_running_job() {
        let lane = lane(1);
        let response = lane
            .serve(
                "test",
                None,
                Deadline::after(Duration::from_millis(150)),
                empty_body(),
                false,
                |_, out, cancel| {
                    out.write_all(b"begin")?;
                    out.flush()?;
                    while !cancel.is_cancelled() {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(GitError::Cancelled)
                },
            )
            .await
            .unwrap();
        let err = drain(response.into_stream()).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut, "{err}");
        eventually("the permit is free", || lane.stats().in_flight == 0).await;
        assert_eq!(lane.stats().deadline_exceeded, 1);
    }

    #[tokio::test]
    async fn the_bound_holds_and_a_waiting_request_gets_the_permit_when_one_ends() {
        let lane = lane(1);
        let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let gate = Arc::clone(&release);
        let first = lane
            .serve("test", None, far(), empty_body(), false, move |_, out, _| {
                out.write_all(b"1")?;
                out.flush()?;
                while !gate.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Ok(())
            })
            .await
            .unwrap();
        let second_lane = Arc::clone(&lane);
        let second = tokio::spawn(async move {
            second_lane
                .serve("test", None, far(), empty_body(), false, |_, out, _| {
                    out.write_all(b"2")?;
                    Ok(())
                })
                .await
        });
        eventually("the second request waits", || lane.stats().permit_waits == 1).await;
        assert_eq!(lane.stats().in_flight, 1);
        release.store(true, Ordering::Relaxed);
        assert_eq!(drain(first.into_stream()).await.unwrap(), b"1");
        let second = second.await.unwrap().unwrap();
        assert_eq!(drain(second.into_stream()).await.unwrap(), b"2");
        assert_eq!(lane.stats().peak_in_flight, 1);
    }

    #[tokio::test]
    async fn a_waiting_request_that_is_dropped_never_runs() {
        let lane = lane(1);
        let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let gate = Arc::clone(&release);
        let first = lane
            .serve("test", None, far(), empty_body(), false, move |_, out, _| {
                out.write_all(b"1")?;
                out.flush()?;
                while !gate.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Ok(())
            })
            .await
            .unwrap();
        let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&ran);
        let waiting_lane = Arc::clone(&lane);
        let waiting = tokio::spawn(async move {
            let _ = waiting_lane
                .serve("test", None, far(), empty_body(), false, move |_, _, _| {
                    flag.store(true, Ordering::Relaxed);
                    Ok(())
                })
                .await;
        });
        eventually("it waits", || lane.stats().permit_waits == 1).await;
        waiting.abort();
        let _ = waiting.await;
        release.store(true, Ordering::Relaxed);
        let _ = drain(first.into_stream()).await;
        eventually("the lane is idle", || lane.stats().in_flight == 0).await;
        assert!(!ran.load(Ordering::Relaxed));
    }

    #[tokio::test]
    async fn memory_stays_flat_while_a_slow_client_reads_a_large_pack() {
        // 32 MiB through the lane; the job may be at most the channel's capacity ahead of the reader.
        const TOTAL_CHUNKS: usize = 1024;
        let lane = lane(1);
        let produced = Arc::new(AtomicUsize::new(0));
        let job_produced = Arc::clone(&produced);
        let response = lane
            .serve("test", None, far(), empty_body(), false, move |_, out, _| {
                let chunk = vec![1u8; CHUNK_BYTES];
                for _ in 0..TOTAL_CHUNKS {
                    out.write_all(&chunk)?;
                    job_produced.fetch_add(1, Ordering::Relaxed);
                }
                Ok(())
            })
            .await
            .unwrap();
        let mut stream = response.into_stream();
        let mut consumed = 0usize;
        let mut worst_lead = 0usize;
        while let Some(chunk) = std::future::poll_fn(|cx| Pin::new(&mut stream).poll_next(cx)).await {
            consumed += chunk.unwrap().len() / CHUNK_BYTES;
            if consumed.is_multiple_of(64) {
                // A slow client.
                tokio::time::sleep(Duration::from_millis(2)).await;
                worst_lead = worst_lead.max(produced.load(Ordering::Relaxed).saturating_sub(consumed));
            }
        }
        assert_eq!(consumed, TOTAL_CHUNKS);
        // The channel, the chunk the writer fills, the one being sent and the one read: no more.
        assert!(
            worst_lead <= OUTPUT_CHANNEL_CHUNKS + 3,
            "the job ran {worst_lead} chunks ahead of the client"
        );
    }

    #[tokio::test]
    async fn an_oversized_request_is_refused_not_cut() {
        let big: RequestBody = Box::pin(RepeatStream {
            left: (MAX_REQUEST_BYTES / CHUNK_BYTES as u64 + 2) as usize,
        });
        let lane = lane(1);
        let err = lane
            .serve("test", None, far(), big, false, |input, _, _| {
                std::io::copy(input, &mut std::io::sink()).map_err(|e| GitError::Library(e.to_string()))?;
                Ok(())
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("too large"), "{err}");
    }

    struct RepeatStream {
        left: usize,
    }
    impl Stream for RepeatStream {
        type Item = Result<Bytes, io::Error>;
        fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            if self.left == 0 {
                return Poll::Ready(None);
            }
            self.left -= 1;
            Poll::Ready(Some(Ok(Bytes::from(vec![0u8; CHUNK_BYTES]))))
        }
    }

    #[tokio::test]
    async fn the_executor_owns_a_lane_with_its_own_bound() {
        let git = GitExecutor::new(
            crate::ExecutorOptions::new()
                .max_in_flight(3)
                .max_concurrent_packs(5),
        );
        assert_eq!(git.serve_stats().max_concurrent, 5);
        assert_eq!(git.stats().max_in_flight, 3);
        git.close();
        let err = git
            .lane()
            .serve("t", None, far(), empty_body(), false, |_, _, _| Ok(()))
            .await
            .unwrap_err();
        assert!(matches!(err, GitError::Closed), "{err}");
    }
}
