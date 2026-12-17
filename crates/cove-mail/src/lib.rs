//! Outgoing e-mail (E13.3). Developer documentation: `docs/dev/mail.md`.
//!
//! - [`Message`]: one e-mail for one recipient, as the services render it: subject, text and HTML body and
//!   the headers that matter (`Message-ID`, `In-Reply-To`, `References`, `List-Unsubscribe`).
//! - [`Mailer`]: delivers it, over SMTP ([`SmtpSettings`]: STARTTLS or implicit TLS, `PLAIN` and `LOGIN`
//!   authentication, rustls with the system trust store) or into the log and a directory for development
//!   ([`Transport::Log`]).
//! - [`SendError`]: whether a failed delivery is worth retrying ([`SendError::Temporary`]: the server is
//!   unreachable, answered 4xx, a TLS or timeout problem) or not ([`SendError::Permanent`]: 5xx such as a
//!   refused login or recipient, a message that cannot be built).
//!
//! There is deliberately **no sendmail transport**: it would start a child process, which the server never
//! does (`docs/concept/11-risks-and-open-questions.md`). The crate depends on no other workspace crate.
//! Passwords are held in a [`Secret`] that never prints; error texts never contain them.

use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use lettre::message::header::{ContentType, Header, HeaderName, HeaderValue};
use lettre::message::{Mailbox, MultiPart, SinglePart};
use lettre::transport::smtp::authentication::{Credentials, Mechanism};
use lettre::transport::smtp::client::{Tls, TlsParameters};
use lettre::transport::smtp::extension::ClientId;
use lettre::{AsyncSmtpTransport, AsyncTransport, Tokio1Executor};

/// A password or key: prints as `***`, has no `Display`.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    /// Wraps a secret.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The secret itself; only for handing it to the server.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

/// How the connection to the SMTP server is secured.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Security {
    /// Plain connection, upgraded with `STARTTLS`; refused when the server does not offer it. Port 587.
    #[default]
    StartTls,
    /// TLS from the first byte (SMTPS). Port 465.
    Tls,
    /// No encryption (a local relay, tests). Port 25.
    None,
}

impl Security {
    /// The port this mode usually uses.
    pub fn default_port(self) -> u16 {
        match self {
            Security::StartTls => 587,
            Security::Tls => 465,
            Security::None => 25,
        }
    }
}

/// The SMTP server and how to talk to it.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct SmtpSettings {
    /// Host name (or address) of the server; also the name its certificate must have.
    pub host: String,
    /// Port; 0 takes [`Security::default_port`].
    pub port: u16,
    /// How the connection is secured.
    pub security: Security,
    /// User name and password for `AUTH PLAIN` / `AUTH LOGIN`; `None` sends without logging in.
    pub credentials: Option<(String, Secret)>,
    /// The name sent in `EHLO`; `None`: this machine's host name.
    pub helo_name: Option<String>,
    /// Longest wait for connecting and for each answer.
    pub timeout: Duration,
    /// Accept a certificate that does not verify (self-signed, wrong name). Dangerous: it removes the
    /// protection TLS gives against a man in the middle.
    pub accept_invalid_certs: bool,
}

impl SmtpSettings {
    /// Settings for `host` with the defaults: STARTTLS, no login, 30 seconds.
    pub fn new(host: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            port: 0,
            security: Security::StartTls,
            credentials: None,
            helo_name: None,
            timeout: Duration::from_secs(30),
            accept_invalid_certs: false,
        }
    }

    fn effective_port(&self) -> u16 {
        if self.port == 0 {
            self.security.default_port()
        } else {
            self.port
        }
    }
}

/// Where messages go.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum Transport {
    /// Over SMTP.
    Smtp(SmtpSettings),
    /// Into the log and, when `dir` is set, as `.eml` files in that directory (development).
    Log {
        /// The directory for the files; it is created when missing.
        dir: Option<PathBuf>,
    },
}

/// Settings of a [`Mailer`].
#[derive(Clone, Debug)]
pub struct MailerConfig {
    /// The sender address, `noreply@example.org` or `Name <noreply@example.org>`.
    pub from: String,
    /// The transport.
    pub transport: Transport,
}

/// Why a [`Mailer`] cannot be made.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The sender address is not an address.
    #[error("the sender address `{0}` is not a valid e-mail address")]
    From(String),
    /// The SMTP host is empty.
    #[error("no SMTP host is configured")]
    NoHost,
    /// TLS could not be set up.
    #[error("cannot set up TLS for {host}: {reason}")]
    Tls {
        /// The host.
        host: String,
        /// What failed.
        reason: String,
    },
}

/// A failed delivery.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SendError {
    /// Trying again later may work: unreachable server, timeout, TLS or STARTTLS failure, an answer 4xx.
    #[error("{0}")]
    Temporary(String),
    /// Trying again cannot work without a change: an answer 5xx (refused login, sender or recipient), an
    /// address or message that cannot be built.
    #[error("{0}")]
    Permanent(String),
}

/// One message for one recipient.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Message {
    /// The recipient address. It is the only address in the headers besides the sender.
    pub to: String,
    /// The subject (any text; encoded as needed).
    pub subject: String,
    /// The plain-text body.
    pub text: String,
    /// The HTML body; with it the message is `multipart/alternative`.
    pub html: Option<String>,
    /// `Message-ID`, with the angle brackets: `<id@host>`.
    pub message_id: Option<String>,
    /// `In-Reply-To`, with the angle brackets.
    pub in_reply_to: Option<String>,
    /// `References`, each with the angle brackets, oldest first.
    pub references: Vec<String>,
    /// The URL of `List-Unsubscribe` (https). With [`list_unsubscribe_one_click`](Self::list_unsubscribe_one_click)
    /// the message also carries `List-Unsubscribe-Post: List-Unsubscribe=One-Click` (RFC 8058).
    pub list_unsubscribe: Option<String>,
    /// Mark the unsubscribe link as one-click.
    pub list_unsubscribe_one_click: bool,
    /// Mark the message as automatically generated (`Auto-Submitted: auto-generated`), so auto-replies
    /// stay away.
    pub auto_submitted: bool,
    /// `Reply-To` (E13.8: the signed reply address of a notification).
    pub reply_to: Option<String>,
}

impl Message {
    /// A message with the three required parts.
    pub fn new(to: impl Into<String>, subject: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            to: to.into(),
            subject: subject.into(),
            text: text.into(),
            ..Self::default()
        }
    }
}

macro_rules! raw_header {
    ($ty:ident, $name:literal) => {
        #[derive(Clone, Debug)]
        struct $ty(String);

        impl Header for $ty {
            fn name() -> HeaderName {
                HeaderName::new_from_ascii_str($name)
            }

            fn parse(s: &str) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
                Ok(Self(s.to_owned()))
            }

            fn display(&self) -> HeaderValue {
                HeaderValue::new(Self::name(), self.0.clone())
            }
        }
    };
}

raw_header!(ListUnsubscribe, "List-Unsubscribe");
raw_header!(ListUnsubscribePost, "List-Unsubscribe-Post");
raw_header!(AutoSubmitted, "Auto-Submitted");

/// Whether `text` can stand inside a header as given: no line breaks, no angle bracket that would end the
/// URL or id early.
fn header_safe(text: &str) -> bool {
    !text.chars().any(|c| c.is_control() || c == '<' || c == '>') && !text.is_empty()
}

fn build(from: &Mailbox, message: &Message) -> Result<lettre::Message, SendError> {
    let to: Mailbox = message
        .to
        .parse()
        .map_err(|_| SendError::Permanent("the recipient address is not valid".to_owned()))?;
    let mut builder = lettre::Message::builder()
        .from(from.clone())
        .to(to)
        .subject(message.subject.replace(['\r', '\n'], " "));
    let id_header = |text: &str| -> Result<String, SendError> {
        let inner = text.trim_start_matches('<').trim_end_matches('>');
        if header_safe(inner) && !inner.contains(char::is_whitespace) {
            Ok(format!("<{inner}>"))
        } else {
            Err(SendError::Permanent("a message id is not valid".to_owned()))
        }
    };
    if let Some(id) = &message.message_id {
        builder = builder.message_id(Some(id_header(id)?));
    }
    if let Some(id) = &message.in_reply_to {
        builder = builder.in_reply_to(id_header(id)?);
    }
    if !message.references.is_empty() {
        let ids = message
            .references
            .iter()
            .map(|id| id_header(id))
            .collect::<Result<Vec<_>, _>>()?;
        builder = builder.references(ids.join(" "));
    }
    if let Some(url) = &message.list_unsubscribe {
        if !header_safe(url) || url.contains(char::is_whitespace) {
            return Err(SendError::Permanent(
                "the unsubscribe URL is not valid".to_owned(),
            ));
        }
        builder = builder.header(ListUnsubscribe(format!("<{url}>")));
        if message.list_unsubscribe_one_click {
            builder = builder.header(ListUnsubscribePost("List-Unsubscribe=One-Click".to_owned()));
        }
    }
    if let Some(address) = &message.reply_to {
        let mailbox: Mailbox = address
            .parse()
            .map_err(|_| SendError::Permanent("the reply address is not valid".to_owned()))?;
        builder = builder.reply_to(mailbox);
    }
    if message.auto_submitted {
        builder = builder.header(AutoSubmitted("auto-generated".to_owned()));
    }
    let built = match &message.html {
        Some(html) => builder.multipart(MultiPart::alternative_plain_html(
            message.text.clone(),
            html.clone(),
        )),
        None => builder.singlepart(
            SinglePart::builder()
                .header(ContentType::TEXT_PLAIN)
                .body(message.text.clone()),
        ),
    };
    built.map_err(|e| SendError::Permanent(format!("the message cannot be built: {e}")))
}

enum Backend {
    Smtp(Box<AsyncSmtpTransport<Tokio1Executor>>, String),
    Log { dir: Option<PathBuf> },
}

/// Delivers messages. Cheap to build; holds no connection (each delivery connects, which keeps a mailer
/// that is used a few times an hour free of idle-connection problems).
pub struct Mailer {
    from: Mailbox,
    backend: Backend,
    counter: AtomicU64,
}

impl fmt::Debug for Mailer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match &self.backend {
            Backend::Smtp(_, target) => format!("smtp {target}"),
            Backend::Log { .. } => "log".to_owned(),
        };
        f.debug_struct("Mailer")
            .field("transport", &kind)
            .finish_non_exhaustive()
    }
}

impl Mailer {
    /// Makes a mailer.
    pub fn new(config: &MailerConfig) -> Result<Self, ConfigError> {
        let from: Mailbox = config
            .from
            .parse()
            .map_err(|_| ConfigError::From(config.from.clone()))?;
        let backend = match &config.transport {
            Transport::Log { dir } => Backend::Log { dir: dir.clone() },
            Transport::Smtp(smtp) => {
                if smtp.host.trim().is_empty() {
                    return Err(ConfigError::NoHost);
                }
                let tls_error = |e: lettre::transport::smtp::Error| ConfigError::Tls {
                    host: smtp.host.clone(),
                    reason: e.to_string(),
                };
                let params = || {
                    TlsParameters::builder(smtp.host.clone())
                        .dangerous_accept_invalid_certs(smtp.accept_invalid_certs)
                        .build_rustls()
                };
                let tls = match smtp.security {
                    Security::StartTls => Tls::Required(params().map_err(tls_error)?),
                    Security::Tls => Tls::Wrapper(params().map_err(tls_error)?),
                    Security::None => Tls::None,
                };
                let mut builder = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(smtp.host.clone())
                    .port(smtp.effective_port())
                    .tls(tls)
                    .timeout(Some(smtp.timeout));
                if let Some((user, password)) = &smtp.credentials {
                    builder = builder
                        .credentials(Credentials::new(user.clone(), password.expose().to_owned()))
                        .authentication(vec![Mechanism::Plain, Mechanism::Login]);
                }
                if let Some(name) = &smtp.helo_name {
                    builder = builder.hello_name(ClientId::Domain(name.clone()));
                }
                let target = format!("{}:{}", smtp.host, smtp.effective_port());
                Backend::Smtp(Box::new(builder.build()), target)
            }
        };
        Ok(Self {
            from,
            backend,
            counter: AtomicU64::new(0),
        })
    }

    /// Delivers `message`.
    pub async fn send(&self, message: &Message) -> Result<(), SendError> {
        let built = build(&self.from, message)?;
        match &self.backend {
            Backend::Smtp(transport, target) => match transport.send(built).await {
                Ok(_) => {
                    tracing::debug!(smtp = %target, "mail delivered");
                    Ok(())
                }
                Err(error) => Err(classify(&error)),
            },
            Backend::Log { dir } => {
                let raw = built.formatted();
                tracing::info!(
                    to = %message.to,
                    subject = %message.subject,
                    message = %String::from_utf8_lossy(&raw),
                    "mail (log transport)"
                );
                if let Some(dir) = dir {
                    let n = self.counter.fetch_add(1, Ordering::Relaxed);
                    let stamp = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_millis());
                    let file = dir.join(format!("{stamp}-{n:04}.eml"));
                    let write = async {
                        tokio::fs::create_dir_all(dir).await?;
                        tokio::fs::write(&file, &raw).await
                    };
                    write
                        .await
                        .map_err(|e| SendError::Temporary(format!("cannot write the mail file: {e}")))?;
                }
                Ok(())
            }
        }
    }
}

/// What an SMTP server said to a login attempt ([`check_login`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginAnswer {
    /// The connection works and, with credentials, the server accepted them.
    Accepted,
    /// The server refused the credentials (`535`, `534`, `538`).
    Refused,
}

/// Connects to the server of `smtp`, secures the connection as it asks, says `EHLO` and, when `smtp` has
/// credentials, logs in with `AUTH PLAIN` or `AUTH LOGIN`. No message is sent. Used to let an SMTP server
/// decide whether a login and password are right (the SMTP authentication source).
///
/// # Errors
/// [`SendError`] for everything but a refused login: an unreachable server, a failed TLS handshake, a server
/// without `STARTTLS` where it is required, a timeout.
pub async fn check_login(smtp: &SmtpSettings) -> Result<LoginAnswer, SendError> {
    if smtp.host.trim().is_empty() {
        return Err(SendError::Permanent("no SMTP host is configured".into()));
    }
    let tls_error = |e: lettre::transport::smtp::Error| SendError::Temporary(redact(&e.to_string()));
    let params = || {
        TlsParameters::builder(smtp.host.clone())
            .dangerous_accept_invalid_certs(smtp.accept_invalid_certs)
            .build_rustls()
    };
    let tls = match smtp.security {
        Security::StartTls => Tls::Required(params().map_err(tls_error)?),
        Security::Tls => Tls::Wrapper(params().map_err(tls_error)?),
        Security::None => Tls::None,
    };
    let mut builder = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(smtp.host.clone())
        .port(smtp.effective_port())
        .tls(tls)
        .timeout(Some(smtp.timeout));
    if let Some((user, password)) = &smtp.credentials {
        builder = builder
            .credentials(Credentials::new(user.clone(), password.expose().to_owned()))
            .authentication(vec![Mechanism::Plain, Mechanism::Login]);
    }
    if let Some(name) = &smtp.helo_name {
        builder = builder.hello_name(ClientId::Domain(name.clone()));
    }
    let transport: AsyncSmtpTransport<Tokio1Executor> = builder.build();
    match transport.test_connection().await {
        Ok(_) => Ok(LoginAnswer::Accepted),
        Err(error) => {
            let refused = error.is_permanent()
                && error
                    .status()
                    .is_some_and(|code| matches!(code.to_string().as_str(), "535" | "534" | "538"));
            if refused {
                Ok(LoginAnswer::Refused)
            } else {
                Err(classify(&error))
            }
        }
    }
}

/// Retryable or not, from the error lettre reports.
fn classify(error: &lettre::transport::smtp::Error) -> SendError {
    let text = redact(&error.to_string());
    if error.is_permanent() {
        SendError::Permanent(text)
    } else {
        // Transient answers, connection and TLS failures, timeouts, a server without STARTTLS.
        SendError::Temporary(text)
    }
}

/// Error texts come from the server or the library; keep them to one short line.
fn redact(text: &str) -> String {
    let line: String = text.lines().next().unwrap_or("").chars().take(300).collect();
    if line.is_empty() {
        "the mail server refused the message".to_owned()
    } else {
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from() -> Mailbox {
        "Forge <noreply@example.org>".parse().unwrap()
    }

    #[test]
    fn a_message_has_its_threading_and_unsubscribe_headers() {
        let mut m = Message::new("ann@example.org", "Hello \u{e4}", "text");
        m.html = Some("<p>html</p>".into());
        m.message_id = Some("<b@x>".into());
        m.in_reply_to = Some("<a@x>".into());
        m.references = vec!["<a@x>".into()];
        m.list_unsubscribe = Some("https://x/u?t=1".into());
        m.list_unsubscribe_one_click = true;
        m.auto_submitted = true;
        let raw = String::from_utf8(build(&from(), &m).unwrap().formatted()).unwrap();
        for needle in [
            "Message-ID: <b@x>",
            "In-Reply-To: <a@x>",
            "References: <a@x>",
            "List-Unsubscribe: <https://x/u?t=1>",
            "List-Unsubscribe-Post: List-Unsubscribe=One-Click",
            "Auto-Submitted: auto-generated",
            "multipart/alternative",
        ] {
            assert!(raw.contains(needle), "{needle} missing in {raw}");
        }
    }

    #[test]
    fn header_injection_is_refused() {
        let mut m = Message::new("ann@example.org", "s", "t");
        m.list_unsubscribe = Some("https://x/\r\nBcc: x@y".into());
        assert!(matches!(build(&from(), &m), Err(SendError::Permanent(_))));
        let mut m = Message::new("ann@example.org", "s", "t");
        m.message_id = Some("<a b@x>".into());
        assert!(matches!(build(&from(), &m), Err(SendError::Permanent(_))));
        let m = Message::new("not an address", "s", "t");
        assert!(matches!(build(&from(), &m), Err(SendError::Permanent(_))));
        // A subject with a line break cannot start a header.
        let m = Message::new("ann@example.org", "a\r\nBcc: x@y", "t");
        let raw = String::from_utf8(build(&from(), &m).unwrap().formatted()).unwrap();
        assert!(!raw.contains("\r\nBcc:"));
    }

    #[test]
    fn the_secret_never_prints() {
        assert_eq!(format!("{:?}", Secret::new("hunter2")), "Secret(***)");
        let settings = SmtpSettings {
            credentials: Some(("u".into(), Secret::new("hunter2"))),
            ..SmtpSettings::new("h")
        };
        assert!(!format!("{settings:?}").contains("hunter2"));
    }

    #[test]
    fn configuration_errors_are_named() {
        let bad = MailerConfig {
            from: "nobody".into(),
            transport: Transport::Log { dir: None },
        };
        assert!(matches!(Mailer::new(&bad), Err(ConfigError::From(_))));
        let no_host = MailerConfig {
            from: "a@b.org".into(),
            transport: Transport::Smtp(SmtpSettings::new(" ")),
        };
        assert!(matches!(Mailer::new(&no_host), Err(ConfigError::NoHost)));
    }

    #[tokio::test]
    async fn the_log_transport_writes_files() {
        let dir = std::env::temp_dir().join(format!("cove-mail-log-{}", std::process::id()));
        let mailer = Mailer::new(&MailerConfig {
            from: "a@b.org".into(),
            transport: Transport::Log {
                dir: Some(dir.clone()),
            },
        })
        .unwrap();
        mailer.send(&Message::new("c@d.org", "Hi", "Body")).await.unwrap();
        let files: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
        assert_eq!(files.len(), 1);
        let text = std::fs::read_to_string(files[0].as_ref().unwrap().path()).unwrap();
        assert!(text.contains("Subject: Hi") && text.contains("Body"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
