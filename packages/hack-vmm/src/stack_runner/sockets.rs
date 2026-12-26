//! A stack's socket paths are derived from its state directory, including
//! when reloading a record. Never trust a persisted fallback path.
use super::{DirectoryLock, StackState, VmmError, remove_owned_stale_socket};
use hack_vm_protocol::stack_sockets;
use std::{
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

fn invalid_directory(source: io::Error) -> VmmError {
    VmmError::Io {
        context: "checking private stack socket directory",
        source,
    }
}

pub(super) fn directory(state: &Path) -> Result<PathBuf, VmmError> {
    stack_sockets::directory(state).map_err(invalid_directory)
}

pub(super) fn prepare(state: &Path) -> Result<PathBuf, VmmError> {
    stack_sockets::prepare(state).map_err(invalid_directory)
}

pub(super) fn verify(state: &Path, record: &StackState) -> Result<(), VmmError> {
    let dir = directory(state)?;
    // After temporary file cleanup we can still identify a timed worker,
    // report it as unready and stop it. Never probe a missing lock to infer
    // ownership of an untimed or unbound process.
    if (record.worker_start_token == 0 || record.is_unbound())
        && !dir.try_exists().map_err(invalid_directory)?
    {
        return Err(VmmError::invalid_input(
            "stack_state",
            "missing worker socket directory",
        ));
    }
    if record.agent_sock != dir.join("agent.sock")
        || record.control_sock != dir.join("control.sock")
        || record.forwards.iter().any(|f| {
            let port = f.vsock_port;
            f.host_socket_path != dir.join(format!("f{port}.sock"))
                && !(dir == state && f.host_socket_path == state.join(format!("fwd-{port}.sock")))
        })
    {
        return Err(VmmError::invalid_input(
            "stack_state",
            "socket path does not belong to this stack",
        ));
    }
    Ok(())
}

pub(super) fn available(state: &Path) -> Result<bool, VmmError> {
    directory(state)?.try_exists().map_err(invalid_directory)
}

/// Clean only known socket addresses under the stack lock. A forward can
/// outlive a crash before its number was recorded in stack-state.json.
pub(super) fn clean(state: &Path, forwards: &[PathBuf], release: bool) -> Result<(), VmmError> {
    let dir = directory(state)?;
    if !dir.try_exists().map_err(invalid_directory)? {
        return Ok(());
    }
    let fixed = [dir.join("agent.sock"), dir.join("control.sock")];
    for path in fixed.iter().chain(forwards) {
        remove_owned_stale_socket(&dir, path)?;
    }
    if release && dir != state {
        reclaim(&dir)?;
    }
    Ok(())
}

fn owned_name(name: &str) -> bool {
    matches!(name, "agent.sock" | "control.sock")
        || name
            .strip_prefix('f')
            .and_then(|s| s.strip_suffix(".sock"))
            .and_then(|s| s.parse::<u32>().ok())
            .is_some_and(|port| {
                (super::STACK_FORWARD_VSOCK_PORT_START..=super::STACK_FORWARD_VSOCK_PORT_END)
                    .contains(&port)
                    && name == format!("f{port}.sock")
            })
}

/// The short directory holds no user state. Only consider empty sibling
/// locks created by the worker. Leave unknown entries and held locks alone.
fn reclaim(dir: &Path) -> Result<(), VmmError> {
    for entry in fs::read_dir(dir).map_err(invalid_directory)? {
        let file = entry.map_err(invalid_directory)?.path();
        let Some(lock) = file.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some(name) = lock
            .strip_prefix('.')
            .and_then(|s| s.strip_suffix(".lock"))
            .filter(|s| owned_name(s))
        else {
            continue;
        };
        let meta = file.symlink_metadata().map_err(invalid_directory)?;
        if meta.is_file()
            && meta.nlink() == 1
            && meta.len() == 0
            && meta.uid() == unsafe { libc::geteuid() }
            && meta.mode() & 0o077 == 0
        {
            remove_owned_stale_socket(dir, &dir.join(name))?;
            if let Ok(_held) = DirectoryLock::try_acquire(dir, lock) {
                let _ = fs::remove_file(file);
            }
        }
    }
    // No recursive removal, even in this private directory.
    let _ = fs::remove_dir(dir);
    Ok(())
}
