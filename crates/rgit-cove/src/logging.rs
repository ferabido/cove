//! Structured logging with tracing, as text or JSON (E01.9).

use std::io::IsTerminal;

use crate::config::{LogFormat, LogSettings};
use tracing_subscriber::EnvFilter;

/// Why logging could not be set up.
#[derive(Debug, thiserror::Error)]
pub enum LoggingError {
    /// `log.level` is not a valid filter.
    #[error("invalid log level filter {level:?}: {reason}")]
    InvalidLevel {
        /// The filter as configured.
        level: String,
        /// What the parser objected to.
        reason: String,
    },
}

/// Installs the global tracing subscriber (output to stderr) with the filter and format of `settings`.
/// Text lines are coloured only when stderr is a terminal.
///
/// Calling it again is harmless: when a subscriber is already installed the call keeps it and returns `Ok`.
pub fn init(settings: &LogSettings) -> Result<(), LoggingError> {
    use tracing_subscriber::Layer as _;
    use tracing_subscriber::layer::SubscriberExt as _;
    use tracing_subscriber::util::SubscriberInitExt as _;

    let filter = EnvFilter::try_new(&settings.level).map_err(|e| LoggingError::InvalidLevel {
        level: settings.level.clone(),
        reason: e.to_string(),
    })?;
    let output = match settings.format {
        LogFormat::Text => tracing_subscriber::fmt::layer()
            .with_writer(std::io::stderr)
            .with_ansi(std::io::stderr().is_terminal())
            .with_filter(filter)
            .boxed(),
        LogFormat::Json => tracing_subscriber::fmt::layer()
            .json()
            .with_writer(std::io::stderr)
            .with_filter(filter)
            .boxed(),
    };
    // The recent entries for the administration pages (E14.13): info and above, whatever the filter says.
    let ring = RingLayer.with_filter(tracing_subscriber::filter::LevelFilter::INFO);
    let result = tracing_subscriber::registry().with(output).with(ring).try_init();
    // An already installed subscriber is not an error.
    drop(result);
    Ok(())
}

/// Copies events into the ring of recent entries ([`cove_core::system::LogBuffer`]).
struct RingLayer;

#[derive(Default)]
struct MessageVisitor {
    message: String,
    fields: Vec<String>,
}

impl tracing::field::Visit for MessageVisitor {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{value:?}");
        } else {
            self.fields.push(format!("{}={value:?}", field.name()));
        }
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for RingLayer {
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: tracing_subscriber::layer::Context<'_, S>) {
        use cove_core::system::{LogBuffer, LogEntry, LogLevel};
        let meta = event.metadata();
        let level = match *meta.level() {
            tracing::Level::ERROR => LogLevel::Error,
            tracing::Level::WARN => LogLevel::Warn,
            _ => LogLevel::Info,
        };
        let mut visitor = MessageVisitor::default();
        event.record(&mut visitor);
        let mut message = visitor.message;
        for field in visitor.fields {
            if !message.is_empty() {
                message.push(' ');
            }
            message.push_str(&field);
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
        LogBuffer::global().push(LogEntry {
            at: cove_core::Timestamp::from_unix_millis(now),
            level,
            target: meta.target().to_owned(),
            message,
        });
    }
}
