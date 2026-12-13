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
    let filter = EnvFilter::try_new(&settings.level).map_err(|e| LoggingError::InvalidLevel {
        level: settings.level.clone(),
        reason: e.to_string(),
    })?;
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal());
    let result = match settings.format {
        LogFormat::Text => builder.try_init(),
        LogFormat::Json => builder.json().try_init(),
    };
    // An already installed subscriber is not an error.
    drop(result);
    Ok(())
}
