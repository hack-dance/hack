//! Keep Docker diagnostics out of the CLI result. Usage errors carry
//! command help in text mode and an E_USAGE envelope in JSON mode.
use crate::{output::stream, process::interrupted_exit};
use std::{io, process::ExitCode, sync::atomic::AtomicUsize};

#[derive(Debug)]
pub(super) enum Error {
    Closed(&'static str, &'static str),
    Compose(String),
    Reported(&'static str, String),
    Usage(String),
    EnvironmentSize {
        message: String,
        detail: serde_json::Value,
    },
    Prerequisite {
        code: &'static str,
        message: String,
        detail: Option<serde_json::Value>,
    },
    Lifecycle {
        code: &'static str,
        message: String,
        detail: serde_json::Value,
        exit: i32,
    },
}

pub(super) struct Report<'a> {
    pub code: &'static str,
    pub message: &'a str,
    pub detail: Option<&'a serde_json::Value>,
    pub exit: ExitCode,
}

impl Error {
    pub fn compose(message: &'static str) -> Self {
        Self::Closed("E_COMPOSE_FAILED", message)
    }

    pub fn report(&self) -> Report<'_> {
        let (code, message, detail, exit) = match self {
            Self::Closed(code, message) => (*code, *message, None, 1),
            Self::Reported(code, message) => (*code, message.as_str(), None, 1),
            Self::Compose(message) => ("E_COMPOSE_FAILED", message.as_str(), None, 1),
            Self::Usage(message) => ("E_USAGE", message.as_str(), None, 1),
            Self::EnvironmentSize { message, detail } => {
                ("E_ENV_TOO_LARGE", message.as_str(), Some(detail), 1)
            }
            Self::Prerequisite {
                code,
                message,
                detail,
            } => (*code, message.as_str(), detail.as_ref(), 1),
            Self::Lifecycle {
                code,
                message,
                detail,
                exit,
            } => (
                *code,
                message.as_str(),
                (!detail.is_null()).then_some(detail),
                *exit,
            ),
        };
        Report {
            code,
            message,
            detail,
            exit: ExitCode::from(u8::try_from(exit).unwrap_or(1)),
        }
    }

    pub fn show(self, json: bool, path: &str, signal: &AtomicUsize) -> io::Result<ExitCode> {
        if matches!(
            self,
            Self::Prerequisite {
                code: "E_CANCELLED",
                ..
            }
        ) {
            signal.swap(0, std::sync::atomic::Ordering::Relaxed);
        } else if let Some(code) = interrupted_exit(signal) {
            return Ok(code);
        }
        let Report {
            code,
            message,
            detail,
            exit,
        } = self.report();
        if json {
            stream::failure(code, message, detail, signal)?;
        } else {
            let diagnostic = match self {
                Self::Usage(_) => format!("ERROR: {message}\nSee `hack {path} --help` for usage."),
                Self::Lifecycle { .. } => format!("ERROR: {message}"),
                Self::Prerequisite { .. } => message.to_string(),
                _ => format!("ERROR: {code}: {message}"),
            };
            if !diagnostic.is_empty() {
                stream::line(io::stderr(), &diagnostic, signal)?;
            }
        }
        Ok(interrupted_exit(signal).unwrap_or(exit))
    }
}
