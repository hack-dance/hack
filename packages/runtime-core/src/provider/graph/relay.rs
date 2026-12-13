//! Guest allocations stay recorded until both process exit and allocation removal are confirmed.
use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Transport {
    #[default]
    #[serde(rename = "raw")]
    Raw,
    #[serde(rename = "reservation-v1")]
    ReservationV1,
}
impl Transport {
    fn argument(self) -> &'static str {
        match self {
            Self::Raw => "raw",
            Self::ReservationV1 => "reservation-v1",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Relay {
    #[serde(default)]
    pub transport: Transport,
    #[serde(default)]
    pub launch_serial: u64,
    pub binary_sha256: String,
    pub target_pid: u32,
    pub target_start: u64,
    pub port: u16,
}
impl Relay {
    pub(super) fn valid(&self) -> bool {
        (self.transport == Transport::Raw || self.launch_serial != 0)
            && self.launch_serial <= i64::MAX as u64
            && hex(&self.binary_sha256, 64)
            && (2..=i32::MAX as u32).contains(&self.target_pid)
            && (1..=i64::MAX as u64).contains(&self.target_start)
            && self.port != 0
    }
}
#[cfg(feature = "native-stream-relay")]
pub(super) fn payload() -> Result<(String, String), CandidateError> {
    static PAYLOAD: std::sync::OnceLock<(String, String)> = std::sync::OnceLock::new();
    let payload = PAYLOAD.get_or_init(|| {
        use base64::Engine as _;
        use sha2::{Digest, Sha256};
        use std::io::Write;
        let bytes = include_bytes!(concat!(env!("OUT_DIR"), "/stream-relay"));
        let hash = format!("{:x}", crate::Hex(Sha256::digest(bytes)));
        let mut zip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        zip.write_all(bytes).expect("in-memory gzip write");
        let input = base64::engine::general_purpose::STANDARD
            .encode(zip.finish().expect("in-memory gzip finish"));
        (hash, input)
    });
    if payload.1.len() > 48 * 1024 {
        return Err(error(
            "bridge_payload",
            "Relay exceeds bounded transport capacity.",
        ));
    }
    Ok(payload.clone())
}
#[cfg(not(feature = "native-stream-relay"))]
pub(super) fn payload() -> Result<(String, String), CandidateError> {
    Err(error(
        "bridge_unavailable",
        "Relay startup requires a native-stream-relay build.",
    ))
}
/// Start ticks of each target process, in order, from one guest call.
pub(super) fn target_starts(engine: &Engine<'_>, pids: &[u32]) -> Result<Vec<u64>, CandidateError> {
    let arguments = pids.iter().map(u32::to_string).collect::<Vec<_>>();
    let output = engine.guest().execute_cleanup(
        "for pid do test -r /proc/$pid/stat; sed 's/.*) //' /proc/$pid/stat | awk '{print $20}'; done",
        &arguments.iter().map(String::as_str).collect::<Vec<_>>(),
    )?;
    parse_target_starts(&output, pids.len())
}

fn parse_target_starts(output: &str, expected: usize) -> Result<Vec<u64>, CandidateError> {
    let refused = || error("bridge_target", "Cannot establish target process identity.");
    let starts = output
        .lines()
        .map(|line| {
            line.parse::<u64>()
                .ok()
                .filter(|v| *v > 0 && *v <= i64::MAX as u64 && v.to_string() == line)
                .ok_or_else(refused)
        })
        .collect::<Result<Vec<_>, _>>()?;
    if expected == 0 || starts.len() != expected || !output.ends_with('\n') {
        return Err(refused());
    }
    Ok(starts)
}

fn script(_run: &str, _action: &str) -> String {
    let script = include_str!("relay.sh").replace("# RELAY_FENCE", include_str!("relay-fence.sh"));
    #[cfg(test)]
    let script = {
        if std::env::var("HACK_LOCAL_GRAPH_RUN").ok().as_deref() == Some(_run) {
            match (
                _action,
                std::env::var("HACK_LOCAL_GRAPH_FAULT").ok().as_deref(),
            ) {
                ("stop", Some("bridge-normalization-closing-pending")) => script.replace(
                    " mv \"$control/pending\" \"$control/state\"",
                    " if test \"$1\" = closing; then exit 97; fi\n mv \"$control/pending\" \"$control/state\"",
                ),
                ("stop", Some("bridge-normalization-stopped-pending")) => script.replace(
                    " mv \"$control/pending\" \"$control/state\"",
                    " if test \"$1\" = stopped; then exit 97; fi\n mv \"$control/pending\" \"$control/state\"",
                ),
                ("stop", Some("bridge-normalization-socket-unlinked")) => script.replace(
                    "if test \"$serial\" -ne 0; then fence_write stopped; fi",
                    "exit 97",
                ),
                ("remove", Some("bridge-normalization-owner-unlinked")) => script.replace(
                    "rm \"$root/owner\"\n rmdir \"$root\"",
                    "rm \"$root/owner\"\n exit 97",
                ),
                _ => script,
            }
        } else {
            script
        }
    };
    script
}

fn arguments(
    engine: &Engine<'_>,
    slot: u8,
    assignment: &bridges::Assignment,
    action: &str,
) -> Result<Vec<String>, CandidateError> {
    let relay = assignment
        .relay
        .as_ref()
        .ok_or_else(|| error("bridge_relay", "Missing relay intent."))?;
    let marker = format!(
        "{}:{}:{}:{}",
        engine.guest().incarnation(),
        assignment.run,
        assignment.reservation,
        assignment.boot_id
    );
    Ok(vec![
        action.to_owned(),
        assignment.reservation.clone(),
        marker,
        engine.guest().socket_layout().bridge(slot),
        relay.binary_sha256.clone(),
        relay.target_pid.to_string(),
        relay.target_start.to_string(),
        relay.port.to_string(),
        relay.launch_serial.to_string(),
        slot.to_string(),
        relay.transport.argument().to_owned(),
    ])
}

/// Starts every selected relay from one guest call. Each start is the unchanged
/// per-slot `relay.sh start` (own slot fence, own allocation) run concurrently, so
/// their socket waits overlap. Every slot must confirm `running`; any other result
/// refuses with all launch intents retained for cleanup.
pub(super) fn start_all(
    engine: &Engine<'_>,
    selected: &[(u8, &bridges::Assignment)],
    input: &str,
) -> Result<(), CandidateError> {
    operate_all(engine, selected, "start", Some(input))
}

/// The batch counterpart of [`operate`] for `start`, `stop` and `remove`: one
/// guest call runs the unchanged per-slot script for every selected slot
/// concurrently, and every slot must confirm the action's own result. Stop and
/// remove keep cleanup admission (no allocation), as [`operate`] does.
pub(super) fn operate_all(
    engine: &Engine<'_>,
    selected: &[(u8, &bridges::Assignment)],
    action: &str,
    input: Option<&str>,
) -> Result<(), CandidateError> {
    let confirmed = match action {
        "start" => "running",
        "stop" => "stopped",
        "remove" => "removed",
        _ => return Err(error("bridge_relay", "Unsupported batch relay action.")),
    };
    if selected.is_empty() || (action == "start") != input.is_some() {
        return Err(error("bridge_relay", "Unsupported batch relay action."));
    }
    if selected.len() == 1 {
        let (slot, assignment) = selected[0];
        if action == "start" && !engine.is_fixture_active() {
            start_cached_or_upload(engine, slot, assignment, input.expect("start payload"))?;
        } else {
            let _ = operate(engine, slot, assignment, action, input)?;
        }
        return Ok(());
    }
    let mut args = Vec::with_capacity(2 + selected.len() * 11);
    // Every slot in a batch shares one run; tests select fault scripts by run.
    args.push(script(&selected[0].1.run, action));
    args.push(if input.is_some() { "stdin" } else { "none" }.to_owned());
    for (slot, assignment) in selected {
        args.extend(arguments(engine, *slot, assignment, action)?);
    }
    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
    let output = match input {
        Some(input) => {
            engine
                .guest()
                .execute(include_str!("relay-batch.sh"), &args, Some(input))?
        }
        None => engine
            .guest()
            .execute_cleanup(include_str!("relay-batch.sh"), &args)?,
    };
    confirm_batch(&output, selected.len(), confirmed)
}

/// Exactly one `<index> <confirmed>` line per selected slot, in any order.
fn confirm_batch(output: &str, expected: usize, confirmed: &str) -> Result<(), CandidateError> {
    let mut seen = std::collections::BTreeSet::new();
    let suffix = format!(" {confirmed}");
    let well_formed = output.ends_with('\n')
        && output.lines().all(|line| {
            line.strip_suffix(suffix.as_str())
                .and_then(|index| {
                    index
                        .parse::<usize>()
                        .ok()
                        .filter(|i| i.to_string() == index)
                })
                .is_some_and(|index| index < expected && seen.insert(index))
        });
    if expected == 0 || !well_formed || seen.len() != expected {
        return Err(error(
            "bridge_relay",
            "Unconfirmed relay operation; retain intent before recovery.",
        ));
    }
    Ok(())
}

fn start_cached_or_upload(
    engine: &Engine<'_>,
    slot: u8,
    assignment: &bridges::Assignment,
    input: &str,
) -> Result<(), CandidateError> {
    let cached_args = arguments(engine, slot, assignment, "start-cached")?;
    let cached_refs = cached_args.iter().map(String::as_str).collect::<Vec<_>>();
    let start_args = arguments(engine, slot, assignment, "start")?;
    let start_refs = start_args.iter().map(String::as_str).collect::<Vec<_>>();
    let script = script(&assignment.run, "start");
    start_cached_or_upload_with(
        &script,
        &cached_refs,
        &start_refs,
        input,
        |script, args, stdin| engine.guest().execute(script, args, stdin),
    )
}

fn start_cached_or_upload_with(
    script: &str,
    cached_args: &[&str],
    start_args: &[&str],
    input: &str,
    mut execute: impl FnMut(&str, &[&str], Option<&str>) -> Result<String, CandidateError>,
) -> Result<(), CandidateError> {
    match execute(script, cached_args, None)?.as_str() {
        "running\n" => Ok(()),
        "need-binary\n" => {
            if execute(script, start_args, Some(input))? == "running\n" {
                Ok(())
            } else {
                Err(error(
                    "bridge_relay",
                    "Unconfirmed relay operation; retain intent before recovery.",
                ))
            }
        }
        _ => Err(error(
            "bridge_relay",
            "Unconfirmed relay operation; retain intent before recovery.",
        )),
    }
}

pub(super) fn operate(
    engine: &Engine<'_>,
    slot: u8,
    assignment: &bridges::Assignment,
    action: &str,
    input: Option<&str>,
) -> Result<String, CandidateError> {
    let args = arguments(engine, slot, assignment, action)?;
    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
    let script = script(&assignment.run, action);
    let result = if action == "start" {
        engine.guest().execute(&script, &args, input)?
    } else {
        engine.guest().execute_cleanup(&script, &args)?
    };
    let confirmed = match action {
        "start" => result == "running\n",
        "inspect" | "inspect-retirement" => ["running\n", "exited\n"].contains(&result.as_str()),
        "stop" => result == "stopped\n",
        "remove" => result == "removed\n",
        _ => false,
    };
    if !confirmed {
        return Err(error(
            "bridge_relay",
            "Unconfirmed relay operation; retain intent before recovery.",
        ));
    }
    Ok(result.trim().to_owned())
}

/// Read-only proof for a partially removed reservation. An absent allocation
/// is accepted only with the exact slot's stopped fence in this guest boot.
#[cfg(target_os = "macos")]
pub(super) fn retirement_absence(
    engine: &Engine<'_>,
    slot: u8,
    assignment: &bridges::Assignment,
) -> Result<&'static str, CandidateError> {
    let relay = assignment.relay.as_ref().ok_or_else(|| {
        error(
            "graph_bridge_observation",
            "Missing relay intent during cleanup.",
        )
    })?;
    let slot_arg = slot.to_string();
    let serial_arg = relay.launch_serial.to_string();
    let socket = engine.guest().socket_layout().bridge(slot);
    let args = [
        assignment.reservation.as_str(),
        slot_arg.as_str(),
        serial_arg.as_str(),
        socket.as_str(),
    ];
    let result = engine
        .guest()
        .execute_cleanup(include_str!("relay-retired-absence.sh"), &args)?;
    match result.as_str() {
        "absent\n" => Ok("absent"),
        "present\n" => Ok("present"),
        _ => Err(error(
            "graph_bridge_observation",
            "Unconfirmed retired relay allocation; cleanup made no change.",
        )),
    }
}

/// Actual relay-child and listener identity captured before their guest receipts
/// are removed. The assignment separately binds boot, reservation and launch serial.
#[cfg(target_os = "macos")]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CleanupEvidence {
    pid: u32,
    start: u64,
    executable_device: u64,
    executable_inode: u64,
    socket_device: u64,
    socket_inode: u64,
    kernel_socket_inode: u64,
}
#[cfg(target_os = "macos")]
impl CleanupEvidence {
    pub(super) fn valid(&self) -> bool {
        (2..=i32::MAX as u32).contains(&self.pid)
            && (1..=i64::MAX as u64).contains(&self.start)
            && [
                self.executable_inode,
                self.socket_inode,
                self.kernel_socket_inode,
            ]
            .iter()
            .all(|id| *id > 0 && *id <= i64::MAX as u64)
    }
    fn parse(output: &str) -> Result<Self, CandidateError> {
        let fields = output
            .strip_suffix('\n')
            .ok_or_else(observation_refused)?
            .split(' ')
            .collect::<Vec<_>>();
        if fields.len() != 6 || fields[0] != "relay-captured-v1" {
            return Err(observation_refused());
        }
        let number = |value: &str| -> Result<u64, CandidateError> {
            let parsed = value.parse::<u64>().map_err(|_| observation_refused())?;
            if parsed.to_string() != value {
                return Err(observation_refused());
            }
            Ok(parsed)
        };
        let pair = |value: &str| -> Result<(u64, u64), CandidateError> {
            let (device, inode) = value.split_once(':').ok_or_else(observation_refused)?;
            Ok((number(device)?, number(inode)?))
        };
        let (executable_device, executable_inode) = pair(fields[3])?;
        let (socket_device, socket_inode) = pair(fields[4])?;
        let evidence = Self {
            pid: u32::try_from(number(fields[1])?).map_err(|_| observation_refused())?,
            start: number(fields[2])?,
            executable_device,
            executable_inode,
            socket_device,
            socket_inode,
            kernel_socket_inode: number(fields[5])?,
        };
        if !evidence.valid() {
            return Err(observation_refused());
        }
        Ok(evidence)
    }
}
#[cfg(target_os = "macos")]
fn observation_refused() -> CandidateError {
    error(
        "graph_bridge_observation",
        "Bridge cleanup requires complete same-boot reservation-v1 relay evidence; no guest mutation was performed.",
    )
}

// Each branch includes the same lock, identity and state checks. Keeping the
// two scripts separate lets the v2 agent dispatch each directly in argv.
#[cfg(any(test, target_os = "macos"))]
const OBSERVE_CAPTURE: &str = concat!(
    include_str!("relay-observe-lock.sh"),
    include_str!("relay-observe.sh")
);
#[cfg(any(test, target_os = "macos"))]
const OBSERVE_RETIRED: &str = concat!(
    include_str!("relay-observe-lock.sh"),
    include_str!("relay-observe-retired.sh")
);

#[cfg(target_os = "macos")]
fn observe_cleanup(
    engine: &Engine<'_>,
    slot: u8,
    assignment: &bridges::Assignment,
    evidence: Option<&CleanupEvidence>,
) -> Result<String, CandidateError> {
    let relay = assignment.relay.as_ref().ok_or_else(observation_refused)?;
    if !relay.valid()
        || relay.transport != Transport::ReservationV1
        || relay.launch_serial == 0
        || assignment.boot_id != engine.guest().boot_id()
        || !hex(&assignment.run, 32)
        || !hex(&assignment.reservation, 32)
        || evidence.is_some_and(|e| !e.valid())
    {
        return Err(observation_refused());
    }
    let args = [
        if evidence.is_some() {
            "retired".into()
        } else {
            "capture".into()
        },
        assignment.reservation.clone(),
        format!(
            "{}:{}:{}:{}",
            engine.guest().incarnation(),
            assignment.run,
            assignment.reservation,
            assignment.boot_id
        ),
        engine.guest().socket_layout().bridge(slot),
        relay.binary_sha256.clone(),
        relay.launch_serial.to_string(),
        slot.to_string(),
        evidence.map_or(0, |e| e.pid).to_string(),
        evidence.map_or(0, |e| e.start).to_string(),
        evidence.map_or(0, |e| e.kernel_socket_inode).to_string(),
    ];
    let borrowed = args.iter().map(String::as_str).collect::<Vec<_>>();
    let script = if evidence.is_some() {
        OBSERVE_RETIRED
    } else {
        OBSERVE_CAPTURE
    };
    let output = engine.guest().execute_cleanup(script, &borrowed)?;
    check_observation_stage(&output)?;
    Ok(output)
}

// Only fixed numeric diagnostics are surfaced; guest output is never copied into errors.
#[cfg(target_os = "macos")]
fn check_observation_stage(output: &str) -> Result<(), CandidateError> {
    if !output.starts_with("relay-observation-refused") {
        return Ok(());
    }
    let stages = [
        "arguments",
        "runtime root",
        "fence directory",
        "fence lock",
        "fence state",
        "capture phase",
        "allocation owner",
        "helper binary",
        "process receipt",
        "live process",
        "executable identity",
        "socket identity",
        "namespace socket",
        "listener descriptor",
        "retirement fence",
        "process retirement",
        "allocation absence",
        "socket path absence",
    ];
    for (index, stage) in stages.iter().enumerate() {
        if output == format!("relay-observation-refused {}\n", index + 1) {
            return Err(error(
                "graph_bridge_observation",
                format!(
                    "Bridge observation refused at stage {} ({stage}); no guest mutation was performed.",
                    index + 1
                ),
            ));
        }
    }
    Err(observation_refused())
}

/// Capture only a complete launched helper. Staging, legacy and uncertain fences
/// are explicit qualification gaps, never inferred to be empty or retired.
#[cfg(target_os = "macos")]
pub(super) fn capture_cleanup(
    engine: &Engine<'_>,
    slot: u8,
    assignment: &bridges::Assignment,
) -> Result<CleanupEvidence, CandidateError> {
    probe_cleanup(engine, slot, assignment)?.ok_or_else(observation_refused)
}

/// Only a canonical hint can request the independent retirement check. A lost
/// reply, malformed identity or failed observation must stop cleanup instead.
#[cfg(target_os = "macos")]
pub(super) fn probe_cleanup(
    engine: &Engine<'_>,
    slot: u8,
    assignment: &bridges::Assignment,
) -> Result<Option<CleanupEvidence>, CandidateError> {
    parse_cleanup_probe(&observe_cleanup(engine, slot, assignment, None)?)
}

#[cfg(target_os = "macos")]
fn parse_cleanup_probe(output: &str) -> Result<Option<CleanupEvidence>, CandidateError> {
    if output == "relay-needs-inspection-v1\n" {
        return Ok(None);
    }
    CleanupEvidence::parse(output).map(Some)
}
/// Canonical numeric-only metadata pins an already exited helper and the guest
/// allocation/fence identities throughout interrupted stop and removal.
#[cfg(target_os = "macos")]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct ExitedEvidence(String);
#[cfg(target_os = "macos")]
impl ExitedEvidence {
    pub(super) fn valid(&self) -> bool {
        let fields: Vec<_> = self.0.split(' ').collect();
        let canonical = |v: &str| {
            v.parse::<u64>()
                .is_ok_and(|n| n > 0 && n <= i64::MAX as u64 && n.to_string() == v)
        };
        fields.len() == 8
            && fields[0] == "relay-normalization-exited-v1"
            && canonical(fields[1])
            && canonical(fields[2])
            && fields[3..].iter().all(|v| {
                v.split_once(':').is_some_and(|(a, b)| {
                    a.parse::<u64>().is_ok_and(|n| n.to_string() == a) && canonical(b)
                })
            })
    }
}
#[cfg(target_os = "macos")]
fn observe_normalization(
    engine: &Engine<'_>,
    slot: u8,
    assignment: &bridges::Assignment,
    expected: Option<&ExitedEvidence>,
    finish_empty: bool,
) -> Result<String, CandidateError> {
    let relay = assignment.relay.as_ref().ok_or_else(observation_refused)?;
    if !relay.valid()
        || relay.transport != Transport::ReservationV1
        || relay.launch_serial == 0
        || assignment.boot_id != engine.guest().boot_id()
        || !hex(&assignment.reservation, 32)
        || !hex(&assignment.run, 32)
        || expected.is_some_and(|v| !v.valid())
    {
        return Err(observation_refused());
    }
    let args = [
        if finish_empty {
            "finish-empty".into()
        } else if expected.is_some() {
            "verify".into()
        } else {
            "capture".into()
        },
        assignment.reservation.clone(),
        format!(
            "{}:{}:{}:{}",
            engine.guest().incarnation(),
            assignment.run,
            assignment.reservation,
            assignment.boot_id
        ),
        engine.guest().socket_layout().bridge(slot),
        relay.binary_sha256.clone(),
        relay.launch_serial.to_string(),
        slot.to_string(),
        expected.map_or_else(String::new, |v| v.0.clone()),
    ];
    engine.guest().execute_cleanup(
        include_str!("relay-normalize-observe.sh"),
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    )
}
#[cfg(target_os = "macos")]
pub(super) fn normalization_selection(
    engine: &Engine<'_>,
    slot: u8,
    assignment: &bridges::Assignment,
) -> Result<Option<ExitedEvidence>, CandidateError> {
    let output = observe_normalization(engine, slot, assignment, None, false)?;
    if output == "relay-normalization-running\n" {
        capture_cleanup(engine, slot, assignment)?;
        return Ok(None);
    }
    let value = ExitedEvidence(
        output
            .strip_suffix('\n')
            .ok_or_else(observation_refused)?
            .into(),
    );
    if !value.valid() {
        return Err(observation_refused());
    }
    Ok(Some(value))
}
#[cfg(target_os = "macos")]
pub(super) fn verify_normalization(
    engine: &Engine<'_>,
    slot: u8,
    assignment: &bridges::Assignment,
    expected: &ExitedEvidence,
) -> Result<(), CandidateError> {
    if observe_normalization(engine, slot, assignment, Some(expected), false)?
        != "relay-normalization-verified\n"
    {
        return Err(observation_refused());
    }
    Ok(())
}

/// Resume only the final empty-directory window of this exact selected allocation.
#[cfg(target_os = "macos")]
pub(super) fn finish_normalization_removal(
    engine: &Engine<'_>,
    slot: u8,
    assignment: &bridges::Assignment,
    expected: &ExitedEvidence,
) -> Result<(), CandidateError> {
    if observe_normalization(engine, slot, assignment, Some(expected), true)?
        != "relay-normalization-verified\n"
    {
        return Err(observation_refused());
    }
    Ok(())
}
/// Independently verify captured generation retirement without invoking the helper,
/// editing its fence, or deleting allocations. This proves the actual helper
/// generation exited and its allocation/socket path vanished, not global descriptor
/// closure. Capture observes the helper's network namespace; no unrelated namespace
/// socket table is used as retirement evidence. A successor slot currently refuses.
#[cfg(target_os = "macos")]
pub(super) fn verify_cleanup(
    engine: &Engine<'_>,
    slot: u8,
    assignment: &bridges::Assignment,
    evidence: &CleanupEvidence,
) -> Result<(), CandidateError> {
    if observe_cleanup(engine, slot, assignment, Some(evidence))? != "relay-retired-v1\n" {
        return Err(observation_refused());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn relay_start_requires_private_compact_tmpfs_and_exact_slot() {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt, symlink};
        use std::os::unix::net::UnixListener;
        use std::process::Command;

        // A real Unix bind needs a short path even when TMPDIR is deep.
        let fixture = super::super::tests::Fixture(crate::private_test_root(
            std::path::Path::new("/tmp"),
            "hack-relay",
        ));
        let base = fixture.0.join("hack-local");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&base)
            .unwrap();
        let owner = base.metadata().unwrap();
        let compact = fixture.0.join("hb");
        let body = script("", "start");
        // Run the real launch checks up to payload staging. This fixture
        // substitutes the guest filesystem and uid, and needs no container netns.
        let prefix = body.split_once(" mkdir -m 700 \"$root\"").unwrap().0;
        let program =
            format!("findmnt() {{ printf '%s\\n' \"$RELAY_TEST_FILESYSTEM\"; }}\n{prefix}\nfi\n")
                .replace(
                    "test \"$(findmnt -n -o FSTYPE --target /run/hack-local)\" = tmpfs",
                    ":",
                )
                .replace("/run/hack-local", base.to_str().unwrap())
                .replace("/run/hb", compact.to_str().unwrap())
                .replace("0:0:", &format!("{}:{}:", owner.uid(), owner.gid()));
        #[cfg(target_os = "macos")]
        let program = program
            .replace("stat -c %u:%g:%a:%h", "/usr/bin/stat -f %u:%g:%Lp:%l")
            .replace("stat -c %u:%g:%a", "/usr/bin/stat -f %u:%g:%Lp")
            .replace("stat -c %s", "/usr/bin/stat -f %z")
            .replace("flock -w 7 9", ":");
        let run = |socket: &str, slot: &str, filesystem: &str| {
            // Each call represents an independent guest start selection.
            let controls = base.join("relay-slots");
            if controls.exists() {
                std::fs::remove_dir_all(controls).unwrap();
            }
            let path = socket
                .replace("/run/hack-local", base.to_str().unwrap())
                .replace("/run/hb", compact.to_str().unwrap());
            Command::new("/bin/sh")
                .env("RELAY_TEST_FILESYSTEM", filesystem)
                .args([
                    "-c",
                    &program,
                    "relay-start-test",
                    "start",
                    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "marker",
                    &path,
                    "digest",
                    "1",
                    "1",
                    "8080",
                    "1",
                    slot,
                    "reservation-v1",
                ])
                .output()
                .unwrap()
        };
        let legacy = super::super::super::PoolLayout::Legacy.bridge(0);
        assert!(run(&legacy, "0", "ext4").status.success());
        assert!(!compact.exists());

        let socket = super::super::super::PoolLayout::CompactV1.bridge(1);
        assert!(!run(&socket, "1", "tmpfs").status.success());
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&compact)
            .unwrap();
        assert!(!run(&socket, "1", "ext4").status.success());
        let result = run(&socket, "1", "tmpfs");
        assert!(result.status.success(), "{:?}", result.stderr);
        let listener = UnixListener::bind(compact.join("01")).unwrap();
        assert!(!run(&socket, "1", "tmpfs").status.success());
        drop(listener);
        std::fs::remove_file(compact.join("01")).unwrap();
        assert!(!run(&socket, "2", "tmpfs").status.success());

        std::fs::set_permissions(&compact, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!run(&socket, "1", "tmpfs").status.success());
        std::fs::remove_dir(&compact).unwrap();
        symlink(&base, &compact).unwrap();
        assert!(!run(&socket, "1", "tmpfs").status.success());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn remove_resumes_after_owner_unlink_only_for_empty_fenced_allocation() {
        use std::fs::{self, DirBuilder, File, OpenOptions};
        use std::os::fd::AsRawFd;
        use std::os::unix::{
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, symlink},
            net::UnixListener,
        };
        use std::process::Command;

        let fixture = super::super::tests::Fixture::new();
        let base = &fixture.0;
        let slot = base.join("relay-slots/slot-0");
        let allocation = "a".repeat(32);
        let root = base.join("graph-relays").join(&allocation);
        let socket = base.join("bridge-00.sock");
        let mut dirs = DirBuilder::new();
        dirs.mode(0o700).recursive(true);
        dirs.create(&slot).unwrap();
        dirs.create(&root).unwrap();
        let state = slot.join("state");
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&state)
            .unwrap();
        let owner = base.metadata().unwrap();
        let program = script("", "remove")
            .replace(
                "test \"$(findmnt -n -o FSTYPE --target /run/hack-local)\" = tmpfs",
                ":",
            )
            .replace("/run/hack-local", base.to_str().unwrap())
            .replace("0:0:", &format!("{}:{}:", owner.uid(), owner.gid()));
        let run = |identity: &str, generation: &str| {
            Command::new("/bin/sh")
                .args(["-c", &program, "relay-remove", "remove", identity, "marker"])
                .arg(&socket)
                .args(["digest", "1", "1", "1", generation, "0"])
                .output()
                .unwrap()
        };
        let write_phase = |phase| fs::write(&state, format!("7 {allocation} {phase}\n")).unwrap();
        write_phase("launching");
        assert!(!run(&allocation, "7").status.success());
        write_phase("stopped");
        for wrong_generation in ["0", "6", "8"] {
            assert!(!run(&allocation, wrong_generation).status.success());
        }
        assert!(!run(&"b".repeat(32), "7").status.success());
        let directory = File::open(base).unwrap();
        let listener = UnixListener::bind(format!(
            "/proc/self/fd/{}/bridge-00.sock",
            directory.as_raw_fd()
        ))
        .unwrap();
        assert!(!run(&allocation, "7").status.success());
        assert!(socket.exists());
        drop(listener);
        fs::remove_file(&socket).unwrap();
        let unknown = root.join(".unexpected");
        fs::write(&unknown, "keep").unwrap();
        assert!(!run(&allocation, "7").status.success());
        assert_eq!(fs::read(&unknown).unwrap(), b"keep");
        fs::remove_file(&unknown).unwrap();
        symlink("missing", root.join("owner")).unwrap();
        assert!(!run(&allocation, "7").status.success());
        fs::remove_file(root.join("owner")).unwrap();
        for phase in ["stopped", "discarded"] {
            write_phase(phase);
            let result = run(&allocation, "7");
            assert!(result.status.success(), "{:?}", result.stderr);
            assert_eq!(result.stdout, b"removed\n");
            assert!(!root.exists());
            assert_eq!(run(&allocation, "7").stdout, b"removed\n");
            dirs.create(&root).unwrap();
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn retirement_inspection_refuses_reused_pid_before_live_classification() {
        use std::process::Command;
        let fixture = super::super::tests::Fixture::new();
        let process = fixture.0.join("recorded-process-stat");
        std::fs::write(&process, "present").unwrap();
        let source = include_str!("relay.sh");
        let begin = source
            .find("if test \"$action\" = inspect-retirement && test -e")
            .unwrap();
        let end = begin + source[begin..].find("if alive; then").unwrap();
        let guard = source[begin..end].replace("/proc/$pid/stat", "$1/recorded-process-stat");
        let program = format!(
            "set -efu\naction=$2; current=$3; pid=42; born=100\nstart_ticks() {{ printf '%s\\n' \"$current\"; }}\n{guard}printf 'accepted\\n'\n"
        );
        let run = |action: &str, current: &str| {
            Command::new("/bin/sh")
                .args(["-c", &program, "retirement-pid-test"])
                .arg(&fixture.0)
                .args([action, current])
                .output()
                .unwrap()
        };
        assert!(!run("inspect-retirement", "101").status.success());
        assert_eq!(run("inspect-retirement", "100").stdout, b"accepted\n");
        assert_eq!(run("inspect", "101").stdout, b"accepted\n");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn retired_absence_requires_exact_stopped_fence_and_no_replaced_paths() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
        use std::process::Command;

        let fixture = super::super::tests::Fixture::new();
        let base = fixture.0.join("guest-relay-absence");
        let controls = base.join("relay-slots/slot-0");
        std::fs::create_dir_all(base.join("graph-relays")).unwrap();
        std::fs::create_dir_all(&controls).unwrap();
        for dir in [
            &base,
            &base.join("graph-relays"),
            &base.join("relay-slots"),
            &controls,
        ] {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let state = controls.join("state");
        let pending = controls.join("pending");
        let lock = controls.join("lock");
        let allocation = "a".repeat(32);
        std::fs::write(&lock, "").unwrap();
        std::fs::set_permissions(&lock, std::fs::Permissions::from_mode(0o600)).unwrap();
        let owner = base.metadata().unwrap();
        let script = include_str!("relay-retired-absence.sh")
            .replace(
                "test \"$(findmnt -n -o FSTYPE --target /run/hack-local)\" = tmpfs",
                ":",
            )
            .replace("/run/hack-local", base.to_str().unwrap())
            // Translate GNU guest stat formats to macOS stat while preserving
            // the real permission, link-count and size checks in this fixture.
            .replace("stat -c %u:%g:%a:%h", "/usr/bin/stat -f %u:%g:%Lp:%l")
            .replace("stat -c %u:%g:%a", "/usr/bin/stat -f %u:%g:%Lp")
            .replace("stat -c %s", "/usr/bin/stat -f %z")
            .replace("0:0", &format!("{}:{}", owner.uid(), owner.gid()))
            .replace("flock -w 7 9", ":");
        let run = |allocation: &str, serial: &str| {
            Command::new("/bin/sh")
                .args([
                    "-c",
                    &script,
                    "retired-absence-test",
                    allocation,
                    "0",
                    serial,
                    base.join("bridge-00.sock").to_str().unwrap(),
                ])
                .output()
                .unwrap()
        };
        let write_state = |value: String| {
            std::fs::write(&state, value).unwrap();
            std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o600)).unwrap();
        };
        write_state(format!("7 {allocation} stopped\n"));
        let valid = run(&allocation, "7");
        assert!(valid.status.success(), "{:?}", valid.stderr);
        assert_eq!(valid.stdout, b"absent\n");
        let wrong_slot_socket = base.join("bridge-01.sock");
        assert!(
            !Command::new("/bin/sh")
                .args([
                    "-c",
                    &script,
                    "retired-absence-test",
                    &allocation,
                    "0",
                    "7",
                    wrong_slot_socket.to_str().unwrap(),
                ])
                .status()
                .unwrap()
                .success()
        );
        assert!(!run(&"b".repeat(32), "7").status.success());
        assert!(!run(&allocation, "8").status.success());
        for phase in [
            "launching",
            "closing",
            "preparing",
            "discarded",
            "cancelled",
        ] {
            write_state(format!("7 {allocation} {phase}\n"));
            assert!(!run(&allocation, "7").status.success(), "{phase}");
        }
        write_state(format!("7 {allocation} stopped\n"));
        std::fs::write(&pending, format!("7 {allocation} stopped\n")).unwrap();
        assert!(!run(&allocation, "7").status.success());
        std::fs::remove_file(&pending).unwrap();
        let socket = base.join("bridge-00.sock");
        symlink("replaced", &socket).unwrap();
        assert!(!run(&allocation, "7").status.success());
        std::fs::remove_file(&socket).unwrap();
        let allocation_root = base.join("graph-relays").join(&allocation);
        symlink("replaced", &allocation_root).unwrap();
        assert!(!run(&allocation, "7").status.success());
        std::fs::remove_file(&allocation_root).unwrap();
        std::fs::create_dir(&allocation_root).unwrap();
        assert_eq!(run(&allocation, "7").stdout, b"present\n");
    }
    #[test]
    fn relay_observation_fits_direct_dispatch_with_boot_and_storage_checks() {
        for script in [OBSERVE_CAPTURE, OBSERVE_RETIRED] {
            // Reserve space for OwnedGuest::execute_mode's identity preamble.
            assert!(script.len() + 224 <= 4096);
            assert!(script.contains("flock -s -w 5 9\n"));
            assert!(!script.contains("fence_write"));
        }
    }

    #[test]
    fn observer_descriptor_loop_expands_only_its_controlled_glob() {
        use std::os::unix::fs::symlink;
        let directory = crate::unique_test_root(&std::env::temp_dir(), "hack-observe-glob");
        struct Remove(std::path::PathBuf);
        impl Drop for Remove {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _remove = Remove(directory.clone());
        std::fs::create_dir_all(directory.join("42/fd")).unwrap();
        symlink("socket:[999]", directory.join("42/fd/3")).unwrap();
        let script = OBSERVE_CAPTURE;
        let start = script.find("set +f\nfor fd").unwrap();
        let end = start + script[start..].find("set -f\n").unwrap() + "set -f\n".len();
        let loop_body = script[start..end].replace("/proc/", "\"$1\"/");
        let program = format!(
            "set -efu\npid=42; kernel=999; found=0; root=$1; external=$2\n{loop_body}test \"$found\" = 1\nset -- \"$root\"/42/fd/*\ntest \"$#\" = 1\ntest \"$1\" = \"$root/42/fd/*\"\nset -- \"$external\"\ntest \"$1\" = 'untrusted * field'\n"
        );
        let output = std::process::Command::new("/bin/sh")
            .args(["-c", &program, "observer-glob"])
            .arg(&directory)
            .arg("untrusted * field")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn cleanup_probe_distinguishes_retirement_from_uncertain_observation() {
        let hint = "relay-needs-inspection-v1\n";
        assert!(parse_cleanup_probe(hint).unwrap().is_none());
        for output in [
            "",
            hint.trim(),
            "relay-needs-inspection-v1\nextra\n",
            "relay-observation-refused 10\n",
            "exited\n",
        ] {
            assert!(parse_cleanup_probe(output).is_err());
        }
        let line = "relay-captured-v1 42 123 1:456 1:789 999\n";
        assert_eq!(
            parse_cleanup_probe(line).unwrap(),
            Some(CleanupEvidence::parse(line).unwrap())
        );
    }

    #[test]
    fn cleanup_hint_is_distinct_from_guest_failure_and_pid_reuse() {
        let hint = "relay-needs-inspection-v1\n";
        let fixture = super::super::tests::Fixture::new();
        let proc = fixture.0.join("42");
        let script = OBSERVE_CAPTURE;
        let preamble = &script[..script.find("action=$1;").unwrap()];
        let phase = &script
            [script.find("inspect_retirement()").unwrap()..script.find("stage=7\n").unwrap()];
        let process = script
            [script.find("stage=10\n").unwrap()..script.find("stage=11\n").unwrap()]
            .replace("/proc/$pid", "$root/42");
        let program = format!(
            "{preamble}root=$1; phase=$2; pid=42; born=123; stage=6\n{phase}{process}printf 'continue\\n'\n"
        );
        let run = |state: &str| {
            std::process::Command::new("/bin/sh")
                .args(["-c", &program, "probe-retirement-test"])
                .arg(&fixture.0)
                .arg(state)
                .output()
                .unwrap()
        };
        assert_eq!(run("launching").stdout, hint.as_bytes());
        assert_eq!(run("closing").stdout, hint.as_bytes());
        assert_eq!(run("other").stdout, b"relay-observation-refused 6\n");
        std::fs::create_dir(&proc).unwrap();
        assert_eq!(run("launching").stdout, b"relay-observation-refused 10\n");
        let write = |status: &str, born: u64| {
            std::fs::write(
                proc.join("stat"),
                format!("42 (relay ) name) {status} {}{born} 0\n", "1 ".repeat(18)),
            )
            .unwrap();
        };
        write("S", 123);
        assert_eq!(run("launching").stdout, b"continue\n");
        write("Z", 123);
        assert_eq!(run("launching").stdout, hint.as_bytes());
        for state in ["Z", "S"] {
            write(state, 124);
            assert_eq!(run("launching").stdout, b"relay-observation-refused 10\n");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn observation_stage_diagnostics_never_surface_arbitrary_guest_output() {
        let failure = check_observation_stage("relay-observation-refused 14\n").unwrap_err();
        assert!(failure.message.contains("stage 14 (listener descriptor)"));
        for invalid in [
            "relay-observation-refused 0\n",
            "relay-observation-refused 19\n",
            "relay-observation-refused 014\n",
            "relay-observation-refused PRIVATE_OUTPUT\n",
        ] {
            let failure = check_observation_stage(invalid).unwrap_err();
            assert!(!failure.message.contains("PRIVATE_OUTPUT"));
            assert!(!failure.message.contains("stage"));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn cleanup_evidence_parses_only_complete_canonical_child_identity() {
        let line = "relay-captured-v1 42 123 1:456 1:789 999\n";
        let evidence = CleanupEvidence::parse(line).unwrap();
        assert!(evidence.valid());
        assert_eq!(evidence.pid, 42);
        assert_eq!(evidence.start, 123);
        assert_eq!(evidence.kernel_socket_inode, 999);
        let encoded = serde_json::to_vec(&evidence).unwrap();
        assert_eq!(
            serde_json::from_slice::<CleanupEvidence>(&encoded).unwrap(),
            evidence
        );
        for invalid in [
            "relay-captured-v1 1 123 1:456 1:789 999\n",
            "relay-captured-v1 042 123 1:456 1:789 999\n",
            "relay-captured-v1 42 0 1:456 1:789 999\n",
            "relay-captured-v1 42 123 1:0 1:789 999\n",
            "relay-captured-v1 42 123 1:456 1:789 0\n",
            "relay-captured-v1 42 123 1:456 1:789 999",
            "relay-captured-v1 42 123 1:456 1:789 999\nextra\n",
            "relay-captured-v1 42 123 1:456:7 1:789 999\n",
            "relay-captured-v1 4294967296 123 1:456 1:789 999\n",
        ] {
            assert!(
                CleanupEvidence::parse(invalid).is_err(),
                "accepted {invalid:?}"
            );
        }
        let mut invalid: Value = serde_json::from_slice(&encoded).unwrap();
        invalid["pid"] = json!(0);
        assert!(
            !serde_json::from_value::<CleanupEvidence>(invalid.clone())
                .unwrap()
                .valid()
        );
        invalid["unknown"] = json!(true);
        assert!(serde_json::from_value::<CleanupEvidence>(invalid).is_err());
    }

    #[test]
    fn batch_confirms_only_exactly_one_running_line_per_slot() {
        confirm_batch("1 running\n0 running\n", 2, "running").unwrap();
        confirm_batch("0 stopped\n", 1, "stopped").unwrap();
        assert!(confirm_batch("0 running\n", 1, "stopped").is_err());
        for output in [
            "",
            "0 running\n",
            "0 running\n0 running\n",
            "0 running\n1 failed\n",
            "0 running\n2 running\n",
            "0 running\n01 running\n",
            "0 running\n1 running",
            "0 running\n1 running\nextra\n",
        ] {
            assert!(
                confirm_batch(output, 2, "running").is_err(),
                "accepted {output:?}"
            );
        }
        assert!(confirm_batch("", 0, "running").is_err());
    }

    #[test]
    fn target_starts_require_one_canonical_positive_value_per_pid() {
        assert_eq!(parse_target_starts("7\n9\n", 2).unwrap(), [7, 9]);
        for output in [
            "7\n",
            "7\n9",
            "7\n0\n",
            "7\n09\n",
            "7\n-9\n",
            "7\n9\n1\n",
            "",
        ] {
            assert!(
                parse_target_starts(output, 2).is_err(),
                "accepted {output:?}"
            );
        }
        assert!(
            parse_target_starts(&format!("{}\n", u64::MAX), 1).is_err(),
            "start ticks stay within the journal's signed range"
        );
    }

    /// Runs the production batch wrapper under /bin/sh with a stand-in per-slot
    /// script: every slot gets its own arguments and the whole payload, slots run
    /// concurrently, and a failed slot reports itself without hiding the others.
    #[test]
    fn batch_wrapper_runs_each_slot_with_its_arguments_and_the_payload() {
        let directory = crate::unique_test_root(&std::env::temp_dir(), "hack-relay-batch");
        struct Remove(std::path::PathBuf);
        impl Drop for Remove {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        std::fs::create_dir_all(&directory).unwrap();
        let _remove = Remove(directory.clone());
        // Stand-in for relay.sh: record arguments and stdin; slot "2" fails;
        // every slot waits for all three to have started (proves concurrency).
        let slot_script = format!(
            "set -eu\nprintf '%s\\n' \"$*\" > {dir}/args-${{10}}\ncat > {dir}/input-${{10}}\n: > {dir}/began-${{10}}\nfor i in $(seq 1 500); do test -e {dir}/began-0 && test -e {dir}/began-1 && test -e {dir}/began-2 && break; sleep .01; done\ntest -e {dir}/began-2\ntest \"${{10}}\" != 2\nprintf 'running\\n'\n",
            dir = directory.display()
        );
        let mut command = std::process::Command::new("/bin/sh");
        command
            .args(["-c", include_str!("relay-batch.sh"), "relay-batch"])
            .arg(&slot_script)
            .arg("stdin");
        for slot in 0..3 {
            command.args([
                "start",
                "r",
                "m",
                "s",
                "d",
                "1",
                "2",
                "3",
                "4",
                &slot.to_string(),
                "reservation-v1",
            ]);
        }
        let mut child = command
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write as _;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"cGF5bG9hZA==")
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        let mut lines = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        lines.sort();
        assert_eq!(lines, ["0 running", "1 running", "2 failed"]);
        assert!(confirm_batch("0 running\n1 running\n2 failed\n", 3, "running").is_err());
        for slot in 0..3 {
            assert_eq!(
                std::fs::read_to_string(directory.join(format!("args-{slot}"))).unwrap(),
                format!("start r m s d 1 2 3 4 {slot} reservation-v1\n")
            );
            assert_eq!(
                std::fs::read_to_string(directory.join(format!("input-{slot}"))).unwrap(),
                "cGF5bG9hZA==\n"
            );
        }
    }

    /// Stop and remove pass no input: each slot reads an empty stdin, never the
    /// caller's stream, and reports its own result word.
    #[test]
    fn batch_wrapper_without_input_gives_each_slot_an_empty_stdin() {
        let slot_script = "set -eu\ntest -z \"$(cat)\"\nprintf 'stopped\\n'\n";
        let mut command = std::process::Command::new("/bin/sh");
        command
            .args(["-c", include_str!("relay-batch.sh"), "relay-batch"])
            .args([slot_script, "none"]);
        for slot in 0..2 {
            command.args([
                "stop",
                "r",
                "m",
                "s",
                "d",
                "1",
                "2",
                "3",
                "4",
                &slot.to_string(),
                "reservation-v1",
            ]);
        }
        let output = command.stdin(std::process::Stdio::null()).output().unwrap();
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout).unwrap();
        confirm_batch(&text, 2, "stopped").unwrap();
        let bad = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                include_str!("relay-batch.sh"),
                "relay-batch",
                slot_script,
                "other",
            ])
            .output()
            .unwrap();
        assert!(!bad.status.success());
    }

    #[test]
    fn transport_receipts_preserve_legacy_raw_and_reject_unknown_protocols() {
        let mut value = json!({
            "launch_serial":7,"binary_sha256":"a".repeat(64),
            "target_pid":2,"target_start":1,"port":3000
        });
        let legacy: Relay = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(legacy.transport, Transport::Raw);
        assert!(legacy.valid());
        value["transport"] = json!("reservation-v1");
        let guarded: Relay = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(guarded.transport, Transport::ReservationV1);
        assert!(guarded.valid());
        assert_eq!(serde_json::to_value(&guarded).unwrap(), value);
        value["launch_serial"] = json!(0);
        assert!(
            !serde_json::from_value::<Relay>(value.clone())
                .unwrap()
                .valid()
        );
        value["transport"] = json!("unknown");
        assert!(serde_json::from_value::<Relay>(value).is_err());
    }

    #[test]
    fn cached_relay_same_metadata_tampered_bytes_refuses_before_fork() {
        use base64::Engine as _;
        use sha2::{Digest, Sha256};
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt;

        let dir = crate::unique_test_root(&std::env::temp_dir(), "hack-relay-tamper");
        struct Remove(std::path::PathBuf);
        impl Drop for Remove {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _remove = Remove(dir.clone());
        let run_local = dir.join("run-hack-local");
        let bin_dir = run_local.join("bin");
        let tools = dir.join("tools");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&tools).unwrap();
        std::fs::set_permissions(&bin_dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        // Portable shims that preserve real mode/link-count checks while normalizing
        // non-root test uid:gid to 0:0 and stubbing tmpfs mount inspection.
        let stat_shim = if cfg!(target_os = "macos") {
            "#!/bin/sh\nfmt=\"$2\"; path=\"$3\"\ncase \"$fmt\" in\n '%u:%g:%a') printf '0:0:%s\\n' \"$(/usr/bin/stat -f %Lp \"$path\")\" ;;\n '%u:%g:%a:%h') printf '0:0:%s:%s\\n' \"$(/usr/bin/stat -f %Lp \"$path\")\" \"$(/usr/bin/stat -f %l \"$path\")\" ;;\n '%s') /usr/bin/stat -f %z \"$path\" ;;\n *) exit 1 ;;\nesac\n"
        } else {
            "#!/bin/sh\nfmt=\"$2\"; path=\"$3\"\ncase \"$fmt\" in\n '%u:%g:%a') printf '0:0:%s\\n' \"$(/usr/bin/stat -c %a \"$path\")\" ;;\n '%u:%g:%a:%h') printf '0:0:%s:%s\\n' \"$(/usr/bin/stat -c %a \"$path\")\" \"$(/usr/bin/stat -c %h \"$path\")\" ;;\n '%s') /usr/bin/stat -c %s \"$path\" ;;\n *) exit 1 ;;\nesac\n"
        };
        let sha_shim = if cfg!(target_os = "macos") {
            "#!/bin/sh\nexec /usr/bin/shasum -a 256 \"$@\"\n"
        } else {
            "#!/bin/sh\nexec /usr/bin/sha256sum \"$@\"\n"
        };
        for (name, body) in [
            ("stat", stat_shim),
            ("sha256sum", sha_shim),
            ("findmnt", "#!/bin/sh\nprintf 'tmpfs\\n'\n"),
        ] {
            let p = tools.join(name);
            std::fs::write(&p, body).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let genuine = b"genuine-relay-binary-bytes";
        let digest = format!("{:x}", crate::Hex(Sha256::digest(genuine)));
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(genuine).unwrap();
        let payload = base64::engine::general_purpose::STANDARD.encode(gz.finish().unwrap());

        let cached = bin_dir.join(format!("stream-relay-{digest}"));
        std::fs::write(&cached, b"tampered-relay-binary-byte").unwrap();
        std::fs::set_permissions(&cached, std::fs::Permissions::from_mode(0o500)).unwrap();

        let fence_log = dir.join("fence-log");
        let script = include_str!("relay.sh")
            .replace("/run/hack-local", run_local.to_str().unwrap())
            .replace(
                "# RELAY_FENCE",
                &format!(
                    "serial=1\nfence_write() {{ printf '%s\\n' \"$1\" >> '{}'; exit 0; }}\n",
                    fence_log.display()
                ),
            );

        let invoke = |allocation: &str| {
            let mut child = std::process::Command::new("/bin/sh")
                .args([
                    "-c",
                    &script,
                    "relay-tamper-test",
                    "start",
                    allocation,
                    "owner-marker",
                    run_local.join("bridge-00.sock").to_str().unwrap(),
                    &digest,
                    "42",
                    "100",
                    "8080",
                    "1",
                    "0",
                    "reservation-v1",
                ])
                .env("PATH", format!("{}:/usr/bin:/bin", tools.display()))
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(payload.as_bytes())
                .unwrap();
            child.wait_with_output().unwrap()
        };

        // 1. Same-metadata tampered cached binary must refuse BEFORE copy, fence_write, or fork,
        //    and must not overwrite the pre-existing tampered file.
        let alloc1 = "a".repeat(32);
        let refused = invoke(&alloc1);
        assert!(
            !refused.status.success(),
            "tampered cached relay was accepted"
        );
        let root1 = run_local.join("graph-relays").join(&alloc1);
        assert!(!root1.join("relay").exists(), "tampered relay was copied");
        assert!(!root1.join("process").exists(), "tampered relay was forked");
        assert!(
            !fence_log.exists(),
            "launching fence written for tampered relay"
        );
        assert_eq!(
            std::fs::read(&cached).unwrap(),
            b"tampered-relay-binary-byte"
        );

        // 2. Genuine cached binary with matching SHA-256 passes both cached_binary and
        //    pre-exec check_binary and reaches fence_write launching.
        std::fs::set_permissions(&cached, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::write(&cached, genuine).unwrap();
        std::fs::set_permissions(&cached, std::fs::Permissions::from_mode(0o500)).unwrap();
        let alloc2 = "b".repeat(32);
        let accepted = invoke(&alloc2);
        assert!(
            accepted.status.success(),
            "genuine cached relay rejected: {}",
            String::from_utf8_lossy(&accepted.stderr)
        );
        assert_eq!(std::fs::read_to_string(&fence_log).unwrap(), "launching\n");
        assert_eq!(
            std::fs::read(run_local.join("graph-relays").join(&alloc2).join("relay")).unwrap(),
            genuine
        );
    }

    #[test]
    fn start_cached_or_upload_with_hits_cache_with_zero_stdin_and_falls_back_on_miss() {
        let cached_args = ["start-cached", "alloc", "marker"];
        let start_args = ["start", "alloc", "marker"];

        // 1. Warm cache hit: 1 call, None stdin.
        let mut warm_calls: Vec<(String, Option<String>)> = Vec::new();
        start_cached_or_upload_with(
            "relay-script",
            &cached_args,
            &start_args,
            "encoded-relay",
            |_script, args, stdin| {
                warm_calls.push((args[0].to_owned(), stdin.map(str::to_owned)));
                Ok("running\n".into())
            },
        )
        .unwrap();
        assert_eq!(warm_calls, vec![("start-cached".into(), None)]);

        // 2. Cold miss: 2 calls — start-cached (None) -> need-binary -> start (Some(payload)).
        let mut cold_calls: Vec<(String, Option<String>)> = Vec::new();
        start_cached_or_upload_with(
            "relay-script",
            &cached_args,
            &start_args,
            "encoded-relay",
            |_script, args, stdin| {
                cold_calls.push((args[0].to_owned(), stdin.map(str::to_owned)));
                if args[0] == "start-cached" {
                    Ok("need-binary\n".into())
                } else {
                    Ok("running\n".into())
                }
            },
        )
        .unwrap();
        assert_eq!(
            cold_calls,
            vec![
                ("start-cached".into(), None),
                ("start".into(), Some("encoded-relay".into())),
            ]
        );

        // 3. Unexpected output on start-cached fails closed without uploading.
        let mut bad_calls = 0usize;
        let err = start_cached_or_upload_with(
            "relay-script",
            &cached_args,
            &start_args,
            "encoded-relay",
            |_script, _args, _stdin| {
                bad_calls += 1;
                Ok("unexpected\n".into())
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "bridge_relay");
        assert_eq!(bad_calls, 1);
    }

    #[test]
    fn relay_start_cached_returns_need_binary_without_side_effects_when_cache_absent() {
        use sha2::{Digest, Sha256};
        use std::os::unix::fs::PermissionsExt;

        let dir = crate::unique_test_root(&std::env::temp_dir(), "hack-relay-start-cached");
        struct Remove(std::path::PathBuf);
        impl Drop for Remove {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _remove = Remove(dir.clone());
        let run_local = dir.join("run-local");
        let tools = dir.join("tools");
        let bin_dir = run_local.join("bin");
        std::fs::create_dir_all(&run_local).unwrap();
        std::fs::create_dir_all(&tools).unwrap();

        let stat_shim = if cfg!(target_os = "macos") {
            "#!/bin/sh\nfmt=\"$2\"; path=\"$3\"\ncase \"$fmt\" in\n '%u:%g:%a') printf '0:0:%s\\n' \"$(/usr/bin/stat -f %Lp \"$path\")\" ;;\n '%u:%g:%a:%h') printf '0:0:%s:%s\\n' \"$(/usr/bin/stat -f %Lp \"$path\")\" \"$(/usr/bin/stat -f %l \"$path\")\" ;;\n '%s') /usr/bin/stat -f %z \"$path\" ;;\n *) exit 1 ;;\nesac\n"
        } else {
            "#!/bin/sh\nfmt=\"$2\"; path=\"$3\"\ncase \"$fmt\" in\n '%u:%g:%a') printf '0:0:%s\\n' \"$(/usr/bin/stat -c %a \"$path\")\" ;;\n '%u:%g:%a:%h') printf '0:0:%s:%s\\n' \"$(/usr/bin/stat -c %a \"$path\")\" \"$(/usr/bin/stat -c %h \"$path\")\" ;;\n '%s') /usr/bin/stat -c %s \"$path\" ;;\n *) exit 1 ;;\nesac\n"
        };
        let sha_shim = if cfg!(target_os = "macos") {
            "#!/bin/sh\nexec /usr/bin/shasum -a 256 \"$@\"\n"
        } else {
            "#!/bin/sh\nexec /usr/bin/sha256sum \"$@\"\n"
        };
        for (name, body) in [
            ("stat", stat_shim),
            ("sha256sum", sha_shim),
            ("findmnt", "#!/bin/sh\nprintf 'tmpfs\\n'\n"),
        ] {
            let p = tools.join(name);
            std::fs::write(&p, body).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let genuine = b"genuine-relay-binary-bytes";
        let digest = format!("{:x}", crate::Hex(Sha256::digest(genuine)));
        let fence_log = dir.join("fence-log");
        let script = include_str!("relay.sh")
            .replace("/run/hack-local", run_local.to_str().unwrap())
            .replace(
                "# RELAY_FENCE",
                &format!(
                    "serial=1\nfence_write() {{ printf '%s\\n' \"$1\" >> '{}'; exit 0; }}\n",
                    fence_log.display()
                ),
            );

        let invoke_cached = |allocation: &str| {
            std::process::Command::new("/bin/sh")
                .args([
                    "-c",
                    &script,
                    "relay-start-cached-test",
                    "start-cached",
                    allocation,
                    "owner-marker",
                    run_local.join("bridge-00.sock").to_str().unwrap(),
                    &digest,
                    "42",
                    "100",
                    "8080",
                    "1",
                    "0",
                    "reservation-v1",
                ])
                .env("PATH", format!("{}:/usr/bin:/bin", tools.display()))
                .stdin(std::process::Stdio::null())
                .output()
                .unwrap()
        };

        // 1. Cache absent: emits need-binary\n with zero side effects (no graph-relays dir or fence).
        let alloc1 = "c".repeat(32);
        let miss = invoke_cached(&alloc1);
        assert!(miss.status.success());
        assert_eq!(miss.stdout, b"need-binary\n");
        assert!(!run_local.join("graph-relays").exists());
        assert!(!fence_log.exists());

        // 2. Genuine cached binary present: runs full start path with empty stdin.
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::set_permissions(&bin_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let cached = bin_dir.join(format!("stream-relay-{digest}"));
        std::fs::write(&cached, genuine).unwrap();
        std::fs::set_permissions(&cached, std::fs::Permissions::from_mode(0o500)).unwrap();
        let alloc2 = "d".repeat(32);
        let hit = invoke_cached(&alloc2);
        assert!(
            hit.status.success(),
            "cached start failed: {}",
            String::from_utf8_lossy(&hit.stderr)
        );
        assert_eq!(std::fs::read_to_string(&fence_log).unwrap(), "launching\n");
        assert_eq!(
            std::fs::read(run_local.join("graph-relays").join(&alloc2).join("relay")).unwrap(),
            genuine
        );
    }
}
