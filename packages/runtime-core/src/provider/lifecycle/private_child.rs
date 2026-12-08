//! Typed private relay delivery. Dropping a transport is not proof of guest exit.
#[cfg(target_os = "macos")]
use super::OwnedGuest;
use super::RelayProcess;
use crate::CandidateError;
#[cfg(target_os = "macos")]
use crate::provider::relay_auth::PrivateInput;
#[cfg(test)]
use std::os::fd::AsRawFd;
#[cfg(any(target_os = "macos", test))]
use std::time::{Duration, Instant};
use std::{
    io::{self, Read},
    net::Ipv4Addr,
    process::{Child, ChildStderr, ChildStdout, ExitStatus},
};

fn refused() -> CandidateError {
    CandidateError::new(
        "relay_private_child",
        "Private relay child operation was refused; guest state may require reconciliation.",
    )
}
fn valid_address(slot: u8, address: Ipv4Addr) -> bool {
    slot < 32 && (address == Ipv4Addr::LOCALHOST || address == Ipv4Addr::new(127, 0, 0, slot + 2))
}
pub(crate) struct RelayLaunch<'a> {
    pub container: &'a str,
    pub uid: u32,
    pub gid: u32,
    pub slot: u8,
    pub port: u16,
    pub address: Ipv4Addr,
}
impl RelayLaunch<'_> {
    fn valid(&self) -> bool {
        self.container.len() == 64
            && self
                .container
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && valid_address(self.slot, self.address)
            && self.port != 0
    }
}
/// Owns only the host transport process. Guest identity is retained separately;
/// Drop kills/waits the transport but cannot claim to have stopped its guest child.
pub(crate) struct RelayChild {
    child: Option<Child>,
    status: Option<ExitStatus>,
    stdout: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
    socket: Option<crate::provider::engine::relay_exec::RelayExec>,
    out: Vec<u8>,
    err: Vec<u8>,
    container: String,
    runtime: String,
    boot: String,
    port: u16,
    address: Ipv4Addr,
    slot: u8,
    uid: u32,
    gid: u32,
    process: Option<RelayProcess>,
}
#[cfg(test)]
fn nonblocking(fd: i32) -> Result<(), CandidateError> {
    // SAFETY: callers retain ownership of this live pipe descriptor.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(refused());
    }
    Ok(())
}
fn drain(
    reader: &mut impl Read,
    output: &mut Vec<u8>,
    available: usize,
) -> Result<(), CandidateError> {
    let mut bytes = [0; 512];
    let mut remaining = available;
    loop {
        match reader.read(&mut bytes) {
            Ok(0) => return Ok(()),
            Ok(n) if n <= remaining => {
                output.extend_from_slice(&bytes[..n]);
                remaining -= n;
            }
            Ok(_) => return Err(refused()),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return Err(refused()),
        }
    }
}
fn parse(
    bytes: &[u8],
    address: Ipv4Addr,
    port: u16,
) -> Result<Option<RelayProcess>, CandidateError> {
    if !bytes.contains(&b'\n') {
        return Ok(None);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| refused())?;
    let line = text.strip_suffix('\n').ok_or_else(refused)?;
    let (rest, version) = if let Some(rest) = line.strip_prefix("hack-relay-listener-v1 pid=") {
        if address != Ipv4Addr::LOCALHOST {
            return Err(refused());
        }
        (rest, 1)
    } else {
        (
            line.strip_prefix("hack-relay-listener-v2 pid=")
                .ok_or_else(refused)?,
            2,
        )
    };
    let (pid, rest) = rest.split_once(" start=").ok_or_else(refused)?;
    let (start, selected_port) = if version == 1 {
        rest.split_once(" port=").ok_or_else(refused)?
    } else {
        let (start, rest) = rest.split_once(" address=").ok_or_else(refused)?;
        let (selected, port) = rest.split_once(" port=").ok_or_else(refused)?;
        if selected != address.to_string() {
            return Err(refused());
        }
        (start, port)
    };
    let process = RelayProcess {
        address,
        pid: pid.parse().map_err(|_| refused())?,
        start: start.parse().map_err(|_| refused())?,
        port: selected_port.parse().map_err(|_| refused())?,
    };
    if process.pid <= 1
        || process.start == 0
        || process.port != port
        || process.pid.to_string() != pid
        || process.start.to_string() != start
        || process.port.to_string() != selected_port
    {
        return Err(refused());
    }
    Ok(Some(process))
}
impl RelayChild {
    // Retained from this process's checked launch, never reconstructed from a
    // receipt or supplied by a cleanup caller. Root with all capabilities dropped
    // cannot inspect/signal another UID; the launch UID needs no added privilege.
    fn stop_user(&self) -> String {
        format!("{}:{}", self.uid, self.gid)
    }
    #[cfg(all(test, target_os = "macos"))]
    pub(in crate::provider) fn test_attached(
        container: &str,
        runtime: &str,
        boot: &str,
        slot: u8,
        address: Ipv4Addr,
        port: u16,
    ) -> Self {
        let child = std::process::Command::new("/bin/sh")
            .args(["-c", "exec /bin/sleep 30"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut handle = Self::from_child(
            child,
            RelayLaunch {
                container,
                uid: 1001,
                gid: 1002,
                slot,
                port,
                address,
            },
            runtime,
            boot,
        )
        .unwrap();
        handle.process = Some(RelayProcess {
            pid: 42,
            start: 9,
            port,
            address,
        });
        handle
    }
    #[cfg(test)]
    fn from_child(
        mut child: Child,
        launch: RelayLaunch<'_>,
        runtime: &str,
        boot: &str,
    ) -> Result<Self, CandidateError> {
        let (stdout, stderr) = match (child.stdout.take(), child.stderr.take()) {
            (Some(out), Some(err)) => (out, err),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(refused());
            }
        };
        let handle = Self {
            child: Some(child),
            status: None,
            stdout: Some(stdout),
            stderr: Some(stderr),
            socket: None,
            out: Vec::new(),
            err: Vec::new(),
            container: launch.container.into(),
            runtime: runtime.into(),
            boot: boot.into(),
            port: launch.port,
            address: launch.address,
            slot: launch.slot,
            uid: launch.uid,
            gid: launch.gid,
            process: None,
        };
        nonblocking(handle.stdout.as_ref().expect("pipe").as_raw_fd())?;
        nonblocking(handle.stderr.as_ref().expect("pipe").as_raw_fd())?;
        Ok(handle)
    }
    fn drain(&mut self) -> Result<(), CandidateError> {
        if let Some(socket) = &mut self.socket {
            if socket.poll(&mut self.out, &mut self.err)? {
                use std::os::unix::process::ExitStatusExt;
                // This synthetic failure denotes lost transport, never guest exit.
                self.status = Some(ExitStatus::from_raw(1 << 8));
            }
            return Ok(());
        }
        let available = 4096_usize
            .checked_sub(self.out.len() + self.err.len())
            .ok_or_else(refused)?;
        drain(
            self.stdout.as_mut().ok_or_else(refused)?,
            &mut self.out,
            available,
        )?;
        let available = 4096_usize
            .checked_sub(self.out.len() + self.err.len())
            .ok_or_else(refused)?;
        drain(
            self.stderr.as_mut().ok_or_else(refused)?,
            &mut self.err,
            available,
        )
    }
    // May be called only after independent guest absence proof.
    fn reap_after_absence(&mut self) -> Result<(), CandidateError> {
        // Closing this local descriptor is permitted only after independent STOP
        // proof; transport EOF/Drop alone is never a guest-death assertion.
        self.socket.take();
        if let Some(transport) = self.child.as_mut() {
            let status = match transport.try_wait().map_err(|_| refused())? {
                Some(status) => status,
                None => {
                    if transport.kill().is_err()
                        && transport.try_wait().map_err(|_| refused())?.is_none()
                    {
                        return Err(refused());
                    }
                    transport.wait().map_err(|_| refused())?
                }
            };
            self.status = Some(status);
            self.child.take();
        }
        Ok(())
    }
    /// Nonblocking observation; readiness proves a listener, not authentication.
    pub(crate) fn poll_ready(&mut self) -> Result<Option<RelayProcess>, CandidateError> {
        if self.poll_exit()?.is_some() {
            return Err(refused());
        }
        let process = parse(&self.out, self.address, self.port)?;
        if let Some(process) = process {
            self.process = Some(process);
        }
        Ok(process)
    }
    pub(crate) fn poll_exit(&mut self) -> Result<Option<ExitStatus>, CandidateError> {
        self.drain()?;
        if let Some(child) = self.child.as_mut() {
            if let Some(status) = child.try_wait().map_err(|_| refused())? {
                self.status = Some(status);
                self.child.take();
                self.drain()?;
            }
        }
        Ok(self.status)
    }
}
impl Drop for RelayChild {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
#[cfg(target_os = "macos")]
impl OwnedGuest<'_> {
    /// Caller must persist launch intent, verify container ownership/configuration,
    /// and revoke the grant on failure. Credentials travel only through child stdin.
    pub(in crate::provider) fn launch_relay_listener(
        &self,
        options: RelayLaunch<'_>,
        input: PrivateInput,
    ) -> Result<RelayChild, CandidateError> {
        if !options.valid()
            || self
                .owner
                .dependency_sockets
                .is_none_or(|intent| options.slot >= intent.slots)
        {
            return Err(refused());
        }
        self.require_allocation()?;
        self.verify()?;
        self.before_effect()?;
        let user = format!("{}:{}", options.uid, options.gid);
        let slot = options.slot.to_string();
        let port = options.port.to_string();
        let address = options.address.to_string();
        let socket = crate::provider::engine::relay_exec::RelayExec::launch(
            self,
            options.container,
            &user,
            &[
                "/run/hack-relay-guest".into(),
                "--slot".into(),
                slot,
                "--listen-port".into(),
                port,
                "--listen-address".into(),
                address,
            ],
            input,
        )?;
        let handle = RelayChild {
            child: None,
            status: None,
            stdout: None,
            stderr: None,
            socket: Some(socket),
            out: Vec::new(),
            err: Vec::new(),
            container: options.container.into(),
            runtime: self.incarnation().into(),
            boot: self.boot_id().into(),
            port: options.port,
            address: options.address,
            slot: options.slot,
            uid: options.uid,
            gid: options.gid,
            process: None,
        };
        self.verify()?;
        Ok(handle)
    }
    /// Recheck the retained container and process generation. Accept independently
    /// proven guest absence, or signal the matching process and prove its absence.
    /// Reap the outer transport separately; its exit is never guest-death evidence.
    pub(in crate::provider) fn stop_relay_listener(
        &self,
        child: &mut RelayChild,
        budget: Duration,
    ) -> Result<(), CandidateError> {
        stop_relay_listener_with(
            self.incarnation(),
            self.boot_id(),
            child,
            budget,
            || self.verify(),
            |script, args, deadline| {
                let path = super::socket(self.candidate, &self.owner, "agent.sock")?;
                crate::provider::agent::exec_until(&path, script, args, deadline)
            },
        )
    }

    /// Stop an orphan selected by a durable ready graph under its provider and
    /// dead-owner publication locks. A recorded PID alone is never sufficient:
    /// STOP rechecks container ID, executable, full argv and process start time.
    pub(in crate::provider) fn stop_orphan_relay_listener(
        &self,
        options: RelayLaunch<'_>,
        process: RelayProcess,
        budget: Duration,
    ) -> Result<(), CandidateError> {
        if !options.valid()
            || process.pid <= 1
            || process.start == 0
            || process.address != options.address
            || process.port != options.port
        {
            return Err(refused());
        }
        let mut child = RelayChild {
            child: None,
            status: None,
            stdout: None,
            stderr: None,
            socket: None,
            out: Vec::new(),
            err: Vec::new(),
            container: options.container.into(),
            runtime: self.incarnation().into(),
            boot: self.boot_id().into(),
            port: options.port,
            address: options.address,
            slot: options.slot,
            uid: options.uid,
            gid: options.gid,
            process: Some(process),
        };
        self.stop_relay_listener(&mut child, budget)
    }

    /// A removed container cannot be inspected by STOP. Prove that both its
    /// recorded ID and graph name are absent before reaping the host transport;
    /// Docker removal itself has already killed processes in that container.
    pub(in crate::provider) fn reap_relay_after_container_absence(
        &self,
        child: &mut RelayChild,
        container_id: &str,
        container_name: &str,
    ) -> Result<(), CandidateError> {
        if child.runtime != self.incarnation()
            || child.boot != self.boot_id()
            || child.container != container_id
        {
            return Err(refused());
        }
        self.verify()?;
        crate::provider::engine::require_container_absent(self, container_id)?;
        crate::provider::engine::require_container_absent(self, container_name)?;
        child.reap_after_absence()
    }
}

#[cfg(any(target_os = "macos", test))]
fn stop_relay_listener_with(
    runtime: &str,
    boot: &str,
    child: &mut RelayChild,
    budget: Duration,
    verify: impl Fn() -> Result<(), CandidateError>,
    execute: impl FnOnce(&str, &[&str], Instant) -> Result<String, CandidateError>,
) -> Result<(), CandidateError> {
    if budget.is_zero()
        || budget > Duration::from_secs(30)
        || child.runtime != runtime
        || child.boot != boot
    {
        return Err(refused());
    }
    verify()?;
    let process = child.process.ok_or_else(refused)?;
    if process.address != child.address
        || process.port != child.port
        || !valid_address(child.slot, child.address)
    {
        return Err(refused());
    }
    let deadline = Instant::now() + budget;
    let guarded = format!(
        "set -eu\ntest \"$(cat /proc/sys/kernel/random/boot_id)\" = \"$1\"\ntest \"$(cat /storage/.hack-local-owner)\" = \"$2\"\nshift 2\n{STOP}"
    );
    let pid = process.pid.to_string();
    let start = process.start.to_string();
    let slot = child.slot.to_string();
    let address = process.address.to_string();
    let port = process.port.to_string();
    let user = child.stop_user();
    let args = [
        boot,
        runtime,
        child.container.as_str(),
        pid.as_str(),
        start.as_str(),
        slot.as_str(),
        address.as_str(),
        port.as_str(),
        user.as_str(),
    ];
    let output = execute(&guarded, &args, deadline).map_err(|_| refused())?;
    if output != "relay-guest-absent-v1\n" {
        return Err(refused());
    }
    verify()?;
    // Guest absence is independently established above. Reap the owned host
    // transport even if its exit was nonzero or Docker retained its connection.
    // This signal is not used as evidence of guest process death.
    child.reap_after_absence()?;
    Ok(())
}

// Container absence is not inferred from a failed Docker request. A stopped
// container must still have its exact immutable identity and zero host PID.
// A reused process identity refuses without signalling the replacement.
#[cfg(any(target_os = "macos", test))]
const STOP: &str = r#"
set -eu
id=$1; p=$2; s=$3; slot=$4; address=$5; port=$6; user=$7
state=$(/opt/hack-engine/docker --host unix:///run/hack-local/docker.sock inspect --format '{{.Id}} {{.State.Running}} {{.State.Paused}} {{.State.Pid}}' "$id")
set -- $state
test "$#" = 4; test "$1" = "$id"
if test "$2" = false; then
  test "$3" = false
  test "$4" = 0
else
  test "$2" = true
  test "$3" = false
  case "$4" in ''|*[!0-9]*|0) exit 1;; esac
  /opt/hack-engine/docker --host unix:///run/hack-local/docker.sock exec --user "$user" "$id" /bin/sh -c '
set -eu
p=$1; s=$2; slot=$3; address=$4; port=$5
test "$(stat -f -c %T /proc)" = proc
if test ! -e "/proc/$p"; then exit 0; fi
test "$(readlink /proc/$p/exe)" = /run/hack-relay-guest
expected=$(printf "/run/hack-relay-guest\000--slot\000%s\000--listen-port\000%s\000--listen-address\000%s\000" "$slot" "$port" "$address" | od -An -tx1)
test "$(od -An -tx1 /proc/$p/cmdline)" = "$expected"
v=$(cat /proc/$p/stat); v=${v##*) }; set -- $v; shift 19
test "$1" = "$s"
kill -TERM "$p"
i=0
while test -e "/proc/$p"; do
  # Refuse a reused PID; never send another signal.
  v=$(cat /proc/$p/stat) || { test ! -e "/proc/$p"; break; }
  v=${v##*) }; set -- $v; shift 19; test "$1" = "$s"
  i=$((i+1)); test "$i" -lt 1000
  sleep 0.01
done
' sh "$p" "$s" "$slot" "$address" "$port"
fi
printf 'relay-guest-absent-v1\n'
"#;
#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;
    /// Hang guard for a fixture shell to exit or print its marker, not a correctness bound:
    /// on a loaded host spawning `/bin/sh` alone took longer than the former 2 s (HACK-1457,
    /// load average ~230). Only a fixture that never exits or never prints should reach it.
    const FIXTURE_SHELL_HANG_GUARD: Duration = Duration::from_secs(60);
    #[test]
    fn marker_is_exact_canonical_and_port_bound() {
        assert_eq!(
            parse(
                b"hack-relay-listener-v1 pid=42 start=9 port=25252\n",
                Ipv4Addr::LOCALHOST,
                25252
            )
            .unwrap(),
            Some(RelayProcess {
                pid: 42,
                start: 9,
                port: 25252,
                address: Ipv4Addr::LOCALHOST,
            })
        );
        assert!(
            parse(b"hack-relay-listener-v1 pid=42", Ipv4Addr::LOCALHOST, 25252)
                .unwrap()
                .is_none()
        );
        for invalid in [
            "hack-relay-listener-v1 pid=01 start=9 port=25252\n",
            "hack-relay-listener-v1 pid=42 start=0 port=25252\n",
            "hack-relay-listener-v1 pid=42 start=9 port=25253\n",
            "hack-relay-listener-v1 pid=42 start=9 port=25252\nextra\n",
        ] {
            assert!(parse(invalid.as_bytes(), Ipv4Addr::LOCALHOST, 25252).is_err());
        }
    }
    #[test]
    fn selected_marker_and_legacy_receipt_bind_exact_address() {
        let address = Ipv4Addr::new(127, 0, 0, 2);
        let marker = b"hack-relay-listener-v2 pid=42 start=9 address=127.0.0.2 port=443\n";
        assert_eq!(
            parse(marker, address, 443).unwrap().unwrap().address,
            address
        );
        assert!(parse(marker, Ipv4Addr::LOCALHOST, 443).is_err());
        assert!(parse(marker, address, 444).is_err());
        assert!(
            parse(
                b"hack-relay-listener-v1 pid=42 start=9 port=443\n",
                address,
                443
            )
            .is_err()
        );
        assert!(
            parse(
                b"hack-relay-listener-v2 pid=42 start=9 address=127.000.0.2 port=443\n",
                address,
                443
            )
            .is_err()
        );
        let old: RelayProcess =
            serde_json::from_value(serde_json::json!({"pid":42,"start":9,"port":443})).unwrap();
        assert_eq!(old.address, Ipv4Addr::LOCALHOST);
        assert_ne!(old.address, address);
        assert_eq!(
            serde_json::to_value(old).unwrap(),
            serde_json::json!({"pid":42,"start":9,"port":443})
        );
        let selected = parse(marker, address, 443).unwrap().unwrap();
        assert_eq!(
            serde_json::to_value(selected).unwrap()["address"],
            "127.0.0.2"
        );
    }
    #[test]
    fn launch_address_cannot_escape_or_borrow_another_slot() {
        let id = "a".repeat(64);
        let mut launch = RelayLaunch {
            container: &id,
            uid: 1000,
            gid: 1000,
            slot: 0,
            port: 443,
            address: Ipv4Addr::new(127, 0, 0, 2),
        };
        assert!(launch.valid());
        for address in [
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::new(127, 0, 0, 3),
            Ipv4Addr::new(127, 1, 0, 2),
        ] {
            launch.address = address;
            assert!(!launch.valid());
        }
        launch.slot = 31;
        launch.address = Ipv4Addr::new(127, 0, 0, 33);
        assert!(launch.valid());
    }
    #[test]
    fn launch_target_and_capacity_are_constrained() {
        let id = "a".repeat(64);
        let mut options = RelayLaunch {
            container: &id,
            uid: 1000,
            gid: 1000,
            slot: 31,
            port: 65535,
            address: Ipv4Addr::LOCALHOST,
        };
        assert!(options.valid());
        options.slot = 32;
        assert!(!options.valid());
        options.slot = 0;
        options.port = 0;
        assert!(!options.valid());
        options.port = 1;
        options.container = "a; injected";
        assert!(!options.valid());
    }
    #[test]
    fn output_limit_refuses_overflow_without_returning_bytes() {
        let mut output = Vec::new();
        assert!(drain(&mut &b"12345"[..], &mut output, 4).is_err());
        assert!(output.is_empty());
        drain(&mut &b"1234"[..], &mut output, 4).unwrap();
        assert_eq!(output.len(), 4);
    }
    #[test]
    fn independently_absent_guest_allows_reaping_failed_or_live_outer_transport() {
        for (command, uid, gid, expected_user) in [
            ("exit 7", 0, 0, "0:0"),
            ("exec /bin/sleep 30", 1001, 1002, "1001:1002"),
        ] {
            let child = std::process::Command::new("/bin/sh")
                .args(["-c", command])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let mut handle = RelayChild::from_child(
                child,
                RelayLaunch {
                    container: &"a".repeat(64),
                    uid,
                    gid,
                    slot: 0,
                    port: 25252,
                    address: Ipv4Addr::LOCALHOST,
                },
                "runtime",
                "boot",
            )
            .unwrap();
            if command == "exit 7" {
                let deadline = Instant::now() + FIXTURE_SHELL_HANG_GUARD;
                while handle.poll_exit().unwrap().is_none() {
                    assert!(Instant::now() < deadline, "E_TEST_FIXTURE_SHELL_HANG");
                    std::thread::sleep(Duration::from_millis(2));
                }
                assert_eq!(handle.status.unwrap().code(), Some(7));
            }
            assert_eq!(handle.stop_user(), expected_user);
            // This tests host reaping only; production must first obtain STOP proof.
            handle.reap_after_absence().unwrap();
            assert!(handle.child.is_none());
            assert!(handle.status.is_some());
            handle.reap_after_absence().unwrap();
        }
    }
    #[test]
    fn live_transport_retains_launch_identity_and_observes_readiness() {
        let child = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                "printf 'hack-relay-listener-v1 pid=42 start=9 port=25252\\n'; exec /bin/sleep 30",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let container = "a".repeat(64);
        let mut handle = RelayChild::from_child(
            child,
            RelayLaunch {
                container: &container,
                uid: 1001,
                gid: 1002,
                slot: 7,
                port: 25252,
                address: Ipv4Addr::LOCALHOST,
            },
            "runtime",
            "boot",
        )
        .unwrap();
        assert_eq!(handle.container, container);
        assert_eq!(handle.runtime, "runtime");
        assert_eq!(handle.boot, "boot");
        assert_eq!(handle.slot, 7);
        assert_eq!(handle.stop_user(), "1001:1002");
        let deadline = Instant::now() + FIXTURE_SHELL_HANG_GUARD;
        let ready = loop {
            if let Some(ready) = handle.poll_ready().unwrap() {
                break ready;
            }
            assert!(Instant::now() < deadline, "E_TEST_FIXTURE_SHELL_HANG");
            std::thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(ready.pid, 42);
        assert_eq!(ready.start, 9);
        assert_eq!(handle.process, Some(ready));
        // Drop owns and reaps this fixture transport; no guest is running.
    }

    fn sleeping_relay_child(
        container: &str,
        runtime: &str,
        boot: &str,
        slot: u8,
        address: Ipv4Addr,
        port: u16,
    ) -> RelayChild {
        let child = std::process::Command::new("/bin/sh")
            .args(["-c", "exec /bin/sleep 30"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut handle = RelayChild::from_child(
            child,
            RelayLaunch {
                container,
                uid: 1001,
                gid: 1002,
                slot,
                port,
                address,
            },
            runtime,
            boot,
        )
        .unwrap();
        handle.process = Some(RelayProcess {
            pid: 42,
            start: 9,
            port,
            address,
        });
        handle
    }

    fn mock_agent_socket(
        name: &str,
        response: serde_json::Value,
    ) -> (
        std::path::PathBuf,
        std::path::PathBuf,
        std::thread::JoinHandle<serde_json::Value>,
    ) {
        use std::io::Write;
        use std::os::unix::net::UnixListener;
        let root =
            crate::private_test_root(&crate::socket_test_parent(), &format!("priv-stop-{name}"));
        let path = root.join("agent.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let worker = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut header = [0u8; 4];
            stream.read_exact(&mut header).unwrap();
            let length = u32::from_be_bytes(header) as usize;
            let mut body = vec![0u8; length];
            stream.read_exact(&mut body).unwrap();
            let request: serde_json::Value = serde_json::from_slice(&body).unwrap();
            let encoded = serde_json::to_vec(&response).unwrap();
            stream
                .write_all(&(encoded.len() as u32).to_be_bytes())
                .unwrap();
            stream.write_all(&encoded).unwrap();
            request
        });
        (root, path, worker)
    }

    #[test]
    fn stop_relay_listener_runs_over_agent_socket_and_requires_exact_absence_proof() {
        use base64::{Engine, engine::general_purpose::STANDARD};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let container = "a".repeat(64);
        let address = Ipv4Addr::new(127, 0, 0, 2);
        let (root, socket_path, worker) = mock_agent_socket(
            "ok",
            serde_json::json!({
                "status": "completed",
                "exit_code": 0,
                "stdout": STANDARD.encode("relay-guest-absent-v1\n"),
                "stderr": "",
            }),
        );
        let mut handle = sleeping_relay_child(&container, "owner-1", "boot-1", 0, address, 443);
        let verifies = AtomicUsize::new(0);
        stop_relay_listener_with(
            "owner-1",
            "boot-1",
            &mut handle,
            Duration::from_secs(5),
            || {
                verifies.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
            |script, args, deadline| {
                crate::provider::agent::exec_until(&socket_path, script, args, deadline)
            },
        )
        .unwrap();
        let request = worker.join().unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(verifies.load(Ordering::SeqCst), 2);
        assert!(handle.child.is_none());
        assert!(handle.status.is_some());
        assert_eq!(request["method"], "vm_exec");
        assert_eq!(request["background"], false);
        assert!(request["timeout_ms"].as_u64().unwrap() <= 5000);
        let command = request["command"].as_array().unwrap();
        assert_eq!(command[0], "/bin/sh");
        assert_eq!(command[1], "-c");
        let script = command[2].as_str().unwrap();
        assert!(script.contains("/proc/sys/kernel/random/boot_id"));
        assert!(script.contains("/storage/.hack-local-owner"));
        assert!(script.contains("relay-guest-absent-v1"));
        assert_eq!(
            &command[4..],
            &[
                serde_json::json!("boot-1"),
                serde_json::json!("owner-1"),
                serde_json::json!(container),
                serde_json::json!("42"),
                serde_json::json!("9"),
                serde_json::json!("0"),
                serde_json::json!("127.0.0.2"),
                serde_json::json!("443"),
                serde_json::json!("1001:1002"),
            ]
        );

        // Wrong stdout or nonzero exit refuses and does not reap the host transport.
        for (label, response) in [
            (
                "bad-marker",
                serde_json::json!({
                    "status": "completed",
                    "exit_code": 0,
                    "stdout": STANDARD.encode("wrong-marker\n"),
                    "stderr": "",
                }),
            ),
            (
                "nonzero-exit",
                serde_json::json!({
                    "status": "completed",
                    "exit_code": 1,
                    "stdout": STANDARD.encode("relay-guest-absent-v1\n"),
                    "stderr": "",
                }),
            ),
        ] {
            let (root, socket_path, worker) = mock_agent_socket(label, response);
            let mut handle = sleeping_relay_child(&container, "owner-1", "boot-1", 0, address, 443);
            let err = stop_relay_listener_with(
                "owner-1",
                "boot-1",
                &mut handle,
                Duration::from_secs(5),
                || Ok(()),
                |script, args, deadline| {
                    crate::provider::agent::exec_until(&socket_path, script, args, deadline)
                },
            )
            .unwrap_err();
            let _ = worker.join().unwrap();
            let _ = std::fs::remove_dir_all(&root);
            assert_eq!(err.code, "relay_private_child", "{label}");
            assert!(
                handle.child.is_some(),
                "{label} must not reap host transport without absence proof"
            );
        }
    }

    #[test]
    fn stop_relay_listener_refuses_invalid_budget_identity_and_verify_failure_before_reaping() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let container = "a".repeat(64);
        let address = Ipv4Addr::LOCALHOST;
        let never_exec = |_: &str, _: &[&str], _: Instant| -> Result<String, CandidateError> {
            panic!("guest stop must not execute on invalid inputs or failed pre-verify")
        };
        // Zero and over-30s budgets refuse before verify or exec.
        for budget in [Duration::ZERO, Duration::from_secs(31)] {
            let mut handle = sleeping_relay_child(&container, "owner-1", "boot-1", 0, address, 443);
            let err = stop_relay_listener_with(
                "owner-1",
                "boot-1",
                &mut handle,
                budget,
                || panic!("verify must not run for invalid budget"),
                never_exec,
            )
            .unwrap_err();
            assert_eq!(err.code, "relay_private_child");
            assert!(handle.child.is_some());
        }
        // Mismatched runtime or boot refuses before verify or exec.
        for (runtime, boot) in [("other-owner", "boot-1"), ("owner-1", "other-boot")] {
            let mut handle = sleeping_relay_child(&container, "owner-1", "boot-1", 0, address, 443);
            let err = stop_relay_listener_with(
                runtime,
                boot,
                &mut handle,
                Duration::from_secs(5),
                || panic!("verify must not run for mismatched runtime/boot"),
                never_exec,
            )
            .unwrap_err();
            assert_eq!(err.code, "relay_private_child");
            assert!(handle.child.is_some());
        }
        // Missing process or mismatched process port/address refuses before exec.
        let mut handle = sleeping_relay_child(&container, "owner-1", "boot-1", 0, address, 443);
        handle.process = None;
        assert_eq!(
            stop_relay_listener_with(
                "owner-1",
                "boot-1",
                &mut handle,
                Duration::from_secs(5),
                || Ok(()),
                never_exec,
            )
            .unwrap_err()
            .code,
            "relay_private_child"
        );
        let mut handle = sleeping_relay_child(&container, "owner-1", "boot-1", 0, address, 443);
        handle.process.as_mut().unwrap().port = 444;
        assert_eq!(
            stop_relay_listener_with(
                "owner-1",
                "boot-1",
                &mut handle,
                Duration::from_secs(5),
                || Ok(()),
                never_exec,
            )
            .unwrap_err()
            .code,
            "relay_private_child"
        );
        // Post-exec verify failure propagates and does not reap the host transport.
        let mut handle = sleeping_relay_child(&container, "owner-1", "boot-1", 0, address, 443);
        let calls = AtomicUsize::new(0);
        let err = stop_relay_listener_with(
            "owner-1",
            "boot-1",
            &mut handle,
            Duration::from_secs(5),
            || {
                if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    Ok(())
                } else {
                    Err(CandidateError::new("runtime_changed", "post-verify failed"))
                }
            },
            |_, _, _| Ok("relay-guest-absent-v1\n".into()),
        )
        .unwrap_err();
        assert_eq!(err.code, "runtime_changed");
        assert!(handle.child.is_some());
    }

    #[test]
    fn stop_script_refuses_paused_container_before_docker_exec() {
        use std::os::unix::fs::PermissionsExt;
        let root = crate::private_test_root(&crate::socket_test_parent(), "priv-stop-paused");
        let docker = root.join("fake-docker");
        let exec_marker = root.join("exec-invoked");
        let state_file = root.join("docker-state");
        std::fs::write(
            &docker,
            format!(
                "#!/bin/sh\nset -eu\nif [ \"$1\" = \"--host\" ]; then shift 2; fi\ncase \"$1\" in\n  inspect) cat '{}' ;;\n  exec) touch '{}'; exit 0 ;;\n  *) exit 2 ;;\nesac\n",
                state_file.display(),
                exec_marker.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o700)).unwrap();
        let script = STOP.replace("/opt/hack-engine/docker", &docker.display().to_string());
        let id = "a".repeat(64);

        // Running + Paused == true MUST refuse before ever calling docker exec.
        std::fs::write(&state_file, format!("{id} true true 42\n")).unwrap();
        let out = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                &script,
                "sh",
                &id,
                "42",
                "9",
                "0",
                "127.0.0.1",
                "443",
                "1001:1002",
            ])
            .output()
            .unwrap();
        assert!(!out.status.success(), "paused container must be refused");
        assert!(
            !exec_marker.exists(),
            "STOP must not invoke docker exec on a paused container"
        );

        // Stopped + Paused == true MUST also refuse.
        std::fs::write(&state_file, format!("{id} false true 0\n")).unwrap();
        let out = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                &script,
                "sh",
                &id,
                "42",
                "9",
                "0",
                "127.0.0.1",
                "443",
                "1001:1002",
            ])
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(!exec_marker.exists());

        // Stopped + Paused == false + Pid == 0 succeeds without docker exec.
        std::fs::write(&state_file, format!("{id} false false 0\n")).unwrap();
        let out = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                &script,
                "sh",
                &id,
                "42",
                "9",
                "0",
                "127.0.0.1",
                "443",
                "1001:1002",
            ])
            .output()
            .unwrap();
        assert!(out.status.success());
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            "relay-guest-absent-v1\n"
        );
        assert!(!exec_marker.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn smolvm_cli_exposes_no_spawn_exec_escape_hatch_outside_vm_backend() {
        let cli_source = include_str!("backend/smolvm_cli.rs");
        assert!(!cli_source.contains("fn spawn_exec"));
        assert!(!cli_source.contains("\"exec\""));
        let private_child_source = include_str!("private_child.rs");
        let (prod_source, _) = private_child_source
            .split_once("mod tests {")
            .expect("private_child.rs has a tests module");
        assert!(!prod_source.contains("smolvm_cli"));
    }
}
