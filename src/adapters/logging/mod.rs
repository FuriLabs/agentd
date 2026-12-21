//! Emit one local diagnostic per failed operation, before converting to a wire error.

use std::backtrace::{Backtrace, BacktraceStatus};
use std::error::Error;
use std::{fmt, io};

use super::providers::HttpError;
use super::storage::{StorageError, TranscriptError};
use crate::engine::ports::provider::ProviderError;

#[cfg(test)]
mod tests;

/// Keep the original cause and stack across the blocking-worker boundary.
#[derive(Debug)]
pub struct TracedError {
    cause: Box<dyn Error + Send + Sync>,
    trace: Backtrace,
}

impl TracedError {
    pub(crate) fn capture(error: impl Error + Send + Sync + 'static) -> Self {
        Self {
            cause: Box::new(error),
            trace: if ErrorReport::enabled() {
                Backtrace::capture()
            } else {
                Backtrace::disabled()
            },
        }
    }
}

impl From<io::Error> for TracedError {
    fn from(error: io::Error) -> Self {
        Self::capture(error)
    }
}

impl From<zbus::Error> for TracedError {
    fn from(error: zbus::Error) -> Self {
        Self::capture(error)
    }
}

impl fmt::Display for TracedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Custom error strings may contain user data. Only render OS-provided descriptions.
        let io_error = self.cause.downcast_ref::<io::Error>();
        let bus_error = self.cause.downcast_ref::<zbus::Error>();
        if let Some(error) = io_error.or_else(|| match bus_error {
            Some(zbus::Error::InputOutput(error)) => Some(error.as_ref()),
            _ => None,
        }) {
            return match error.raw_os_error() {
                Some(code) => io::Error::from_raw_os_error(code).fmt(f),
                None => error.kind().fmt(f),
            };
        }
        f.write_str(match bus_error {
            Some(zbus::Error::NameTaken) => "bus name already taken",
            Some(zbus::Error::Address(_)) => "invalid bus address",
            Some(zbus::Error::Handshake(_)) => "bus handshake failed",
            Some(_) => "D-Bus operation failed",
            None => "internal operation failed",
        })
    }
}

impl Error for TracedError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.cause.as_ref())
    }
}

pub(crate) struct ErrorReport {
    message: String,
}

impl ErrorReport {
    fn enabled() -> bool {
        !glib::log_writer_default_would_drop(
            glib::LogLevel::Debug,
            Some(crate::configs::LOG_DOMAIN),
        )
    }

    pub(crate) fn log(operation: &'static str, summary: &str, error: &(dyn Error + 'static)) {
        if Self::enabled() {
            Self::from_error(operation, summary, error).emit();
        }
    }

    /// The failure was detected and handled in the same stack frame.
    pub(crate) fn log_here(operation: &'static str, summary: &str) {
        if Self::enabled() {
            let mut report = Self::new(operation, summary);
            report.append_trace(&Backtrace::capture());
            report.emit();
        }
    }

    fn new(operation: &str, summary: &str) -> Self {
        Self {
            message: format!("{operation}: {summary}"),
        }
    }

    fn from_error(operation: &str, summary: &str, error: &(dyn Error + 'static)) -> Self {
        let mut report = Self::new(operation, summary);
        let mut current = Some(error);
        while let Some(cause) = current {
            // JSON, HTTP and D-Bus sources can include private payloads.
            if let Some(traced) = cause.downcast_ref::<TracedError>() {
                if traced.cause.is::<io::Error>() || traced.cause.is::<zbus::Error>() {
                    report.append_detail(&traced.to_string());
                }
                report.append_trace(&traced.trace);
                break;
            }
            if let Some(ProviderError::HttpStatus(status)) = cause.downcast_ref::<ProviderError>() {
                report.append_detail(&format!("HTTP status {status}"));
            }
            if cause.is::<HttpError>()
                || cause.is::<StorageError>()
                || cause.is::<TranscriptError>()
            {
                report.append_detail(&cause.to_string());
            }
            current = cause.source();
        }
        report
    }

    fn append_detail(&mut self, detail: &str) {
        if !self.message.ends_with(detail) {
            self.message.push_str("\n  Caused by: ");
            self.message.push_str(detail);
        }
    }

    fn append_trace(&mut self, trace: &Backtrace) {
        if trace.status() == BacktraceStatus::Captured {
            self.message.push_str("\nStack backtrace:\n");
            self.message.push_str(&trace.to_string());
        }
    }

    fn emit(self) {
        glib::g_debug!(crate::configs::LOG_DOMAIN, "{}", self.message);
    }
}
