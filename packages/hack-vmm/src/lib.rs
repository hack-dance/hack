//! Hack-owned VMM crate for Hack v5.1.
//!
//! This crate isolates host-side VMM responsibilities behind typed Rust
//! boundaries with deterministic unit-test coverage and zero hypervisor spawns
//! during host tests:
//!
//! - [`krun`]: safe dynamic loader (`dlopen`/`dlsym`/`dlclose`) and mockable
//!   trait wrapper for the `libkrun` C ABI.
//! - [`live_boot`]: minimal virtiofs rootfs staging, isolated VMM worker entry,
//!   RAII child reaping, and end-to-end `hack-vm-protocol` v2 + EROFS probing.
//! - [`config`]: typed elastic small-start VM configuration, strict boundary
//!   validation, boot-readiness evaluation, and RAII-guarded context launcher.
//! - [`control_client`]: bounded, timeout-guarded `libkrun` control-socket
//!   client (`ControlTransport`, [`control_client::UnixControlClient`],
//!   [`control_client::MockControlClient`]) supporting newline-delimited JSON
//!   and HTTP-over-Unix control requests.
//! - [`initramfs`]: zero-dependency pure-Rust SVR4 `070701` `newc` CPIO
//!   initramfs builder, atomic publisher, and verifier (with optional
//!   deterministic gzip compression).
//! - [`memory_controller`]: deterministic live memory return and elastic vCPU
//!   controller consuming `hack-vm-protocol` v2 `CAP_MEMORY` telemetry plus
//!   host memory pressure.
//! - [`power`]: deterministic idle freeze/thaw and post-thaw `CAP_POWER` clock
//!   synchronization state machine.
//! - [`machine`]: persistent named microVM machine lifecycle (`hack-vmm machine`)
//!   with atomic persistence, deterministic vsock bridging, and verified worker management.
//! - [`stack_runner`]: multi-service direct EROFS microVM stack runner (`hack-vmm stack`)
//!   with topological startup, VirtioFS shares, and detached TCP-to-vsock port proxying.
//! - [`claim`]: the CLI project lock that transient commands share.
//! - [`supervisor`]: end-to-end [`supervisor::VmmSupervisor`] orchestrating the
//!   Hack v5.1 owned-VMM control plane over `hack-vm-protocol` v2 sessions and
//!   optional live VMM control sockets.

use std::{fmt, path::PathBuf};

pub mod claim;
pub mod config;
pub mod control_client;
pub mod fs_watch;
pub mod host;
pub mod initramfs;
pub mod krun;
pub mod live_boot;
pub mod machine;
pub mod memory_controller;
pub mod power;
pub mod preflight;
pub mod stack_runner;
pub mod supervisor;

/// Package version of `hack-vmm`.
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Structured, inspectable error type for VMM loading, validation, FFI calls,
/// control-socket transport, initramfs packaging, and guest-agent supervision.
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
    /// A required `krun_*` symbol was not exported by the loaded library.
    MissingSymbol {
        /// Exact C symbol name.
        symbol: &'static str,
    },
    /// An optional `libkrun` extension symbol is not exported by the loaded library.
    UnsupportedSymbol {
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
    /// A `libkrun` control-socket operation failed or was rejected by the VMM.
    ControlSocket {
        /// Control operation name (e.g. `"resize_memory_mib"`, `"pause"`).
        operation: &'static str,
        /// Human-readable reason for failure.
        reason: String,
    },
    /// Initramfs CPIO archive construction or verification failed.
    Initramfs {
        /// High-level initramfs operation context.
        context: &'static str,
        /// Human-readable reason for failure.
        reason: String,
    },
    /// The negotiated `hack-vm-protocol` session lacks one or more required v2
    /// capabilities.
    MissingCapability {
        /// Bitmask of required capabilities.
        required: u64,
        /// Bitmask of capabilities negotiated on the session.
        negotiated: u64,
    },
    /// A `hack-vm-protocol` v2 RPC failed.
    Protocol {
        /// High-level supervision operation context.
        context: &'static str,
        /// Underlying protocol error.
        source: hack_vm_protocol::Error,
    },
    /// A [`supervisor::VmmSupervisor`] lifecycle invariant or guest reply check failed.
    Supervisor {
        /// High-level supervision operation context.
        context: &'static str,
        /// Human-readable reason for failure.
        reason: String,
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

    /// Construct a [`VmmError::ControlSocket`] error.
    pub fn control_socket(operation: &'static str, reason: impl Into<String>) -> Self {
        Self::ControlSocket {
            operation,
            reason: reason.into(),
        }
    }

    /// Construct a [`VmmError::Initramfs`] error.
    pub fn initramfs(context: &'static str, reason: impl Into<String>) -> Self {
        Self::Initramfs {
            context,
            reason: reason.into(),
        }
    }

    /// Construct a [`VmmError::Supervisor`] error.
    pub fn supervisor(context: &'static str, reason: impl Into<String>) -> Self {
        Self::Supervisor {
            context,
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
            Self::UnsupportedSymbol { symbol } => {
                write!(
                    f,
                    "libkrun library does not support optional symbol '{symbol}'"
                )
            }
            Self::KrunCall { symbol, code } => {
                write!(f, "libkrun call '{symbol}' failed with code {code}")
            }
            Self::ControlSocket { operation, reason } => {
                write!(f, "VMM control socket '{operation}' failed: {reason}")
            }
            Self::Initramfs { context, reason } => {
                write!(f, "initramfs error while {context}: {reason}")
            }
            Self::MissingCapability {
                required,
                negotiated,
            } => {
                write!(
                    f,
                    "guest session missing required v2 capabilities: required=0x{required:x}, negotiated=0x{negotiated:x}"
                )
            }
            Self::Protocol { context, source } => {
                write!(f, "guest protocol error while {context}: {source}")
            }
            Self::Supervisor { context, reason } => {
                write!(f, "VMM supervisor error while {context}: {reason}")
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
            Self::Protocol { source, .. } => Some(source),
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}
