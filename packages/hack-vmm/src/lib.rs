//! Hack-owned VMM crate for Hack v5.1.
//!
//! This crate isolates four host-side VMM responsibilities behind typed Rust
//! boundaries with deterministic unit-test coverage and zero hypervisor spawns
//! during host tests:
//!
//! - [`krun`]: safe dynamic loader (`dlopen`/`dlsym`/`dlclose`) and mockable
//!   trait wrapper for the `libkrun` C ABI.
//! - [`config`]: typed elastic small-start VM configuration, strict boundary
//!   validation, and RAII-guarded context launcher.
//! - [`memory_controller`]: deterministic live memory return and elastic vCPU
//!   controller consuming `hack-vm-protocol` v2 `CAP_MEMORY` telemetry plus
//!   host memory pressure.
//! - [`power`]: deterministic idle freeze/thaw and post-thaw `CAP_POWER` clock
//!   synchronization state machine.

use std::{fmt, path::PathBuf};

pub mod config;
pub mod krun;
pub mod memory_controller;
pub mod power;

/// Package version of `hack-vmm`.
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Structured, inspectable error type for VMM loading, validation, and FFI calls.
#[derive(Debug)]
pub enum VmmError {
    /// A configuration or API argument failed boundary validation.
    InvalidInput {
        /// Logical field or parameter name.
        field: &'static str,
        /// Human-readable reason for rejection.
        reason: String,
    },
    /// A string argument passed to the C ABI contained an interior NUL byte.
    InteriorNul {
        /// Logical field or parameter name.
        field: &'static str,
    },
    /// Loading the dynamic `libkrun` shared library failed.
    LibraryLoad {
        /// Path supplied to `dlopen`.
        path: PathBuf,
        /// Diagnostic string returned by `dlerror` (or fallback message).
        reason: String,
    },
    /// A required or invoked optional `krun_*` symbol was not exported.
    MissingSymbol {
        /// Exact C symbol name.
        symbol: &'static str,
    },
    /// A `libkrun` C ABI function returned a negative status code.
    KrunCall {
        /// Exact C symbol name.
        symbol: &'static str,
        /// Negative return value from `libkrun`.
        code: i32,
    },
    /// A host filesystem or I/O operation failed.
    Io {
        /// High-level operation context.
        context: &'static str,
        /// Underlying OS I/O error.
        source: std::io::Error,
    },
    /// JSON parsing or serialization failed.
    Json {
        /// High-level operation context.
        context: &'static str,
        /// Parser or serializer message.
        reason: String,
    },
}

impl VmmError {
    /// Construct an [`VmmError::InvalidInput`] error.
    pub fn invalid_input(field: &'static str, reason: impl Into<String>) -> Self {
        Self::InvalidInput {
            field,
            reason: reason.into(),
        }
    }
}

impl fmt::Display for VmmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput { field, reason } => {
                write!(f, "invalid VMM input for '{field}': {reason}")
            }
            Self::InteriorNul { field } => {
                write!(f, "invalid interior NUL byte in '{field}'")
            }
            Self::LibraryLoad { path, reason } => {
                write!(
                    f,
                    "failed to load libkrun from '{}': {reason}",
                    path.display()
                )
            }
            Self::MissingSymbol { symbol } => {
                write!(f, "libkrun library does not export symbol '{symbol}'")
            }
            Self::KrunCall { symbol, code } => {
                write!(f, "libkrun call '{symbol}' failed with code {code}")
            }
            Self::Io { context, source } => {
                write!(f, "I/O error while {context}: {source}")
            }
            Self::Json { context, reason } => {
                write!(f, "JSON error while {context}: {reason}")
            }
        }
    }
}

impl std::error::Error for VmmError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}
