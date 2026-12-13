//! Zero-fork native Rust power management and post-thaw clock sync (`CAP_POWER`).
use crate::system::SystemOps;
use hack_vm_protocol::Response;
use std::io;

/// Synchronize guest `CLOCK_REALTIME` to `host_unix_ns` via `SystemOps`.
pub fn sync_clock(system: &dyn SystemOps, host_unix_ns: u64) -> Response {
    match system.set_realtime_clock(host_unix_ns) {
        Ok(guest_unix_ns) => Response::ClockSynced { guest_unix_ns },
        Err(err) if err.kind() == io::ErrorKind::InvalidInput => Response::Invalid {},
        Err(_) => Response::Unknown {},
    }
}

/// Flush optional dirty filesystem buffers before graceful shutdown.
pub fn prepare_shutdown(system: &dyn SystemOps, sync_first: bool) -> Response {
    if sync_first {
        system.sync();
    }
    Response::ShuttingDown {}
}
