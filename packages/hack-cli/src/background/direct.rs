//! A detached Direct VM command re-enters the foreground executor exactly
//! once. The private input socket carries a receipt pin, then EOF. Only an
//! observed guest exit produces a byte in the opposite direction.
use crate::{
    cli::{CLI, Invocation},
    native, standard,
};
use std::{
    ffi::OsString,
    io::{self, Read, Write},
    net::Shutdown,
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::Path,
    process::{ExitCode, Stdio},
    time::Duration,
};

pub(crate) const ARG: &str = "--hack-background-direct";

pub(super) fn arguments(cmd: &Invocation) -> Option<Vec<String>> {
    let mut argv = vec![cmd.path.clone(), "--no-interactive".into()];
    for option in ["path", "project", "branch", "workdir", "env", "profile"] {
        if let Some(value) = cmd.value(option) {
            argv.push(format!("--{option}={value}"));
        }
    }
    argv.push(cmd.value("@service")?.to_owned());
    argv.push("--".into());
    argv.extend(cmd.values("@cmd").map(str::to_owned));
    Some(argv)
}

pub(crate) fn parse(cmd: &Invocation) -> Option<Invocation> {
    let args = arguments(cmd)?
        .into_iter()
        .map(OsString::from)
        .collect::<Vec<_>>();
    let result = CLI.parse(&args)?;
    (result.path == cmd.path
        && result.value("@service") == cmd.value("@service")
        && result.values("@cmd").eq(cmd.values("@cmd"))
        && ["path", "project", "branch", "workdir", "env", "profile"]
            .into_iter()
            .all(|key| result.value(key) == cmd.value(key)))
    .then_some(result)
}

pub(super) struct Confirmation(UnixStream);
impl Confirmation {
    pub fn prepare(key: &str) -> io::Result<(Stdio, Self)> {
        let (mut supervisor, child) = UnixStream::pair()?;
        if !valid(key.as_bytes()) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        supervisor.write_all(key.as_bytes())?;
        supervisor.shutdown(Shutdown::Write)?;
        supervisor.set_nonblocking(true)?;
        Ok((Stdio::from(OwnedFd::from(child)), Self(supervisor)))
    }

    pub fn received(mut self) -> bool {
        let mut byte = [0];
        self.0.read_exact(&mut byte).is_ok() && byte == [1]
    }
}

fn valid(key: &[u8]) -> bool {
    key.len() == 64 && key.iter().all(u8::is_ascii_hexdigit)
}

pub(crate) struct Delivery {
    pub key: String,
    socket: UnixStream,
}
impl Delivery {
    fn read(mut socket: UnixStream) -> Option<Self> {
        socket.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
        let mut bytes = Vec::new();
        (&mut socket).take(65).read_to_end(&mut bytes).ok()?;
        if !valid(&bytes) {
            return None;
        }
        Some(Self {
            key: String::from_utf8(bytes).ok()?,
            socket,
        })
    }

    pub fn confirm(&self) {
        // A lost confirmation leaves an uncertain command holding its slot.
        let _ = (&self.socket).write_all(&[1]);
    }
}

pub(crate) fn foreground(exe: &Path, args: &[OsString]) -> Option<ExitCode> {
    let cmd = CLI.parse(args)?;
    if !matches!(cmd.path.as_str(), "exec" | "run")
        || !cmd.flag("no-interactive")
        || cmd.flag("detach")
        || cmd.missing_required.is_some()
    {
        return None;
    }
    let socket = UnixStream::from(io::stdin().as_fd().try_clone_to_owned().ok()?);
    let receipt = Delivery::read(socket)?;
    standard::prepare(&cmd, exe)?.ok()?;
    // Never invoke a pool, Compose, the companion or a second CLI if a
    // project, its engine or its Direct run has changed since acceptance.
    native::direct::bound(&cmd, exe, &receipt)?.ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreground_preserves_the_selection_and_child_boundary_only() {
        for op in ["exec", "run"] {
            let args = [
                op,
                "--detach",
                "--json",
                "--request-key=submit-test",
                "--timeout-ms=5000",
                "--path=/tmp/hack path",
                "--branch=feature",
                "--workdir=/app",
                "web",
                "--",
                "printf",
                "",
                "--",
                "--json",
                "--detach",
                "--help",
            ]
            .map(OsString::from);
            let detached = CLI.parse(&args).unwrap();
            let child = parse(&detached).unwrap();
            assert_eq!(child.path, op);
            assert_eq!(child.value("path"), Some("/tmp/hack path"));
            assert_eq!(child.value("workdir"), Some("/app"));
            assert_eq!(child.value("branch"), Some("feature"));
            assert!(child.flag("no-interactive"));
            assert!(!child.flag("json") && !child.flag("detach"));
            assert!(child.value("request-key").is_none() && child.value("timeout-ms").is_none());
            assert_eq!(
                child.values("@cmd").collect::<Vec<_>>(),
                ["printf", "", "--", "--json", "--detach", "--help"]
            );
        }
    }

    #[test]
    fn private_input_is_exhausted_before_the_guest_and_exit_needs_acknowledgement() {
        for acknowledge in [false, true] {
            let (mut parent, worker) = UnixStream::pair().unwrap();
            let mut guest_input = worker.try_clone().unwrap();
            parent.write_all(&[b'f'; 64]).unwrap();
            parent.shutdown(Shutdown::Write).unwrap();
            let delivery = Delivery::read(worker).unwrap();
            assert_eq!(delivery.key, "f".repeat(64));
            let mut byte = [0; 1];
            assert_eq!(guest_input.read(&mut byte).unwrap(), 0);
            if acknowledge {
                delivery.confirm();
            }
            drop(delivery);
            drop(guest_input);
            assert_eq!(Confirmation(parent).received(), acknowledge);
        }
    }

    #[test]
    fn extra_bytes_or_a_short_pin_cannot_reach_a_command() {
        for data in [vec![], vec![b'a'; 63], vec![b'z'; 64], vec![b'a'; 65]] {
            let (mut parent, child) = UnixStream::pair().unwrap();
            parent.write_all(&data).unwrap();
            parent.shutdown(Shutdown::Write).unwrap();
            assert!(Delivery::read(child).is_none());
        }
    }
}
