//! Bounded, read-only graph observations shared by project and resource listings.
pub(crate) mod status;
use crate::{
    host::Program,
    native,
    process::{Task, interrupted_exit},
};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
    time::Duration,
};
pub(crate) struct Runtime<'a> {
    pub(crate) home: PathBuf,
    pub(crate) binary: PathBuf,
    pin: Option<native::RuntimeFile>,
    pub(crate) signal: &'a AtomicUsize,
}

impl<'a> Runtime<'a> {
    pub(crate) fn select(exe: &Path, signal: &'a AtomicUsize) -> Option<Self> {
        // Once project selection has pinned the runtime, a missing or
        // replaced bundle must never redirect the audit to a user install.
        let path = if crate::standard::bound_runtime().is_some() {
            native::bundled(exe)?
        } else {
            native::observation_binary(exe)?
        };
        let binary = path.canonicalize().unwrap_or(path);
        let home = native::selected_home()?;
        let pin = native::RuntimeFile::open(&binary);
        Some(Self {
            binary,
            home,
            pin,
            signal,
        })
    }
    pub(crate) fn read(
        &self,
        args: &[&str],
        cwd: Option<&Path>,
        timeout: Duration,
    ) -> Option<Value> {
        if timeout.is_zero() || interrupted_exit(self.signal).is_some() {
            return None;
        }
        let pin = self.pin.as_ref()?;
        pin.check(&self.binary)?;
        let mut cmd = native::runtime_command(&self.binary, &self.home, args).ok()?;
        let dir = cwd
            .map(Path::to_owned)
            .or_else(|| std::env::current_dir().ok())?;
        cmd.current_dir(dir);
        let mut program = Program::isolated(&cmd)?;
        let out = Task::capture_bounded(
            &mut program,
            &[],
            self.signal,
            timeout,
            8 * 1024 * 1024,
            32 * 1024,
        )
        .ok()?;
        pin.check(&self.binary)?;
        if !out.status.success() {
            return None;
        }
        serde_json::from_slice(&out.stdout).ok()
    }
}
