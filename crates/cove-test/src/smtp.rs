//! An in-process SMTP server that records what it receives (E13.3): the "mail catcher" of the tests, with no
//! container. It speaks enough of RFC 5321 for the mailer and the notification mails: `EHLO`, `STARTTLS`,
//! `AUTH PLAIN` and `AUTH LOGIN`, `MAIL`, `RCPT`, `DATA`, `RSET`, `NOOP`, `QUIT`, with TLS on request
//! (STARTTLS or from the first byte, with a self-signed certificate for `localhost` and `127.0.0.1`: the
//! mailer under test must be told to accept it, or the verification failure can be tested).
//!
//! ```no_run
//! # async fn example() {
//! let sink = cove_test::smtp::SmtpSink::start(Default::default()).await;
//! // ... point `mail.host` / `mail.port` at `sink.port()`, run the code under test ...
//! let mails = sink.wait_for(1).await;
//! assert_eq!(mails[0].header("Subject").as_deref(), Some("Hello"));
//! # }
//! ```

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};

const CERT: &str = include_str!("smtp_test_cert.pem");
const KEY: &str = include_str!("smtp_test_key.pem");

/// How the sink behaves.
#[derive(Clone, Debug, Default)]
pub struct SinkOptions {
    /// Offer `STARTTLS`.
    pub starttls: bool,
    /// Speak TLS from the first byte.
    pub implicit_tls: bool,
    /// Require `AUTH` with this user and password before `MAIL` (offered as PLAIN and LOGIN).
    pub auth: Option<(String, String)>,
    /// Offer `AUTH` only after TLS (as real servers do); with `auth` set and no TLS the login is refused
    /// by not being offered.
    pub auth_only_over_tls: bool,
    /// Answer `DATA` after the message with this reply instead of `250` (for example `451 try later` or
    /// `554 rejected`); the message is not recorded.
    pub data_reply: Option<(u16, String)>,
    /// Answer `RCPT TO` with this reply instead of `250`.
    pub rcpt_reply: Option<(u16, String)>,
}

/// A message the sink accepted.
#[derive(Clone, Debug)]
pub struct Received {
    /// The envelope sender.
    pub mail_from: String,
    /// The envelope recipients.
    pub rcpt_to: Vec<String>,
    /// The message as sent: headers, an empty line, the body (dot-unstuffed, `\r\n` line ends).
    pub data: String,
    /// The user that logged in, if any.
    pub authenticated_as: Option<String>,
    /// Whether the connection was encrypted.
    pub tls: bool,
}

impl Received {
    /// The unfolded value of the first header called `name` (case-insensitive).
    pub fn header(&self, name: &str) -> Option<String> {
        self.headers(name).into_iter().next()
    }

    /// The values of every header called `name`.
    pub fn headers(&self, name: &str) -> Vec<String> {
        let head = self.data.split("\r\n\r\n").next().unwrap_or("");
        let mut out: Vec<String> = Vec::new();
        let mut current: Option<(String, String)> = None;
        for line in head.split("\r\n") {
            if line.starts_with(' ') || line.starts_with('\t') {
                if let Some((_, value)) = current.as_mut() {
                    value.push(' ');
                    value.push_str(line.trim());
                }
                continue;
            }
            if let Some((n, v)) = current.take()
                && n.eq_ignore_ascii_case(name)
            {
                out.push(v);
            }
            if let Some((n, v)) = line.split_once(':') {
                current = Some((n.to_owned(), v.trim().to_owned()));
            }
        }
        if let Some((n, v)) = current
            && n.eq_ignore_ascii_case(name)
        {
            out.push(v);
        }
        out
    }

    /// Everything after the headers.
    pub fn body(&self) -> &str {
        self.data.split_once("\r\n\r\n").map_or("", |(_, body)| body)
    }

    /// The decoded plain-text part: the `text/plain` part of a multipart message or the whole body, with
    /// quoted-printable undone.
    pub fn text(&self) -> String {
        let body = self.body();
        let part = body
            .split("\r\n--")
            .find(|part| part.to_ascii_lowercase().contains("content-type: text/plain"))
            .map_or(body, |part| part.split_once("\r\n\r\n").map_or(part, |(_, b)| b));
        decode_quoted_printable(part)
    }

    /// The decoded `text/html` part, if any.
    pub fn html(&self) -> Option<String> {
        self.body()
            .split("\r\n--")
            .find(|part| part.to_ascii_lowercase().contains("content-type: text/html"))
            .map(|part| decode_quoted_printable(part.split_once("\r\n\r\n").map_or(part, |(_, b)| b)))
    }
}

fn decode_quoted_printable(text: &str) -> String {
    let mut bytes = Vec::new();
    let raw = text.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'=' {
            if raw.get(i + 1..i + 3) == Some(b"\r\n") {
                i += 3;
                continue;
            }
            if let Some(hex) = raw.get(i + 1..i + 3)
                && let Ok(byte) = u8::from_str_radix(&String::from_utf8_lossy(hex), 16)
            {
                bytes.push(byte);
                i += 3;
                continue;
            }
        }
        bytes.push(raw[i]);
        i += 1;
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[derive(Default)]
struct State {
    /// Replaces `SinkOptions::data_reply` while set (changed by `set_data_reply`).
    data_reply: Option<Option<(u16, String)>>,
    received: Vec<Received>,
    connections: u64,
    logins_refused: u64,
}

/// The running sink. It stops when dropped.
pub struct SmtpSink {
    addr: SocketAddr,
    state: Arc<Mutex<State>>,
    task: JoinHandle<()>,
}

impl Drop for SmtpSink {
    fn drop(&mut self) {
        self.task.abort();
    }
}

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

#[allow(deprecated)]
fn acceptor() -> TlsAcceptor {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(CERT.as_bytes())
        .collect::<Result<_, _>>()
        .expect("the test certificate parses");
    let key = PrivateKeyDer::from_pem_slice(KEY.as_bytes()).expect("the test key parses");
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let config = tokio_rustls::rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("the protocol versions")
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .expect("the test certificate fits its key");
    TlsAcceptor::from(Arc::new(config))
}

impl SmtpSink {
    /// Starts a sink on a free port of `127.0.0.1`.
    pub async fn start(options: SinkOptions) -> SmtpSink {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the SMTP sink");
        let addr = listener.local_addr().expect("the sink's address");
        let state = Arc::new(Mutex::new(State::default()));
        let shared = Arc::clone(&state);
        let acceptor = acceptor();
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                shared.lock().unwrap().connections += 1;
                let (state, options, acceptor) = (Arc::clone(&shared), options.clone(), acceptor.clone());
                tokio::spawn(async move {
                    let _ = session(stream, state, options, acceptor).await;
                });
            }
        });
        SmtpSink { addr, state, task }
    }

    /// The port to configure as `mail.port`.
    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// Every message accepted so far.
    pub fn messages(&self) -> Vec<Received> {
        self.state.lock().unwrap().received.clone()
    }

    /// From now on answers `DATA` with `reply` (`None`: accepts), whatever the options said; for tests that
    /// make a server fail for a while and recover.
    pub fn set_data_reply(&self, reply: Option<(u16, String)>) {
        self.state.lock().unwrap().data_reply = Some(reply);
    }

    /// Connections made so far.
    pub fn connections(&self) -> u64 {
        self.state.lock().unwrap().connections
    }

    /// Logins refused so far.
    pub fn logins_refused(&self) -> u64 {
        self.state.lock().unwrap().logins_refused
    }

    /// Waits (at most 20 seconds) until `count` messages arrived and returns all of them.
    pub async fn wait_for(&self, count: usize) -> Vec<Received> {
        for _ in 0..800 {
            let messages = self.messages();
            if messages.len() >= count {
                return messages;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!(
            "the SMTP sink got {} message(s), expected {count}",
            self.messages().len()
        );
    }

    /// Asserts that no further message arrives within `wait`.
    pub async fn assert_no_more_than(&self, count: usize, wait: Duration) {
        tokio::time::sleep(wait).await;
        assert!(
            self.messages().len() <= count,
            "the SMTP sink got {} message(s), expected at most {count}",
            self.messages().len()
        );
    }
}

async fn reply(io: &mut BufReader<Box<dyn Io>>, text: &str) -> std::io::Result<()> {
    io.get_mut().write_all(format!("{text}\r\n").as_bytes()).await?;
    io.get_mut().flush().await
}

async fn line(io: &mut BufReader<Box<dyn Io>>) -> std::io::Result<Option<String>> {
    let mut text = String::new();
    if io.read_line(&mut text).await? == 0 {
        return Ok(None);
    }
    Ok(Some(text.trim_end_matches(['\r', '\n']).to_owned()))
}

fn b64_decode(text: &str) -> String {
    use base64ct::{Base64, Encoding};
    Base64::decode_vec(text.trim())
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .unwrap_or_default()
}

fn b64_encode(text: &str) -> String {
    use base64ct::{Base64, Encoding};
    Base64::encode_string(text.as_bytes())
}

async fn session(
    stream: TcpStream,
    state: Arc<Mutex<State>>,
    options: SinkOptions,
    acceptor: TlsAcceptor,
) -> std::io::Result<()> {
    let mut tls = false;
    let first: Box<dyn Io> = if options.implicit_tls {
        tls = true;
        Box::new(acceptor.accept(stream).await?)
    } else {
        Box::new(stream)
    };
    let mut io = BufReader::new(first);
    reply(&mut io, "220 sink.test ESMTP ready").await?;
    let mut user: Option<String> = None;
    let mut mail_from = String::new();
    let mut rcpt: Vec<String> = Vec::new();
    while let Some(command) = line(&mut io).await? {
        let upper = command.to_ascii_uppercase();
        if upper.starts_with("EHLO") || upper.starts_with("HELO") {
            let mut out = String::from("250-sink.test greets you\r\n250-8BITMIME\r\n250-SIZE 10485760");
            if options.starttls && !tls {
                out.push_str("\r\n250-STARTTLS");
            }
            if options.auth.is_some() && (tls || !options.auth_only_over_tls) {
                out.push_str("\r\n250-AUTH PLAIN LOGIN");
            }
            out.push_str("\r\n250 SMTPUTF8");
            reply(&mut io, &out).await?;
        } else if upper == "STARTTLS" && options.starttls && !tls {
            reply(&mut io, "220 go ahead").await?;
            let raw = io.into_inner();
            io = BufReader::new(Box::new(acceptor.accept(raw).await?));
            tls = true;
        } else if let Some(rest) = upper.strip_prefix("AUTH ") {
            let Some((expected_user, expected_password)) = options.auth.clone() else {
                reply(&mut io, "502 no authentication here").await?;
                continue;
            };
            let credentials = if rest.starts_with("PLAIN") {
                let initial = command["AUTH PLAIN".len()..].trim().to_owned();
                let encoded = if initial.is_empty() {
                    reply(&mut io, "334 ").await?;
                    line(&mut io).await?.unwrap_or_default()
                } else {
                    initial
                };
                let decoded = b64_decode(&encoded);
                let mut parts = decoded.split('\0');
                let _authzid = parts.next();
                (
                    parts.next().unwrap_or("").to_owned(),
                    parts.next().unwrap_or("").to_owned(),
                )
            } else if rest.starts_with("LOGIN") {
                reply(&mut io, &format!("334 {}", b64_encode("Username:"))).await?;
                let u = b64_decode(&line(&mut io).await?.unwrap_or_default());
                reply(&mut io, &format!("334 {}", b64_encode("Password:"))).await?;
                let p = b64_decode(&line(&mut io).await?.unwrap_or_default());
                (u, p)
            } else {
                reply(&mut io, "504 mechanism not supported").await?;
                continue;
            };
            if credentials == (expected_user.clone(), expected_password) {
                user = Some(expected_user);
                reply(&mut io, "235 2.7.0 authenticated").await?;
            } else {
                state.lock().unwrap().logins_refused += 1;
                reply(&mut io, "535 5.7.8 authentication credentials invalid").await?;
            }
        } else if upper.starts_with("MAIL FROM") {
            if options.auth.is_some() && user.is_none() {
                reply(&mut io, "530 5.7.0 authentication required").await?;
                continue;
            }
            mail_from = extract_address(&command);
            rcpt.clear();
            reply(&mut io, "250 ok").await?;
        } else if upper.starts_with("RCPT TO") {
            if let Some((code, text)) = &options.rcpt_reply {
                reply(&mut io, &format!("{code} {text}")).await?;
                continue;
            }
            rcpt.push(extract_address(&command));
            reply(&mut io, "250 ok").await?;
        } else if upper == "DATA" {
            reply(&mut io, "354 end with <CRLF>.<CRLF>").await?;
            let mut data = String::new();
            loop {
                let Some(l) = line(&mut io).await? else {
                    return Ok(());
                };
                if l == "." {
                    break;
                }
                data.push_str(l.strip_prefix('.').filter(|_| l.starts_with("..")).unwrap_or(&l));
                data.push_str("\r\n");
            }
            let data_reply = state
                .lock()
                .unwrap()
                .data_reply
                .clone()
                .unwrap_or_else(|| options.data_reply.clone());
            if let Some((code, text)) = data_reply {
                reply(&mut io, &format!("{code} {text}")).await?;
                continue;
            }
            // The headers end with an empty line; the message ends without the last line break.
            let data = data.strip_suffix("\r\n").unwrap_or(&data).to_owned();
            state.lock().unwrap().received.push(Received {
                mail_from: mail_from.clone(),
                rcpt_to: rcpt.clone(),
                data,
                authenticated_as: user.clone(),
                tls,
            });
            reply(&mut io, "250 2.0.0 queued").await?;
        } else if upper == "RSET" || upper == "NOOP" {
            reply(&mut io, "250 ok").await?;
        } else if upper == "QUIT" {
            reply(&mut io, "221 bye").await?;
            return Ok(());
        } else {
            reply(&mut io, "500 unknown command").await?;
        }
    }
    Ok(())
}

fn extract_address(command: &str) -> String {
    let start = command.find('<').map_or(0, |i| i + 1);
    let end = command.rfind('>').unwrap_or(command.len());
    command.get(start..end).unwrap_or("").to_owned()
}
