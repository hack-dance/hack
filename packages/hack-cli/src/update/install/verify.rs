//! Probe only checksum-verified files in the private binary stage.
//! Compare staged peers with one another: they can use a newer protocol
//! than the running updater.
use super::{Result, slot::Slot};
use crate::{
    host::Program,
    installation::{self, COMPILER, SUPERVISOR},
    process::Task,
    settings,
};
use std::{process::Command, sync::atomic::AtomicUsize, time::Duration};

fn probe(slot: &Slot, arg: &str, signal: &AtomicUsize) -> Option<String> {
    let file = slot.next.as_ref()?;
    file.verify(&slot.stage, signal).ok()?;
    let mut command = Program::isolated(Command::new(&slot.stage).current_dir("/").arg(arg))?;
    let result = Task::capture_bounded(
        &mut command,
        &[],
        signal,
        Duration::from_secs(10),
        65536,
        65536,
    )
    .ok()?;
    if !result.status.success() {
        return None;
    }
    file.verify(&slot.stage, signal).ok()?;
    Some(settings::trim(std::str::from_utf8(&result.stdout).ok()?).into())
}

fn protocol(line: &str) -> bool {
    fn field(raw: &str, key: &str) -> bool {
        raw.strip_prefix(key)
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    }
    let mut iter = line.split(' ');
    matches!((iter.next(),iter.next(),iter.next(),iter.next(),iter.next()),(Some("hack-lifecycle-supervisor"),Some(version),Some(protocol),Some(incremental),None)
    if !version.is_empty()&&!version.chars().any(char::is_whitespace)&&field(protocol,"protocol=")&&field(incremental,"incremental="))
}

pub(super) fn staged(slots: &[Slot], version: &str, signal: &AtomicUsize) -> Result<()> {
    let get = |name| slots.iter().find(|s| s.key == name);
    let cli =
        get("hack").ok_or("Release checksum inventory omits hack; installation unchanged.")?;
    let compat = get("hack-cli-compat");
    let version = format!("hack v{version}");
    for slot in [Some(cli), compat].into_iter().flatten() {
        if probe(slot, "--version", signal).as_ref() != Some(&version) {
            return Err("Downloaded CLI version does not match the selected release; installation unchanged.".into());
        }
    }
    let arg = hack_lifecycle_supervisor::HANDSHAKE;
    let Some(expected) = probe(cli, arg, signal).filter(|line| protocol(line)) else {
        if compat.is_some() {
            return Err("Rust release CLI did not complete the companion handshake. Installation unchanged.".into());
        }
        return Ok(());
    };
    if let Some(other) = compat
        && probe(other, arg, signal).as_ref() != Some(&expected)
    {
        return Err(
            "Compatibility CLI does not match the Rust lifecycle protocol. Installation unchanged."
                .into(),
        );
    }
    if get(SUPERVISOR)
        .and_then(|s| probe(s, "--version", signal))
        .as_ref()
        != Some(&expected)
    {
        return Err("Release lifecycle supervisor companion is missing or does not match its CLI; installation unchanged.".into());
    }
    if !get(COMPILER)
        .and_then(|s| probe(s, "--protocol", signal))
        .is_some_and(|out| installation::matches(COMPILER, out.as_bytes()))
    {
        return Err("Release config compiler companion is missing or does not match its CLI; installation unchanged.".into());
    }
    Ok(())
}
