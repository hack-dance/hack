//! A child is first a copy of this executable waiting on a private pipe.
//! Only an owner with a durable starting claim sends the complete request.
//! Parent death before that point closes the pipe without launching a helper.
use super::{Failure, Result, Spec, census};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    os::unix::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::atomic::AtomicUsize,
};

pub(crate) const GATE: &str = "__hack-shared-helper-gate";
const MAX: usize = 2 * 1024 * 1024;
const ERROR: Failure = Failure::Spawn;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    pub command: Vec<String>,
    pub env: BTreeMap<String, String>,
}

pub(crate) fn worker() {
    // The invocation is deliberately useless without private stdin.
    if unsafe { libc::getsid(0) } != std::process::id() as i32 {
        return;
    }
    let mut data = Vec::new();
    if std::io::stdin()
        .lock()
        .take(MAX as u64 + 1)
        .read_to_end(&mut data)
        .is_err()
        || data.len() > MAX
        || data.pop() != Some(b'\n')
    {
        return;
    }
    let Ok(request) = serde_json::from_slice::<Request>(&data) else {
        return;
    };
    let Some((program, args)) = request.command.split_first() else {
        return;
    };
    let _ = Command::new(program)
        .args(args)
        .env_clear()
        .envs(request.env)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .exec();
}

pub(super) struct Gate {
    child: Child,
    data: Vec<u8>,
}

impl Gate {
    pub fn spawn(spec: &Spec) -> Result<Self> {
        let mut data = serde_json::to_vec(&spec.request).map_err(|_| ERROR)?;
        data.push(b'\n');
        if data.len() > MAX {
            return Err(ERROR);
        }
        let mut command = Command::new(std::env::current_exe().map_err(|_| ERROR)?);
        command
            .arg(GATE)
            .env_clear()
            .current_dir(&spec.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: setsid is async-signal-safe. Do not inherit the terminal
        // or the Compose process group into a multi-holder child.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        let child = command.spawn().map_err(|_| ERROR)?;
        Ok(Self { child, data })
    }
    pub fn identify(&mut self, signal: &AtomicUsize) -> Result<census::Identity> {
        let pid = i32::try_from(self.child.id()).map_err(|_| ERROR)?;
        census::identify(pid, signal)
    }
    pub fn open(&mut self) -> Result<()> {
        self.child
            .stdin
            .take()
            .ok_or(ERROR)?
            .write_all(&self.data)
            .map_err(|_| ERROR)
    }
}

impl Drop for Gate {
    fn drop(&mut self) {
        // A still-closed gate has no helper. EOF makes the worker exit,
        // including on failure to identify it or to persist its claim.
        if self.child.stdin.take().is_some() {
            let _ = self.child.wait();
        } else {
            let _ = self.child.try_wait();
        }
    }
}
