//! Linux process identity from procfs. Birth identity uses boot UUID plus
//! monotonic start ticks, never wall time, PID or argv alone. Every executable read is bracketed by
//! matching kernel birth records; recovery never adopts a replacement process.
use super::{CandidateError, MemoryUsage, ProcessIdentity, io, verify};
use std::{
    fs,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Record {
    pub start_micros: u64,
    pub boot_id: String,
    pub uid: u32,
    parent: i32,
    pub zombie: bool,
}

fn unavailable() -> CandidateError {
    CandidateError::new(
        "process_identity_unavailable",
        "Cannot establish Linux process identity from procfs; preserve unknown resources.",
    )
}

pub(super) fn valid_boot_id(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
            }
        })
}

fn stat_fields(input: &str) -> Result<(i32, u64, bool), CandidateError> {
    let (_, tail) = input.rsplit_once(") ").ok_or_else(unavailable)?;
    let fields: Vec<&str> = tail.split_whitespace().collect();
    let parent = fields
        .get(1)
        .ok_or_else(unavailable)?
        .parse()
        .map_err(|_| unavailable())?;
    let start = fields
        .get(19)
        .ok_or_else(unavailable)?
        .parse()
        .map_err(|_| unavailable())?;
    Ok((parent, start, fields.first() == Some(&"Z")))
}

pub(super) fn record(pid: i32) -> Result<Record, CandidateError> {
    if pid <= 1 {
        return Err(unavailable());
    }
    let directory = PathBuf::from(format!("/proc/{pid}"));
    let before = fs::metadata(&directory).map_err(io)?;
    let (parent, ticks, zombie) =
        stat_fields(&fs::read_to_string(directory.join("stat")).map_err(io)?)?;
    let boot_id = fs::read_to_string("/proc/sys/kernel/random/boot_id").map_err(io)?;
    let boot_id = boot_id.trim();
    if !valid_boot_id(boot_id) {
        return Err(unavailable());
    }
    // SAFETY: sysconf(_SC_CLK_TCK) queries a static kernel clock tick constant with no pointer arguments.
    let frequency = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let frequency = u64::try_from(frequency)
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(unavailable)?;
    let start_micros = ticks
        .checked_mul(1_000_000)
        .map(|ticks| ticks / frequency)
        .filter(|value| *value > 0)
        .ok_or_else(unavailable)?;
    let after = fs::metadata(directory).map_err(io)?;
    if before.uid() != after.uid() || before.ino() != after.ino() {
        return Err(unavailable());
    }
    Ok(Record {
        start_micros,
        boot_id: boot_id.to_owned(),
        uid: before.uid(),
        parent,
        zombie,
    })
}

pub fn observe(pid: i32) -> Result<ProcessIdentity, CandidateError> {
    let first = record(pid)?;
    if first.zombie {
        return Err(unavailable());
    }
    let executable = fs::read_link(format!("/proc/{pid}/exe")).map_err(io)?;
    if !executable.is_absolute()
        || executable.as_os_str().as_bytes().ends_with(b" (deleted)")
        || first != record(pid)?
    {
        return Err(unavailable());
    }
    Ok(ProcessIdentity {
        pid,
        start_micros: first.start_micros,
        uid: first.uid,
        executable,
        linux_boot_id: Some(first.boot_id),
    })
}

pub fn executable_running(binary: &Path) -> Result<bool, CandidateError> {
    // SAFETY: geteuid takes no arguments and has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let expected = binary.canonicalize().map_err(io)?;
    for entry in fs::read_dir("/proc").map_err(io)? {
        let entry = entry.map_err(io)?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|value| value.parse::<i32>().ok())
        else {
            continue;
        };
        if pid <= 1 || pid == std::process::id() as i32 {
            continue;
        }
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(io(error)),
        };
        if metadata.uid() != uid {
            continue;
        }
        let first = match record(pid) {
            Ok(first) => first,
            Err(_) if !super::alive(pid)? => continue,
            Err(error) => return Err(error),
        };
        if first.zombie {
            continue;
        }
        let observed = match observe(pid) {
            Ok(observed) => observed,
            Err(_) if !super::alive(pid)? => continue,
            Err(error) => return Err(error),
        };
        if observed.executable != expected {
            continue;
        }
        verify(&observed, &observe(pid)?, &expected, uid)?;
        if first != record(pid)? {
            return Err(unavailable());
        }
        return Ok(true);
    }
    Ok(false)
}

/// Linux reports RSS, not Mach physical footprint. The legacy footprint field
/// aliases RSS here and must not be compared as the same metric across hosts.
pub fn memory_usage(pid: i32) -> Result<MemoryUsage, CandidateError> {
    let first = record(pid)?;
    let status = fs::read_to_string(format!("/proc/{pid}/status")).map_err(io)?;
    let kib = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))
        .and_then(|value| value.split_whitespace().next())
        .and_then(|value| value.parse::<u64>().ok())
        .ok_or_else(unavailable)?;
    if first != record(pid)? {
        return Err(unavailable());
    }
    let bytes = kib.checked_mul(1024).ok_or_else(unavailable)?;
    Ok(MemoryUsage {
        resident_bytes: bytes,
        physical_footprint_bytes: bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_comm_may_contain_spaces_and_closing_parentheses() {
        let mut fields = vec!["S", "123"];
        fields.extend(std::iter::repeat_n("0", 17));
        fields.push("456");
        assert_eq!(
            stat_fields(&format!("99 (a ) tricky name) {}", fields.join(" "))).unwrap(),
            (123, 456, false)
        );
        assert!(stat_fields("bad stat").is_err());
    }

    #[test]
    fn observes_current_process_and_refuses_changed_birth() {
        let observed = observe(std::process::id() as i32).unwrap();
        assert_eq!(
            observed.executable,
            std::env::current_exe().unwrap().canonicalize().unwrap()
        );
        assert!(observed.start_micros > 0);
        let mut changed = observed.clone();
        changed.start_micros += 1;
        assert!(verify(&changed, &observed, &observed.executable, observed.uid).is_err());
        assert!(memory_usage(observed.pid).unwrap().resident_bytes > 0);
        assert!(observe(1).is_err());
    }

    #[test]
    fn boot_binding_survives_serialization_and_legacy_records_stay_uncertain() {
        let observed = observe(std::process::id() as i32).unwrap();
        let encoded = serde_json::to_vec(&observed).unwrap();
        let retained: ProcessIdentity = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(observed, retained);
        assert!(!super::super::incarnation_gone(&retained).unwrap());
        let mut legacy = retained.clone();
        legacy.linux_boot_id = None;
        assert!(super::super::incarnation_gone(&legacy).is_err());
        assert!(verify(&legacy, &observed, &observed.executable, observed.uid).is_err());
        let mut previous_boot = retained;
        previous_boot.linux_boot_id = Some("00000000-0000-0000-0000-000000000000".into());
        assert!(super::super::incarnation_gone(&previous_boot).unwrap());
        for invalid in ["", "truncated", "AAAAAAAA-AAAA-AAAA-AAAA-AAAAAAAAAAAA"] {
            previous_boot.linux_boot_id = Some(invalid.into());
            assert!(super::super::incarnation_gone(&previous_boot).is_err());
        }
    }
}
