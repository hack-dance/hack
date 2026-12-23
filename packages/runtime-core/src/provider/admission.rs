use super::Profile;
use super::process::Clock;
#[cfg(any(target_os = "macos", test))]
use super::process::{clean_command, run};
use crate::{AdmissionDiagnostic, AdmissionReason, CandidateError};
use serde::Serialize;
use std::path::Path;
use std::time::Duration;

pub const FREE_MEMORY_FLOOR: u64 = 16 * 1024 * 1024 * 1024;
const RESEARCH_DISK_FLOOR_GIB: u64 = 100;
const DEVELOPMENT_HOST_DISK_RESERVE_GIB: u64 = 16;

/// The sysctl exports dispatch pressure masks, not XNU's internal pressure enum.
/// Unknown/missing observations never authorize allocation or live effects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum MemoryPressureState {
    Normal,
    Warning,
    Critical,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct MemoryPressure {
    pub memory_pressure_level: Option<u32>,
    pub memory_pressure_state: MemoryPressureState,
}

impl MemoryPressure {
    pub fn parse(text: &str) -> Self {
        Self::from_level(text.trim().parse().ok())
    }

    pub fn from_level(level: Option<u32>) -> Self {
        Self {
            memory_pressure_level: level,
            memory_pressure_state: match level {
                Some(1) => MemoryPressureState::Normal,
                Some(2) => MemoryPressureState::Warning,
                Some(4) => MemoryPressureState::Critical,
                _ => MemoryPressureState::Unknown,
            },
        }
    }

    /// The state a refusal reports: the parsed one, or `unknown` for a level and state
    /// that do not belong together.
    fn reported_state(self) -> &'static str {
        if self != Self::from_level(self.memory_pressure_level) {
            return "unknown";
        }
        match self.memory_pressure_state {
            MemoryPressureState::Normal => "normal",
            MemoryPressureState::Warning => "warning",
            MemoryPressureState::Critical => "critical",
            MemoryPressureState::Unknown => "unknown",
        }
    }

    fn admitted(self, profile: Profile) -> bool {
        self == Self::from_level(self.memory_pressure_level)
            && matches!(
                (profile, self.memory_pressure_state),
                (_, MemoryPressureState::Normal)
                    | (Profile::Development, MemoryPressureState::Warning)
            )
    }
}

#[cfg(any(target_os = "macos", test))]
fn thermal_normal(text: &str) -> bool {
    text.contains("No thermal warning level has been recorded")
        && text.contains("No performance warning level has been recorded")
}

fn disk_floor_bytes(profile: Profile) -> u64 {
    let gib = match profile {
        Profile::Research => RESEARCH_DISK_FLOOR_GIB,
        // Reserve the declared VM storage and overlay ceilings plus space for
        // host work. The research qualification floor is not a dev requirement.
        Profile::Development => {
            u64::from(profile.storage_gib() + profile.overlay_gib())
                + DEVELOPMENT_HOST_DISK_RESERVE_GIB
        }
    };
    gib * 1024 * 1024 * 1024
}

fn load_ceiling(profile: Profile) -> Option<f64> {
    match profile {
        Profile::Research => Some(8.0),
        // Load average includes unrelated host jobs and is not a safety signal
        // for an interactive development VM. Pressure and thermal checks remain.
        Profile::Development => None,
    }
}

#[derive(Debug, Serialize)]
pub struct Admission {
    pub profile: Profile,
    pub host_supported: bool,
    pub free_memory_bytes: Option<u64>,
    pub minimum_free_memory_bytes: u64,
    pub free_plus_file_cache_estimate_bytes: Option<u64>,
    pub memory_budget_basis: &'static str,
    #[serde(flatten)]
    pub memory_pressure: MemoryPressure,
    /// Compatibility only: true means literally normal, never an admitted warning.
    pub memory_pressure_normal: bool,
    pub disk_free_bytes: Option<u64>,
    pub minimum_disk_free_bytes: u64,
    pub disk_budget_basis: &'static str,
    pub one_minute_load: Option<f64>,
    pub load_ceiling: Option<f64>,
    pub thermal_normal: bool,
    pub swapouts: Option<u64>,
    pub admitted: bool,
    pub reasons: Vec<String>,
    /// For a fresh-budget sample beside a created stopped Development pool: the closed code
    /// explaining why its retained disks did not qualify for the host reserve.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retained_reserve_refusal: Option<&'static str>,
}

pub fn parse_free_memory(text: &str) -> Result<u64, CandidateError> {
    let page_size = text
        .split("page size of ")
        .nth(1)
        .and_then(|s| s.split_whitespace().next())
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|v| *v > 0);
    let pages = text
        .lines()
        .find_map(|line| line.strip_prefix("Pages free:"))
        .and_then(|s| s.trim().trim_end_matches('.').parse::<u64>().ok());
    page_size
        .zip(pages)
        .and_then(|(a, b)| a.checked_mul(b))
        .ok_or_else(|| {
            CandidateError::new(
                "admission_unavailable",
                "Cannot parse vm_stat; refusing admission.",
            )
        })
}

/// An estimate, not guaranteed allocatable memory. Subtract speculative pages
/// from free first to avoid counting them again in external/file-backed pages.
/// Do not include active, inactive, compressed or purgeable totals separately.
pub fn parse_cache_headroom(text: &str) -> Result<u64, CandidateError> {
    let free = parse_free_memory(text)?;
    let size = text
        .split("page size of ")
        .nth(1)
        .and_then(|s| s.split_whitespace().next())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let pages = |label: &str| -> Result<u64, CandidateError> {
        text.lines()
            .find_map(|line| line.strip_prefix(label))
            .and_then(|s| s.trim().trim_end_matches('.').parse::<u64>().ok())
            .and_then(|n| n.checked_mul(size))
            .ok_or_else(|| {
                CandidateError::new(
                    "admission_unavailable",
                    "Cannot observe file-cache estimate.",
                )
            })
    };
    free.saturating_sub(pages("Pages speculative:")?)
        .checked_add(pages("File-backed pages:")?)
        .ok_or_else(|| {
            CandidateError::new("admission_unavailable", "File-cache estimate overflow.")
        })
}

#[cfg(target_os = "macos")]
const ADMISSION_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

#[cfg(any(target_os = "macos", test))]
fn parse_swapouts(text: &str) -> Result<u64, CandidateError> {
    text.lines()
        .find_map(|line| line.strip_prefix("Swapouts:"))
        .and_then(|s| s.trim().trim_end_matches('.').parse().ok())
        .ok_or_else(|| CandidateError::new("admission_unavailable", "Cannot observe swapouts."))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VmSnapshot {
    free_memory_bytes: u64,
    free_plus_file_cache_estimate_bytes: Option<u64>,
    swapouts: u64,
}

#[cfg(any(target_os = "macos", test))]
impl VmSnapshot {
    fn parse_vm_stat(text: &str, include_cache_headroom: bool) -> Result<Self, CandidateError> {
        let free_memory_bytes = parse_free_memory(text)?;
        let free_plus_file_cache_estimate_bytes = if include_cache_headroom {
            Some(parse_cache_headroom(text)?)
        } else {
            None
        };
        let swapouts = parse_swapouts(text)?;
        Ok(Self {
            free_memory_bytes,
            free_plus_file_cache_estimate_bytes,
            swapouts,
        })
    }
}

#[cfg(any(target_os = "macos", test))]
struct HostProbeCommands {
    vm_stat: std::process::Command,
    pressure: std::process::Command,
    thermal: std::process::Command,
}

#[cfg(target_os = "macos")]
impl HostProbeCommands {
    fn apple_platform() -> Self {
        let vm_stat = clean_command(Path::new("/usr/bin/vm_stat"));
        let mut pressure = clean_command(Path::new("/usr/sbin/sysctl"));
        pressure.args(["-n", "kern.memorystatus_vm_pressure_level"]);
        let mut thermal = clean_command(Path::new("/usr/bin/pmset"));
        thermal.args(["-g", "therm"]);
        Self {
            vm_stat,
            pressure,
            thermal,
        }
    }
}

struct HostProbeObservation {
    vm: VmSnapshot,
    memory_pressure: MemoryPressure,
    thermal_normal: bool,
}

#[cfg(any(target_os = "macos", test))]
type ProbeTask<'a> = Box<dyn FnOnce() -> Result<String, CandidateError> + Send + 'a>;

#[cfg(any(target_os = "macos", test))]
fn run_three_probes_with<F1, F2, F3, S>(
    vm: F1,
    pressure: F2,
    thermal: F3,
    mut spawn_worker: S,
) -> Result<(String, String, String), CandidateError>
where
    F1: FnOnce() -> Result<String, CandidateError> + Send,
    F2: FnOnce() -> Result<String, CandidateError> + Send,
    F3: FnOnce() -> Result<String, CandidateError>,
    S: for<'scope, 'env> FnMut(
        &'scope std::thread::Scope<'scope, 'env>,
        &'static str,
        ProbeTask<'env>,
    ) -> std::io::Result<
        std::thread::ScopedJoinHandle<'scope, Result<String, CandidateError>>,
    >,
{
    std::thread::scope(|scope| {
        let vm_handle = spawn_worker(scope, "hack-admission-vm", Box::new(vm)).map_err(|_| {
            CandidateError::new(
                "admission_unavailable",
                "Cannot start host VM probe worker.",
            )
        })?;
        let pressure_handle =
            match spawn_worker(scope, "hack-admission-pressure", Box::new(pressure)) {
                Ok(handle) => handle,
                Err(_) => {
                    // Always settle the already-running worker before returning so no
                    // scoped work outlives the error boundary.
                    let _ = vm_handle.join();
                    return Err(CandidateError::new(
                        "admission_unavailable",
                        "Cannot start host memory-pressure probe worker.",
                    ));
                }
            };
        let thermal_res = thermal();
        let vm_res = vm_handle.join().unwrap_or_else(|_| {
            Err(CandidateError::new(
                "admission_unavailable",
                "Host VM probe worker terminated unexpectedly.",
            ))
        });
        let pressure_res = pressure_handle.join().unwrap_or_else(|_| {
            Err(CandidateError::new(
                "admission_unavailable",
                "Host memory-pressure probe worker terminated unexpectedly.",
            ))
        });
        Ok((vm_res?, pressure_res?, thermal_res?))
    })
}

/// Observe host VM counters, memory pressure, and thermal status concurrently
/// through Apple's bounded platform subprocesses.
///
/// Each probe runs via [`run`] with a per-probe `timeout` budget starting once
/// its child is spawned; total caller latency also includes spawn overhead and
/// kill/reap settlement on timeout. Running `vm_stat` and `sysctl` on fallible
/// scoped workers alongside `pmset` on the caller thread overlaps the three
/// subprocesses (~15 ms steady state on Apple Silicon) while guaranteeing every
/// overdue child is killed and reaped and every started worker joins before
/// returning.
#[cfg(any(target_os = "macos", test))]
fn observe_host_probes_with(
    mut commands: HostProbeCommands,
    timeout: Duration,
    include_cache_headroom: bool,
) -> Result<HostProbeObservation, CandidateError> {
    let (vm_text, pressure_text, thermal_text) = run_three_probes_with(
        || run(&mut commands.vm_stat, timeout),
        || run(&mut commands.pressure, timeout),
        || run(&mut commands.thermal, timeout),
        |scope, name, task| {
            std::thread::Builder::new()
                .name(name.into())
                .spawn_scoped(scope, task)
        },
    )?;
    let vm = VmSnapshot::parse_vm_stat(&vm_text, include_cache_headroom)?;
    let memory_pressure = MemoryPressure::parse(&pressure_text);
    let thermal_ok = thermal_normal(&thermal_text);
    Ok(HostProbeObservation {
        vm,
        memory_pressure,
        thermal_normal: thermal_ok,
    })
}

#[cfg(target_os = "macos")]
fn observe_host_probes(
    include_cache_headroom: bool,
) -> Result<HostProbeObservation, CandidateError> {
    observe_host_probes_with(
        HostProbeCommands::apple_platform(),
        ADMISSION_PROBE_TIMEOUT,
        include_cache_headroom,
    )
}

/// Groundwork telemetry reader for a future Linux VM provider.
///
/// Startup admission (`probe_with_disk_budget`) still refuses non-Apple-Silicon
/// hosts before reading Linux telemetry, and Linux `observe_host_probes` always
/// leaves `thermal_normal = false` so `validate_operating` refuses Linux samples
/// until a Linux thermal/performance contract is defined.
#[cfg(target_os = "linux")]
fn observe_vm_snapshot() -> Result<VmSnapshot, CandidateError> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").map_err(super::state::io)?;
    let vmstat = std::fs::read_to_string("/proc/vmstat").map_err(super::state::io)?;
    linux_vm_snapshot(&meminfo, &vmstat)
}

#[cfg(any(target_os = "linux", test))]
fn linux_vm_snapshot(meminfo: &str, vmstat: &str) -> Result<VmSnapshot, CandidateError> {
    fn unique_prefixed<'a>(input: &'a str, key: &str) -> Option<&'a str> {
        let mut matches = input.lines().filter_map(|line| line.strip_prefix(key));
        let value = matches.next()?;
        matches.next().is_none().then_some(value)
    }
    fn bytes(input: &str, key: &str) -> Option<u64> {
        let mut fields = unique_prefixed(input, key)?.split_whitespace();
        let value = fields.next()?.parse::<u64>().ok()?;
        if fields.next()? != "kB" || fields.next().is_some() {
            return None;
        }
        value.checked_mul(1024)
    }
    let invalid = || {
        CandidateError::new(
            "admission_unavailable",
            "Cannot parse Linux host memory statistics; refusing admission.",
        )
    };
    let free = bytes(meminfo, "MemFree:").ok_or_else(invalid)?;
    let available = bytes(meminfo, "MemAvailable:").ok_or_else(invalid)?;
    let total = bytes(meminfo, "MemTotal:").ok_or_else(invalid)?;
    if total == 0 || available > total || free > total {
        return Err(invalid());
    }
    let swapouts = unique_prefixed(vmstat, "pswpout ")
        .and_then(|value| {
            let mut fields = value.split_whitespace();
            let count = fields.next()?.parse::<u64>().ok()?;
            fields.next().is_none().then_some(count)
        })
        .ok_or_else(invalid)?;
    Ok(VmSnapshot {
        free_memory_bytes: free,
        free_plus_file_cache_estimate_bytes: Some(available),
        swapouts,
    })
}

/// Groundwork PSI reader for a future Linux VM provider. Returns `Unknown` when
/// `/proc/pressure/memory` is unavailable, malformed, or ambiguous.
#[cfg(target_os = "linux")]
fn observe_memory_pressure() -> MemoryPressure {
    let Ok(pressure) = std::fs::read_to_string("/proc/pressure/memory") else {
        return MemoryPressure::from_level(None);
    };
    linux_memory_pressure(&pressure)
}

#[cfg(any(target_os = "linux", test))]
fn linux_memory_pressure(pressure: &str) -> MemoryPressure {
    let average = |prefix| {
        let mut lines = pressure
            .lines()
            .filter_map(|line| line.strip_prefix(prefix));
        let line = lines.next()?;
        if lines.next().is_some() {
            return None;
        }
        let mut avg10s = line
            .split_whitespace()
            .filter_map(|field| field.strip_prefix("avg10="));
        let raw = avg10s.next()?;
        if avg10s.next().is_some() {
            return None;
        }
        let value = raw.parse::<f64>().ok()?;
        (value.is_finite() && (0.0..=100.0).contains(&value)).then_some(value)
    };
    let level = match (average("some "), average("full ")) {
        (Some(_), Some(full)) if full >= 5.0 => Some(4),
        (Some(some), Some(_)) if some >= 10.0 => Some(2),
        (Some(_), Some(_)) => Some(1),
        _ => None,
    };
    MemoryPressure::from_level(level)
}

/// Groundwork host probe collector for a future Linux VM provider.
///
/// Linux does not yet define an admitted thermal/performance guard, so
/// `thermal_normal` is unconditionally `false`. Startup admission still refuses
/// Linux hosts before calling this helper, and `validate_operating` refuses any
/// Linux operating sample with `runtime_pressure` (`thermal_failed=true`).
#[cfg(target_os = "linux")]
fn observe_host_probes(
    include_cache_headroom: bool,
) -> Result<HostProbeObservation, CandidateError> {
    let mut vm = observe_vm_snapshot()?;
    if !include_cache_headroom {
        vm.free_plus_file_cache_estimate_bytes = None;
    }
    Ok(HostProbeObservation {
        vm,
        memory_pressure: observe_memory_pressure(),
        thermal_normal: false,
    })
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn observe_host_probes(
    _include_cache_headroom: bool,
) -> Result<HostProbeObservation, CandidateError> {
    Err(CandidateError::new(
        "admission_unavailable",
        "Host VM statistics are only available on macOS and Linux.",
    ))
}

#[cfg(test)]
mod linux_telemetry_tests {
    use super::*;

    #[test]
    fn linux_memavailable_is_not_double_counted_as_file_cache() {
        let vm = linux_vm_snapshot(
            "MemTotal: 10000 kB\nMemFree: 2000 kB\nMemAvailable: 6000 kB\nCached: 5000 kB",
            "pswpout 42\n",
        )
        .unwrap();
        assert_eq!(vm.free_memory_bytes, 2000 * 1024);
        assert_eq!(vm.free_plus_file_cache_estimate_bytes, Some(6000 * 1024));
        assert_eq!(vm.swapouts, 42);
        assert!(
            linux_vm_snapshot(
                "MemTotal: 0 kB\nMemFree: 1 kB\nMemAvailable: 2 kB",
                "pswpout 0"
            )
            .is_err()
        );
        assert!(linux_vm_snapshot("MemTotal: 10000 kB\nMemFree: 1 kB", "pswpout 0").is_err());
    }

    #[test]
    fn linux_vm_snapshot_rejects_duplicates_wrong_units_and_overflow() {
        let valid_mem = "MemTotal: 10000 kB\nMemFree: 2000 kB\nMemAvailable: 6000 kB\n";
        let valid_vmstat = "pswpout 7\n";
        for (mem, vmstat) in [
            // Duplicate meminfo counters.
            (
                "MemTotal: 10000 kB\nMemTotal: 20000 kB\nMemFree: 2000 kB\nMemAvailable: 6000 kB\n",
                valid_vmstat,
            ),
            (
                "MemTotal: 10000 kB\nMemFree: 2000 kB\nMemFree: 1000 kB\nMemAvailable: 6000 kB\n",
                valid_vmstat,
            ),
            (
                "MemTotal: 10000 kB\nMemFree: 2000 kB\nMemAvailable: 6000 kB\nMemAvailable: 5000 kB\n",
                valid_vmstat,
            ),
            // Duplicate or trailing-token pswpout counters.
            (valid_mem, "pswpout 7\npswpout 8\n"),
            (valid_mem, "pswpout 7 extra\n"),
            // Wrong units, missing unit, or trailing tokens.
            (
                "MemTotal: 10000 MB\nMemFree: 2000 kB\nMemAvailable: 6000 kB\n",
                valid_vmstat,
            ),
            (
                "MemTotal: 10000 kB\nMemFree: 2000 B\nMemAvailable: 6000 kB\n",
                valid_vmstat,
            ),
            (
                "MemTotal: 10000 kB\nMemFree: 2000 kB\nMemAvailable: 6000 kb\n",
                valid_vmstat,
            ),
            (
                "MemTotal: 10000 kB\nMemFree: 2000\nMemAvailable: 6000 kB\n",
                valid_vmstat,
            ),
            (
                "MemTotal: 10000 kB extra\nMemFree: 2000 kB\nMemAvailable: 6000 kB\n",
                valid_vmstat,
            ),
            // KiB -> bytes multiplication overflow (u64::MAX / 1024 + 1 = 18014398509481984).
            (
                "MemTotal: 18014398509481984 kB\nMemFree: 2000 kB\nMemAvailable: 6000 kB\n",
                valid_vmstat,
            ),
            (
                "MemTotal: 18446744073709551615 kB\nMemFree: 2000 kB\nMemAvailable: 6000 kB\n",
                valid_vmstat,
            ),
        ] {
            let err = linux_vm_snapshot(mem, vmstat).unwrap_err();
            assert_eq!(
                err.code, "admission_unavailable",
                "mem={mem:?} vmstat={vmstat:?}"
            );
        }
    }

    #[test]
    fn linux_psi_distinguishes_normal_warning_critical_and_unknown() {
        for (some, full, expected) in [
            (0.0, 0.0, Some(1)),
            (10.0, 0.0, Some(2)),
            (10.0, 5.0, Some(4)),
        ] {
            assert_eq!(
                linux_memory_pressure(&format!("some avg10={some}\nfull avg10={full}"))
                    .memory_pressure_level,
                expected
            );
        }
        for input in [
            "",
            "some avg10=NaN\nfull avg10=0",
            "some avg10=0",
            "some avg10=0\nfull avg10=101",
            "some avg10=-0.1\nfull avg10=0",
            // Duplicate rows or duplicate avg10 fields must refuse as Unknown.
            "some avg10=0\nsome avg10=25\nfull avg10=0",
            "some avg10=0\nfull avg10=0\nfull avg10=50",
            "some avg10=0 avg10=25\nfull avg10=0",
            "some avg10=0\nfull avg10=0 avg10=50",
        ] {
            assert_eq!(
                linux_memory_pressure(input).memory_pressure_state,
                MemoryPressureState::Unknown,
                "input={input:?}"
            );
        }
    }

    #[test]
    fn linux_operating_sample_boundary_refuses_unverified_thermal_status() {
        let vm = linux_vm_snapshot(
            "MemTotal: 67108864 kB\nMemFree: 33554432 kB\nMemAvailable: 50331648 kB\n",
            "pswpout 0\n",
        )
        .unwrap();
        let sample = OperatingSample {
            free_memory_bytes: vm.free_memory_bytes,
            free_plus_file_cache_estimate_bytes: vm.free_plus_file_cache_estimate_bytes.unwrap(),
            memory_pressure: linux_memory_pressure("some avg10=0.00\nfull avg10=0.00\n"),
            thermal_normal: false,
            swapouts: vm.swapouts,
        };
        for profile in [Profile::Research, Profile::Development] {
            let err = validate_operating(&sample, 0, 0, profile).unwrap_err();
            assert_eq!(err.code, "runtime_pressure");
            assert!(
                err.message.contains("thermal_failed=true"),
                "unexpected error: {}",
                err.message
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_admission_boundary_refuses_startup_and_operating_guards() {
        let startup = probe(Path::new("/tmp")).unwrap();
        assert!(!startup.host_supported);
        assert!(!startup.admitted);
        assert_eq!(refusal(&startup), vec![AdmissionReason::Host]);
        assert_eq!(rejected(&startup).code, "admission_rejected");

        let op = operating_sample().unwrap();
        assert!(!op.thermal_normal);
        let err = validate_operating(&op, op.swapouts, 0, Profile::Development).unwrap_err();
        assert_eq!(err.code, "runtime_pressure");
        assert!(
            err.message.contains("thermal_failed=true"),
            "unexpected error: {}",
            err.message
        );
    }
}

#[derive(Debug, Serialize)]
pub struct OperatingSample {
    pub free_memory_bytes: u64,
    pub free_plus_file_cache_estimate_bytes: u64,
    #[serde(flatten)]
    pub memory_pressure: MemoryPressure,
    pub thermal_normal: bool,
    pub swapouts: u64,
}

#[cfg(any(target_os = "macos", test))]
fn operating_sample_with(
    commands: HostProbeCommands,
    timeout: Duration,
) -> Result<OperatingSample, CandidateError> {
    let observed = observe_host_probes_with(commands, timeout, true)?;
    let free_plus_file_cache_estimate_bytes = observed
        .vm
        .free_plus_file_cache_estimate_bytes
        .ok_or_else(|| {
            CandidateError::new(
                "admission_unavailable",
                "Cannot observe file-cache estimate.",
            )
        })?;
    Ok(OperatingSample {
        free_memory_bytes: observed.vm.free_memory_bytes,
        free_plus_file_cache_estimate_bytes,
        memory_pressure: observed.memory_pressure,
        thermal_normal: observed.thermal_normal,
        swapouts: observed.vm.swapouts,
    })
}

pub fn operating_sample() -> Result<OperatingSample, CandidateError> {
    #[cfg(target_os = "macos")]
    {
        operating_sample_with(HostProbeCommands::apple_platform(), ADMISSION_PROBE_TIMEOUT)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let observed = observe_host_probes(true)?;
        let free_plus_file_cache_estimate_bytes = observed
            .vm
            .free_plus_file_cache_estimate_bytes
            .ok_or_else(|| {
            CandidateError::new(
                "admission_unavailable",
                "Cannot observe file-cache estimate.",
            )
        })?;
        Ok(OperatingSample {
            free_memory_bytes: observed.vm.free_memory_bytes,
            free_plus_file_cache_estimate_bytes,
            memory_pressure: observed.memory_pressure,
            thermal_normal: observed.thermal_normal,
            swapouts: observed.vm.swapouts,
        })
    }
}

pub fn validate_operating(
    sample: &OperatingSample,
    baseline_swapouts: u64,
    footprint: u64,
    profile: Profile,
) -> Result<(), CandidateError> {
    let budget = profile.provider_memory_budget_bytes();
    // A provider can exceed the provisional guest-plus-overhead estimate while
    // the host remains healthy. Require matching additional host headroom for
    // that excess instead of permanently fencing an already-running graph.
    let excess_footprint = footprint.saturating_sub(budget);
    let headroom_floor = profile
        .operating_host_reserve_bytes(sample.memory_pressure.memory_pressure_state)
        .saturating_add(excess_footprint);
    let headroom_failed = sample.free_plus_file_cache_estimate_bytes < headroom_floor;
    let pressure_failed = !sample.memory_pressure.admitted(profile);
    let swap_failed = sample.swapouts != baseline_swapouts;
    let thermal_failed = !sample.thermal_normal;
    if headroom_failed || pressure_failed || swap_failed || thermal_failed {
        // Fixed labels and numeric observations only: callers can safely classify
        // the failed predicates without capturing provider output or environment.
        return Err(CandidateError::new(
            "runtime_pressure",
            format!(
                "{profile:?} effects paused: runtime_pressure headroom_failed={headroom_failed} pressure_failed={pressure_failed} swap_failed={swap_failed} thermal_failed={thermal_failed} pressure_state={:?} pressure_level={:?} headroom_bytes={} headroom_floor_bytes={headroom_floor} swapouts_baseline={baseline_swapouts} swapouts_current={} provider_footprint_bytes={footprint} provider_budget_bytes={budget} provider_excess_bytes={excess_footprint}. Inspect and stop owned capacity if pressure persists.",
                sample.memory_pressure.memory_pressure_state,
                sample.memory_pressure.memory_pressure_level,
                sample.free_plus_file_cache_estimate_bytes,
                sample.swapouts,
            ),
        ));
    }
    Ok(())
}

pub fn probe(path: &Path) -> Result<Admission, CandidateError> {
    probe_for(path, Profile::Research)
}

pub fn probe_for(path: &Path, profile: Profile) -> Result<Admission, CandidateError> {
    probe_with_disk_budget(path, profile, OwnedPool::Fresh)
}

/// Which existing Development disk allocation an admission may treat as already paid.
/// Only the lifecycle's admission-pool selection names an owned pool, after proving it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OwnedPool {
    /// No proven allocation: charge the declared storage, overlay and host reserve.
    Fresh,
    /// An independently verified live development pool.
    Running,
    /// An exactly clean stopped development pool whose verified retained disks a
    /// restart reuses without `machine create`.
    Stopped,
}

/// Only the lifecycle's independently verified development pool may use this budget.
pub(super) fn probe_owned_development(
    path: &Path,
    owned: OwnedPool,
) -> Result<Admission, CandidateError> {
    probe_with_disk_budget(path, Profile::Development, owned)
}

fn disk_budget(profile: Profile, owned: OwnedPool) -> (u64, &'static str) {
    match (profile, owned) {
        (Profile::Research, _) => (disk_floor_bytes(profile), "research-floor"),
        (Profile::Development, OwnedPool::Fresh) => (
            disk_floor_bytes(profile),
            "new-pool-storage-overlay-host-reserve",
        ),
        (Profile::Development, OwnedPool::Running) => (
            DEVELOPMENT_HOST_DISK_RESERVE_GIB * 1024 * 1024 * 1024,
            "verified-live-owned-pool-host-reserve",
        ),
        (Profile::Development, OwnedPool::Stopped) => (
            DEVELOPMENT_HOST_DISK_RESERVE_GIB * 1024 * 1024 * 1024,
            "verified-stopped-owned-pool-host-reserve",
        ),
    }
}

/// The fixed refusal for free disk below the selected budget, or none when it fits.
fn disk_shortfall(profile: Profile, owned: OwnedPool, available: u64) -> Option<&'static str> {
    if available >= disk_budget(profile, owned).0 {
        return None;
    }
    Some(match (profile, owned) {
        (Profile::Research, _) => "Free disk is below the 100 GiB research floor.",
        (Profile::Development, OwnedPool::Fresh) => {
            "Free disk is below the development VM storage and host reserve budget."
        }
        (Profile::Development, OwnedPool::Running) => {
            "Free disk is below the host reserve for the verified running development pool."
        }
        (Profile::Development, OwnedPool::Stopped) => {
            "Free disk is below the host reserve for the verified stopped development pool."
        }
    })
}

/// Every startup predicate `sample` fails, in the probe's order and from the sample's own
/// observations: what a refused start carries beside the probe's sentences, so a frontend
/// can state the numbers (HACK-3001). A predicate whose observation is missing names
/// nothing here.
pub(super) fn refusal(sample: &Admission) -> Vec<AdmissionReason> {
    if !sample.host_supported {
        return vec![AdmissionReason::Host];
    }
    let mut reasons = Vec::new();
    let headroom = match sample.profile {
        Profile::Research => sample.free_memory_bytes,
        Profile::Development => sample.free_plus_file_cache_estimate_bytes,
    };
    if let Some(available_bytes) =
        headroom.filter(|bytes| *bytes < sample.minimum_free_memory_bytes)
    {
        reasons.push(AdmissionReason::Memory {
            available_bytes,
            required_bytes: sample.minimum_free_memory_bytes,
            basis: sample.memory_budget_basis,
        });
    }
    if !sample.memory_pressure.admitted(sample.profile) {
        reasons.push(AdmissionReason::MemoryPressure {
            state: sample.memory_pressure.reported_state(),
        });
    }
    if sample
        .load_ceiling
        .zip(sample.one_minute_load)
        .is_some_and(|(ceiling, load)| load >= ceiling)
    {
        reasons.push(AdmissionReason::Load);
    }
    if let Some(free_bytes) = sample
        .disk_free_bytes
        .filter(|free| *free < sample.minimum_disk_free_bytes)
    {
        let fresh = disk_budget(Profile::Development, OwnedPool::Fresh).1;
        reasons.push(AdmissionReason::Disk {
            free_bytes,
            required_bytes: sample.minimum_disk_free_bytes,
            basis: sample.disk_budget_basis,
            // Only a start that would create the pool pays for its disks; say what the
            // next start, with the pool in place, needs.
            existing_pool_required_bytes: (sample.disk_budget_basis == fresh)
                .then(|| disk_budget(Profile::Development, OwnedPool::Stopped).0),
        });
    }
    if !sample.thermal_normal {
        reasons.push(AdmissionReason::Thermal);
    }
    reasons
}

/// The `admission_rejected` error for a sample that does not qualify: the probe's own
/// sentences, as before, and the closed [`refusal`].
pub(super) fn rejected(sample: &Admission) -> CandidateError {
    CandidateError::new(
        "admission_rejected",
        if sample.reasons.is_empty() {
            String::from("A required startup resource observation is not admitted.")
        } else {
            sample.reasons.join(" ")
        },
    )
    .with_admission(refusal(sample))
}

/// The `admission_rejected` error for a swapout count that changed between two samples of
/// one start, with the caller's fixed sentence.
pub(super) fn swapouts_changed(message: &'static str) -> CandidateError {
    CandidateError::new("admission_rejected", message).with_admission(vec![AdmissionReason::Swap])
}

/// What `runtime probe --profile` prints: the sample and, when it does not qualify, the
/// closed refusal a refused start would carry, so a frontend explains both the same way.
#[derive(Debug, Serialize)]
pub struct Report {
    #[serde(flatten)]
    pub sample: Admission,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refusal: Option<AdmissionDiagnostic>,
}

impl From<Admission> for Report {
    fn from(sample: Admission) -> Self {
        let reasons = if sample.admitted {
            Vec::new()
        } else {
            refusal(&sample)
        };
        Self {
            sample,
            refusal: (!reasons.is_empty()).then_some(AdmissionDiagnostic {
                version: 1,
                reasons,
            }),
        }
    }
}

/// Whether an admitted Development sample also passes the unchanged fresh-allocation budget.
/// Free disk is the only predicate that depends on the disk basis, so an admitted sample
/// whose observed free disk fits the fresh budget is admitted on that budget too.
pub(super) fn fits_fresh_budget(sample: &Admission) -> bool {
    sample.profile == Profile::Development
        && sample.admitted
        && sample.reasons.is_empty()
        && sample.disk_free_bytes.is_some_and(|free| {
            disk_shortfall(Profile::Development, OwnedPool::Fresh, free).is_none()
        })
}

/// Record a sample that [`fits_fresh_budget`] on the fresh-allocation budget, exactly as a
/// start without an owned pool would have recorded the same observation.
pub(super) fn rebase_fresh(sample: &mut Admission) {
    debug_assert!(fits_fresh_budget(sample));
    let (minimum, basis) = disk_budget(Profile::Development, OwnedPool::Fresh);
    sample.minimum_disk_free_bytes = minimum;
    sample.disk_budget_basis = basis;
    sample.retained_reserve_refusal = None;
}

#[cfg(test)]
std::thread_local! {
    static TEST_ADMITTED_DEVELOPMENT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Test-only thread-local synthetic admitted sample for driving `start_pool` in unit tests
/// across Linux and resource-constrained CI hosts without weakening production admission.
#[cfg(test)]
pub(super) fn set_test_admitted_development(enabled: bool) {
    TEST_ADMITTED_DEVELOPMENT.with(|flag| flag.set(enabled));
}

fn probe_with_disk_budget(
    path: &Path,
    profile: Profile,
    owned: OwnedPool,
) -> Result<Admission, CandidateError> {
    #[cfg(test)]
    if profile == Profile::Development && TEST_ADMITTED_DEVELOPMENT.with(std::cell::Cell::get) {
        let min_mem = profile.minimum_free_memory_bytes();
        let (min_disk, disk_basis) = disk_budget(profile, owned);
        return Ok(Admission {
            profile,
            host_supported: true,
            free_memory_bytes: Some(min_mem.saturating_mul(2)),
            minimum_free_memory_bytes: min_mem,
            free_plus_file_cache_estimate_bytes: Some(min_mem.saturating_mul(2)),
            memory_budget_basis: "free-plus-file-cache-estimate",
            memory_pressure_normal: true,
            memory_pressure: MemoryPressure::from_level(Some(1)),
            disk_free_bytes: Some(min_disk.saturating_mul(2)),
            minimum_disk_free_bytes: min_disk,
            disk_budget_basis: disk_basis,
            one_minute_load: Some(0.5),
            load_ceiling: None,
            thermal_normal: true,
            swapouts: Some(0),
            admitted: true,
            reasons: Vec::new(),
            retained_reserve_refusal: None,
        });
    }
    let supported = cfg!(all(target_os = "macos", target_arch = "aarch64"));
    let mut result = Admission {
        profile,
        host_supported: supported,
        free_memory_bytes: None,
        minimum_free_memory_bytes: profile.minimum_free_memory_bytes(),
        free_plus_file_cache_estimate_bytes: None,
        memory_budget_basis: if profile == Profile::Research {
            "raw-free-pages"
        } else {
            "free-plus-file-cache-estimate"
        },
        memory_pressure_normal: false,
        memory_pressure: MemoryPressure::from_level(None),
        disk_free_bytes: None,
        minimum_disk_free_bytes: disk_budget(profile, owned).0,
        disk_budget_basis: disk_budget(profile, owned).1,
        one_minute_load: None,
        load_ceiling: None,
        thermal_normal: false,
        swapouts: None,
        admitted: false,
        reasons: Vec::new(),
        retained_reserve_refusal: None,
    };
    if !supported {
        result
            .reasons
            .push("WU02 provider requires Apple Silicon macOS.".into());
        return Ok(result);
    }
    let observed = observe_host_probes(profile == Profile::Development)?;
    let vm = observed.vm;
    result.free_memory_bytes = Some(vm.free_memory_bytes);
    result.memory_pressure = observed.memory_pressure;
    result.memory_pressure_normal =
        result.memory_pressure.memory_pressure_state == MemoryPressureState::Normal;
    let budget_memory = if profile == Profile::Development {
        let estimate = vm.free_plus_file_cache_estimate_bytes.ok_or_else(|| {
            CandidateError::new(
                "admission_unavailable",
                "Cannot observe file-cache estimate.",
            )
        })?;
        result.free_plus_file_cache_estimate_bytes = Some(estimate);
        estimate
    } else {
        vm.free_memory_bytes
    };
    if budget_memory < result.minimum_free_memory_bytes {
        result
            .reasons
            .push(match profile {
                Profile::Research => "Free RAM is below the 16 GiB research floor.",
                Profile::Development => "Free-plus-file-cache estimate is below the 10 GiB experimental development budget (6 GiB guest plus 4 GiB overhead/reserve).",
            }.into());
    }
    if !result.memory_pressure.admitted(profile) {
        result
            .reasons
            .push("macOS memory pressure is not admitted for this profile.".into());
    }
    result.swapouts = Some(vm.swapouts);
    let mut loads = [0_f64; 3];
    // SAFETY: getloadavg can fill the three live f64 slots provided.
    if unsafe { libc::getloadavg(loads.as_mut_ptr(), 3) } != 3 || !loads[0].is_finite() {
        return Err(CandidateError::new(
            "admission_unavailable",
            "Cannot observe host load.",
        ));
    }
    result.one_minute_load = Some(loads[0]);
    result.load_ceiling = load_ceiling(profile);
    if let Some(ceiling) = result.load_ceiling
        && loads[0] >= ceiling
    {
        result.reasons.push(format!(
            "Host load is at or above this profile's ceiling of {ceiling}."
        ));
    }
    let c_path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| CandidateError::new("admission_unavailable", "Invalid disk probe path."))?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
    // SAFETY: statvfs receives a terminated path and a correctly sized writable buffer.
    if unsafe { libc::statvfs(c_path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(CandidateError::new(
            "admission_unavailable",
            "Cannot observe disk headroom.",
        ));
    }
    let stat = unsafe { stat.assume_init() };
    let available = (stat.f_bavail as u128) * (stat.f_frsize as u128);
    let available = u64::try_from(available)
        .map_err(|_| CandidateError::new("admission_unavailable", "Invalid disk headroom."))?;
    result.disk_free_bytes = Some(available);
    if let Some(reason) = disk_shortfall(profile, owned, available) {
        result.reasons.push(reason.into());
    }
    result.thermal_normal = observed.thermal_normal;
    if !result.thermal_normal {
        result
            .reasons
            .push("Thermal/performance status is not confirmed normal.".into());
    }
    result.admitted = result.reasons.is_empty();
    Ok(result)
}

/// Qualification admission retains the research envelope: three samples, 15 seconds apart.
/// This time is distinct from provider boot latency and will be revisited before general use.
pub fn qualification(path: &Path) -> Result<Vec<Admission>, CandidateError> {
    sample_for(path, Profile::Research)
}

pub fn sample_for(path: &Path, profile: Profile) -> Result<Vec<Admission>, CandidateError> {
    sample_with(profile, || probe_for(path, profile))
}

pub(super) fn sample_with(
    profile: Profile,
    observe: impl FnMut() -> Result<Admission, CandidateError>,
) -> Result<Vec<Admission>, CandidateError> {
    sample_checked(profile, None, observe, std::thread::sleep)
}

/// How long a Development host must stay admitted before the sample under the startup lease
/// may admit an allocation. Measured on a monotonic clock from the first checked sample.
pub(super) const DEVELOPMENT_WINDOW: Duration = Duration::from_secs(1);

/// Development's first checked sample: when it finished, and the swapout count every later
/// sample of this start must still show.
#[derive(Debug, Clone, Copy)]
pub(super) struct Opened {
    at: Duration,
    swapouts: u64,
}

/// Open Development's admission window on its first sample, which must pass every predicate
/// on its own. `clock` fixes the time the sample under the lease is measured from.
pub(super) fn open(first: &Admission, clock: &impl Clock) -> Result<Opened, CandidateError> {
    let swapouts = check(Profile::Development, first, None)?;
    Ok(Opened {
        at: clock.now(),
        swapouts,
    })
}

/// What the sample under the lease may use in place of waiting out the window: an earlier
/// sample of this home that passed every predicate on its own ([`opening`]).
pub(super) trait Earlier {
    /// A recorded earlier sample that may replace the wait now. Asked under the startup
    /// lease, at most once, and only when a wait is due.
    fn usable(&self) -> Option<Recorded>;
    /// The time a sample taken now is recorded with, or `None` when it cannot be read.
    fn now(&self) -> Option<Duration>;
    /// Whether `recorded` is still at least one window and at most the bound old at `at`,
    /// a time [`Earlier::now`] returned. Asked once the sample under the lease exists: the
    /// age that counts is the one at that sample, not the one when the record was read.
    fn in_age(&self, recorded: &Recorded, at: Duration) -> bool;
    /// Remove the recorded earlier sample. Called under the startup lease when a sample this
    /// start took failed, was refused, or showed another swapout count than the record: a
    /// retry right after must qualify on its own two samples, a window apart.
    fn forget(&self);
}

/// A recorded earlier sample as [`Earlier::usable`] found it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Recorded {
    /// The swapout count the recorded sample showed.
    pub(super) swapouts: u64,
    /// When the recorded sample was taken, on the clock of [`Earlier::now`].
    pub(super) taken: Duration,
}

/// The outcome of [`recheck_after_lease`].
#[derive(Debug)]
pub(super) struct Leased {
    /// The qualifying sample taken under the lease. Research takes none here.
    pub(super) samples: Vec<Admission>,
    /// Whether a recorded earlier sample replaced the wait. `None` when no sample was
    /// taken here.
    pub(super) reused: Option<bool>,
    /// [`Earlier::now`] when the sample was accepted: the time it may be recorded with.
    pub(super) sampled_at: Option<Duration>,
}

/// Development's sample under the startup lease, before creating an owner, disks, provider
/// capacity, or any aliases. It starts no sooner than [`DEVELOPMENT_WINDOW`] after the first
/// sample finished: only the remainder of that time is slept, so a start whose own checks
/// and lease wait already took that long does not pause. The sample must pass every
/// predicate and show the first sample's swapout count; the caller chains the pre-boot
/// check to it. Research keeps its frozen pre-lease window: it takes no sample here and
/// never asks `earlier`.
///
/// When a wait is due and `earlier` holds a usable recorded sample, the sample is taken at
/// once instead. It replaces the wait only if it passes every predicate, shows both the
/// first sample's swapout count and the recorded one's, and the record is still within its
/// age range once the sample exists (a delay or a host sleep between reading the record
/// and taking the sample must not stretch the bound). Otherwise it is discarded, and the
/// start waits and samples exactly as it does without a record: a record never refuses a
/// start and never stands in for a sample.
pub(super) fn recheck_after_lease(
    profile: Profile,
    opened: Option<Opened>,
    clock: &impl Clock,
    earlier: &impl Earlier,
    mut observe: impl FnMut() -> Result<Admission, CandidateError>,
) -> Result<Leased, CandidateError> {
    if profile == Profile::Research {
        return Ok(Leased {
            samples: Vec::new(),
            reused: None,
            sampled_at: None,
        });
    }
    let opened = opened.ok_or_else(|| {
        CandidateError::new(
            "admission_unavailable",
            "Cannot observe the swapout baseline.",
        )
    })?;
    let due = || {
        DEVELOPMENT_WINDOW
            .checked_sub(clock.now().saturating_sub(opened.at))
            .filter(|rest| !rest.is_zero())
    };
    if due().is_some()
        && let Some(recorded) = earlier.usable()
    {
        match observe() {
            Ok(sample) => {
                let same_host = check(profile, &sample, Some(opened.swapouts))
                    .is_ok_and(|count| count == recorded.swapouts);
                // The age is judged again now that the sample exists; an unreadable clock
                // is a miss.
                if same_host
                    && let Some(sampled_at) = earlier.now()
                    && earlier.in_age(&recorded, sampled_at)
                {
                    return Ok(Leased {
                        samples: vec![sample],
                        reused: Some(true),
                        sampled_at: Some(sampled_at),
                    });
                }
                // A sample that fails a predicate, or shows another swapout count, is a
                // host the record no longer describes.
                if !same_host {
                    earlier.forget();
                }
            }
            Err(_) => earlier.forget(),
        }
    }
    // Judge by the clock, not by having asked to sleep: an early wake sleeps again.
    if let Some(first) = due() {
        use crate::timings::{self, Outcome, Step};
        let wait = timings::start(Step::VmAdmissionWait, None);
        clock.sleep(first);
        while let Some(rest) = due() {
            clock.sleep(rest);
        }
        if let Some(span) = wait {
            span.finish(Outcome::Ok, false, None, Default::default());
        }
    }
    // A refused or failed sample also removes the record, so the retry waits its window.
    let refused = |error: CandidateError| {
        earlier.forget();
        error
    };
    let sample = observe().map_err(refused)?;
    check(profile, &sample, Some(opened.swapouts)).map_err(refused)?;
    Ok(Leased {
        samples: vec![sample],
        reused: Some(false),
        sampled_at: earlier.now(),
    })
}

/// Every startup predicate for one sample, and its swapout count. With a baseline, the
/// count must equal it: the chain from the first sample of a start is never broken.
fn check(
    profile: Profile,
    sample: &Admission,
    baseline_swapouts: Option<u64>,
) -> Result<u64, CandidateError> {
    let headroom = match profile {
        Profile::Research => sample.free_memory_bytes,
        Profile::Development => sample.free_plus_file_cache_estimate_bytes,
    };
    // `admitted` remains a report field, not authority to reinterpret a
    // legacy normal-only boolean or ignore an incomplete typed observation.
    let swapouts = sample.swapouts.filter(|_| {
        sample.admitted
            && sample.host_supported
            && sample.profile == profile
            && sample.memory_pressure.admitted(profile)
            && sample.thermal_normal
            && headroom.is_some_and(|bytes| bytes >= profile.minimum_free_memory_bytes())
    });
    let Some(swapouts) = swapouts else {
        return Err(rejected(sample));
    };
    if baseline_swapouts.is_some_and(|baseline| baseline != swapouts) {
        return Err(swapouts_changed("Swapouts changed during admission."));
    }
    Ok(swapouts)
}

fn sample_checked(
    profile: Profile,
    mut baseline_swapouts: Option<u64>,
    mut observe: impl FnMut() -> Result<Admission, CandidateError>,
    mut pause: impl FnMut(Duration),
) -> Result<Vec<Admission>, CandidateError> {
    let mut samples: Vec<Admission> = Vec::new();
    for index in 0..3 {
        let sample = observe()?;
        baseline_swapouts = Some(check(profile, &sample, baseline_swapouts)?);
        samples.push(sample);
        if index < 2 {
            pause(Duration::from_secs(if profile == Profile::Research {
                15
            } else {
                1
            }));
        }
    }
    Ok(samples)
}

pub(super) mod opening;
// The CLI checks the same bound before a restart as the provider does
// before accepting a sample. Reading and updating samples stay private.
pub use opening::{Reuse as SampleReuse, SETTING as REUSE_SETTING};
#[cfg(test)]
mod pressure_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn development_admission_uses_vm_capacity_instead_of_research_host_floors() {
        const GIB: u64 = 1024 * 1024 * 1024;
        assert_eq!(disk_floor_bytes(Profile::Research), 100 * GIB);
        assert_eq!(disk_floor_bytes(Profile::Development), 58 * GIB);
        assert_eq!(
            disk_budget(Profile::Development, OwnedPool::Running).0,
            16 * GIB
        );
        assert_eq!(
            disk_budget(Profile::Research, OwnedPool::Running).0,
            100 * GIB
        );
        assert_eq!(
            disk_budget(Profile::Development, OwnedPool::Fresh).0,
            58 * GIB
        );
        assert_eq!(load_ceiling(Profile::Research), Some(8.0));
        assert_eq!(load_ceiling(Profile::Development), None);
    }

    #[test]
    fn stopped_owned_pool_charges_only_the_host_reserve_and_refuses_below_it() {
        const GIB: u64 = 1024 * 1024 * 1024;
        let stopped = OwnedPool::Stopped;
        assert_eq!(
            disk_budget(Profile::Development, stopped),
            (16 * GIB, "verified-stopped-owned-pool-host-reserve")
        );
        // The observed October 2 restart: 58,010,112,000 free bytes with retained disks.
        assert_eq!(
            disk_shortfall(Profile::Development, stopped, 58_010_112_000),
            None
        );
        assert_eq!(
            disk_shortfall(Profile::Development, OwnedPool::Fresh, 58_010_112_000),
            Some("Free disk is below the development VM storage and host reserve budget.")
        );
        // The reserve boundary is inclusive and never waived for a stopped pool.
        assert_eq!(
            disk_shortfall(Profile::Development, stopped, 16 * GIB),
            None
        );
        assert_eq!(
            disk_shortfall(Profile::Development, stopped, 16 * GIB - 1),
            Some("Free disk is below the host reserve for the verified stopped development pool.")
        );
        assert!(disk_shortfall(Profile::Development, stopped, 0).is_some());
        // Research keeps its frozen floor whatever ownership is claimed.
        assert_eq!(
            disk_budget(Profile::Research, stopped),
            (100 * GIB, "research-floor")
        );
        assert!(disk_shortfall(Profile::Research, stopped, 58_010_112_000).is_some());
        assert_eq!(
            disk_budget(Profile::Development, OwnedPool::Fresh).1,
            "new-pool-storage-overlay-host-reserve"
        );
        assert_eq!(
            disk_budget(Profile::Development, OwnedPool::Running).1,
            "verified-live-owned-pool-host-reserve"
        );
    }

    #[test]
    fn only_an_admitted_development_sample_with_fresh_headroom_rebases_to_the_fresh_budget() {
        const GIB: u64 = 1024 * 1024 * 1024;
        let reserve = |free: u64| Admission {
            profile: Profile::Development,
            host_supported: true,
            free_memory_bytes: Some(10 * GIB),
            minimum_free_memory_bytes: 10 * GIB,
            free_plus_file_cache_estimate_bytes: Some(10 * GIB),
            memory_budget_basis: "free-plus-file-cache-estimate",
            memory_pressure: MemoryPressure::from_level(Some(1)),
            memory_pressure_normal: true,
            disk_free_bytes: Some(free),
            minimum_disk_free_bytes: 16 * GIB,
            disk_budget_basis: "verified-stopped-owned-pool-host-reserve",
            one_minute_load: Some(0.0),
            load_ceiling: None,
            thermal_normal: true,
            swapouts: Some(7),
            admitted: true,
            reasons: Vec::new(),
            retained_reserve_refusal: None,
        };
        // The fresh boundary is inclusive, like the probe's own comparison.
        let mut sample = reserve(58 * GIB);
        assert!(fits_fresh_budget(&sample));
        rebase_fresh(&mut sample);
        assert_eq!(sample.minimum_disk_free_bytes, 58 * GIB);
        assert_eq!(
            sample.disk_budget_basis,
            "new-pool-storage-overlay-host-reserve"
        );
        assert!(sample.admitted && sample.reasons.is_empty());
        assert_eq!(sample.swapouts, Some(7));
        // The October 2 restart's headroom needs the reserve; it never rebases.
        assert!(!fits_fresh_budget(&reserve(58 * GIB - 1)));
        assert!(!fits_fresh_budget(&reserve(58_010_112_000)));
        let mut unobserved = reserve(100 * GIB);
        unobserved.disk_free_bytes = None;
        assert!(!fits_fresh_budget(&unobserved));
        // A refused sample stays refused whatever its headroom.
        let mut refused = reserve(100 * GIB);
        refused.admitted = false;
        assert!(!fits_fresh_budget(&refused));
        let mut explained = reserve(100 * GIB);
        explained
            .reasons
            .push("Thermal/performance status is not confirmed normal.".into());
        assert!(!fits_fresh_budget(&explained));
        let mut research = reserve(200 * GIB);
        research.profile = Profile::Research;
        assert!(!fits_fresh_budget(&research));
    }

    /// A Development sample for a start that would create the pool, passing every predicate.
    fn fresh_development_sample() -> Admission {
        const GIB: u64 = 1024 * 1024 * 1024;
        let (minimum, basis) = disk_budget(Profile::Development, OwnedPool::Fresh);
        Admission {
            profile: Profile::Development,
            host_supported: true,
            free_memory_bytes: Some(2 * GIB),
            minimum_free_memory_bytes: Profile::Development.minimum_free_memory_bytes(),
            free_plus_file_cache_estimate_bytes: Some(12 * GIB),
            memory_budget_basis: "free-plus-file-cache-estimate",
            memory_pressure: MemoryPressure::from_level(Some(1)),
            memory_pressure_normal: true,
            disk_free_bytes: Some(200 * GIB),
            minimum_disk_free_bytes: minimum,
            disk_budget_basis: basis,
            one_minute_load: Some(40.0),
            load_ceiling: load_ceiling(Profile::Development),
            thermal_normal: true,
            swapouts: Some(7),
            admitted: true,
            reasons: Vec::new(),
            retained_reserve_refusal: None,
        }
    }

    /// As the probe records a failed predicate: its sentence, and `admitted` false.
    fn refused(mut sample: Admission, sentence: &str) -> Admission {
        sample.reasons.push(sentence.into());
        sample.admitted = false;
        sample
    }

    #[test]
    fn a_refused_sample_names_each_failed_predicate_with_its_numbers() {
        const GIB: u64 = 1024 * 1024 * 1024;
        // A sample that passes names nothing, and its probe report has no refusal.
        assert!(refusal(&fresh_development_sample()).is_empty());
        let passing = serde_json::to_value(Report::from(fresh_development_sample())).unwrap();
        assert_eq!(passing["admitted"], true);
        assert_eq!(passing["disk_free_bytes"], 200 * GIB);
        assert_eq!(passing["memory_pressure_state"], "normal");
        assert!(passing.get("refusal").is_none());

        // Free disk under the budget of a start that creates the pool: both numbers, and
        // what the next start needs once the pool exists.
        let mut disk = refused(
            fresh_development_sample(),
            "Free disk is below the development VM storage and host reserve budget.",
        );
        disk.disk_free_bytes = Some(58 * GIB - 1);
        let fresh_disk = AdmissionReason::Disk {
            free_bytes: 58 * GIB - 1,
            required_bytes: 58 * GIB,
            basis: "new-pool-storage-overlay-host-reserve",
            existing_pool_required_bytes: Some(16 * GIB),
        };
        assert_eq!(refusal(&disk), [fresh_disk]);
        let error = rejected(&disk);
        assert_eq!(error.code, "admission_rejected");
        assert_eq!(
            error.message,
            "Free disk is below the development VM storage and host reserve budget."
        );
        assert!(!error.message_fixed);
        assert_eq!(error.admission().unwrap().reasons, [fresh_disk]);
        let report = serde_json::to_value(Report::from(disk)).unwrap();
        assert_eq!(report["admitted"], false);
        assert_eq!(
            report["refusal"],
            serde_json::json!({"version": 1, "reasons": [{
                "kind": "disk",
                "free_bytes": 58 * GIB - 1,
                "required_bytes": 58 * GIB,
                "basis": "new-pool-storage-overlay-host-reserve",
                "existing_pool_required_bytes": 16 * GIB
            }]})
        );
        // The budget itself is inclusive: exactly 58 GiB free is not a disk refusal.
        let mut boundary = fresh_development_sample();
        boundary.disk_free_bytes = Some(58 * GIB);
        assert!(refusal(&boundary).is_empty());

        // With a verified pool in place only the host reserve is asked for, and there is
        // no smaller later requirement to mention.
        for owned in [OwnedPool::Running, OwnedPool::Stopped] {
            let (minimum, basis) = disk_budget(Profile::Development, owned);
            let mut reserve = refused(
                fresh_development_sample(),
                disk_shortfall(Profile::Development, owned, 0).unwrap(),
            );
            reserve.minimum_disk_free_bytes = minimum;
            reserve.disk_budget_basis = basis;
            reserve.disk_free_bytes = Some(15 * GIB);
            assert_eq!(
                refusal(&reserve),
                [AdmissionReason::Disk {
                    free_bytes: 15 * GIB,
                    required_bytes: 16 * GIB,
                    basis,
                    existing_pool_required_bytes: None,
                }]
            );
        }

        // Available memory under the budget.
        let mut memory = refused(fresh_development_sample(), "memory below budget");
        memory.free_plus_file_cache_estimate_bytes = Some(10 * GIB - 1);
        assert_eq!(
            refusal(&memory),
            [AdmissionReason::Memory {
                available_bytes: 10 * GIB - 1,
                required_bytes: 10 * GIB,
                basis: "free-plus-file-cache-estimate",
            }]
        );

        // Memory pressure: Development admits normal and warning, nothing else; a level
        // and state that do not belong together are reported as unknown.
        let mut warning = fresh_development_sample();
        warning.memory_pressure = MemoryPressure::from_level(Some(2));
        assert!(refusal(&warning).is_empty());
        for (level, state) in [
            (Some(4), "critical"),
            (Some(3), "unknown"),
            (None, "unknown"),
        ] {
            let mut pressure = refused(fresh_development_sample(), "pressure");
            pressure.memory_pressure = MemoryPressure::from_level(level);
            assert_eq!(
                refusal(&pressure),
                [AdmissionReason::MemoryPressure { state }]
            );
        }
        let mut mismatched = refused(fresh_development_sample(), "pressure");
        mismatched.memory_pressure.memory_pressure_level = Some(4);
        assert_eq!(
            refusal(&mismatched),
            [AdmissionReason::MemoryPressure { state: "unknown" }]
        );

        // A thermal or performance warning.
        let mut thermal = refused(
            fresh_development_sample(),
            "Thermal/performance status is not confirmed normal.",
        );
        thermal.thermal_normal = false;
        assert_eq!(refusal(&thermal), [AdmissionReason::Thermal]);

        // Research alone has a load ceiling, a raw free-memory floor and a normal-only
        // pressure rule.
        let mut research = refused(fresh_development_sample(), "research");
        research.profile = Profile::Research;
        research.minimum_free_memory_bytes = Profile::Research.minimum_free_memory_bytes();
        research.memory_budget_basis = "raw-free-pages";
        research.memory_pressure = MemoryPressure::from_level(Some(2));
        research.load_ceiling = load_ceiling(Profile::Research);
        (research.minimum_disk_free_bytes, research.disk_budget_basis) =
            disk_budget(Profile::Research, OwnedPool::Fresh);
        research.disk_free_bytes = Some(99 * GIB);
        assert_eq!(
            refusal(&research),
            [
                AdmissionReason::Memory {
                    available_bytes: 2 * GIB,
                    required_bytes: 16 * GIB,
                    basis: "raw-free-pages",
                },
                AdmissionReason::MemoryPressure { state: "warning" },
                AdmissionReason::Load,
                AdmissionReason::Disk {
                    free_bytes: 99 * GIB,
                    required_bytes: 100 * GIB,
                    basis: "research-floor",
                    existing_pool_required_bytes: None,
                },
            ]
        );

        // Several failed predicates keep the probe's order.
        let mut several = refused(disk_and_memory(), "thermal");
        several.thermal_normal = false;
        assert_eq!(
            refusal(&several)
                .iter()
                .map(|reason| serde_json::to_value(reason).unwrap()["kind"].clone())
                .collect::<Vec<_>>(),
            ["memory", "disk", "thermal"]
        );

        // An unsupported host is the only reason: nothing else was observed.
        let mut host = refused(several, "WU02 provider requires Apple Silicon macOS.");
        host.host_supported = false;
        assert_eq!(refusal(&host), [AdmissionReason::Host]);

        // A sample that fails without a predicate this vocabulary knows (here: no
        // swapout count) keeps its sentence and carries no refusal.
        let mut unobserved = fresh_development_sample();
        unobserved.swapouts = None;
        let error = check(Profile::Development, &unobserved, None).unwrap_err();
        assert_eq!(error.code, "admission_rejected");
        assert_eq!(
            error.message,
            "A required startup resource observation is not admitted."
        );
        assert!(error.admission().is_none());
    }

    fn disk_and_memory() -> Admission {
        const GIB: u64 = 1024 * 1024 * 1024;
        let mut sample = refused(fresh_development_sample(), "memory");
        sample.free_plus_file_cache_estimate_bytes = Some(4 * GIB);
        sample.disk_free_bytes = Some(30 * GIB);
        refused(sample, "disk")
    }

    #[test]
    fn every_refused_start_check_carries_the_closed_refusal() {
        const GIB: u64 = 1024 * 1024 * 1024;
        // The first sample, a chained sample and a changed swapout count.
        let error = check(Profile::Development, &disk_and_memory(), None).unwrap_err();
        assert_eq!(error.code, "admission_rejected");
        assert_eq!(error.message, "memory disk");
        assert_eq!(
            error.admission().unwrap().reasons,
            [
                AdmissionReason::Memory {
                    available_bytes: 4 * GIB,
                    required_bytes: 10 * GIB,
                    basis: "free-plus-file-cache-estimate",
                },
                AdmissionReason::Disk {
                    free_bytes: 30 * GIB,
                    required_bytes: 58 * GIB,
                    basis: "new-pool-storage-overlay-host-reserve",
                    existing_pool_required_bytes: Some(16 * GIB),
                },
            ]
        );
        let swapped =
            check(Profile::Development, &fresh_development_sample(), Some(6)).unwrap_err();
        assert_eq!(swapped.code, "admission_rejected");
        assert_eq!(swapped.message, "Swapouts changed during admission.");
        assert!(swapped.message_fixed);
        assert_eq!(
            swapped.admission().unwrap().reasons,
            [AdmissionReason::Swap]
        );
        assert_eq!(
            check(Profile::Development, &fresh_development_sample(), Some(7)).unwrap(),
            7
        );
    }

    #[test]
    fn operating_diagnostics_identify_each_failed_predicate_and_observations() {
        let floor = 2 * 1024 * 1024 * 1024;
        let budget = 8 * 1024 * 1024 * 1024;
        for (headroom, normal, swapouts, footprint, flags) in [
            (
                floor - 1,
                true,
                42,
                budget,
                "headroom_failed=true pressure_failed=false swap_failed=false",
            ),
            (
                floor,
                false,
                42,
                budget,
                "headroom_failed=false pressure_failed=true swap_failed=false",
            ),
            (
                floor,
                true,
                43,
                budget,
                "headroom_failed=false pressure_failed=false swap_failed=true",
            ),
            (
                floor,
                true,
                41,
                budget,
                "headroom_failed=false pressure_failed=false swap_failed=true",
            ),
            (
                floor,
                true,
                42,
                budget + 1,
                "headroom_failed=true pressure_failed=false swap_failed=false",
            ),
            (
                0,
                false,
                u64::MAX,
                u64::MAX,
                "headroom_failed=true pressure_failed=true swap_failed=true",
            ),
        ] {
            let sample = OperatingSample {
                free_memory_bytes: 0,
                free_plus_file_cache_estimate_bytes: headroom,
                memory_pressure: MemoryPressure::from_level(Some(if normal { 1 } else { 4 })),
                thermal_normal: true,
                swapouts,
            };
            let error =
                validate_operating(&sample, 42, footprint, Profile::Development).unwrap_err();
            assert_eq!(error.code, "runtime_pressure");
            let expected_excess = footprint.saturating_sub(budget);
            let expected_floor = floor.saturating_add(expected_excess);
            assert_eq!(
                error.message,
                format!(
                    "Development effects paused: runtime_pressure {flags} thermal_failed=false pressure_state={:?} pressure_level={:?} headroom_bytes={headroom} headroom_floor_bytes={expected_floor} swapouts_baseline=42 swapouts_current={swapouts} provider_footprint_bytes={footprint} provider_budget_bytes=8589934592 provider_excess_bytes={expected_excess}. Inspect and stop owned capacity if pressure persists.",
                    sample.memory_pressure.memory_pressure_state,
                    sample.memory_pressure.memory_pressure_level,
                )
            );
        }
    }

    #[test]
    fn operating_boundaries_remain_inclusive_for_both_profiles() {
        for profile in [Profile::Research, Profile::Development] {
            let budget = (u64::from(profile.memory_mib()) + 2048) * 1024 * 1024;
            let mut sample = OperatingSample {
                free_memory_bytes: 0,
                free_plus_file_cache_estimate_bytes: 2 * 1024 * 1024 * 1024,
                memory_pressure: MemoryPressure::from_level(Some(1)),
                thermal_normal: true,
                swapouts: u64::MAX,
            };
            assert!(validate_operating(&sample, u64::MAX, budget, profile).is_ok());
            assert!(validate_operating(&sample, u64::MAX, budget + 1, profile).is_err());
            sample.free_plus_file_cache_estimate_bytes += 1;
            assert!(validate_operating(&sample, u64::MAX, budget + 1, profile).is_ok());
            sample.free_plus_file_cache_estimate_bytes -= 2;
            assert!(validate_operating(&sample, u64::MAX, 0, profile).is_err());
        }
    }

    #[test]
    fn development_headroom_scales_with_provider_excess_and_checks_live_reserve() {
        assert_eq!(
            Profile::Research.minimum_free_memory_bytes(),
            FREE_MEMORY_FLOOR
        );
        let mut sample = OperatingSample {
            free_memory_bytes: 0,
            free_plus_file_cache_estimate_bytes: 6 * 1024 * 1024 * 1024,
            memory_pressure: MemoryPressure::from_level(Some(1)),
            thermal_normal: true,
            swapouts: 42,
        };
        // The guest can consume its admitted allocation without needing a second full reservation.
        assert!(
            validate_operating(&sample, 42, 7 * 1024 * 1024 * 1024, Profile::Development).is_ok()
        );
        assert!(
            validate_operating(&sample, 42, 9 * 1024 * 1024 * 1024, Profile::Development).is_ok()
        );
        assert!(
            validate_operating(&sample, 42, 13 * 1024 * 1024 * 1024, Profile::Development).is_err()
        );
        sample.free_plus_file_cache_estimate_bytes = 30 * 1024 * 1024 * 1024;
        assert!(validate_operating(&sample, 42, 9_966_855_840, Profile::Development).is_ok());
        sample.swapouts += 1;
        assert!(validate_operating(&sample, 42, 0, Profile::Development).is_err());
        sample.swapouts = 42;
        sample.free_plus_file_cache_estimate_bytes = 1024 * 1024 * 1024;
        assert!(validate_operating(&sample, 42, 0, Profile::Development).is_err());
        sample.free_plus_file_cache_estimate_bytes = 6 * 1024 * 1024 * 1024;
        sample.memory_pressure = MemoryPressure::from_level(Some(4));
        assert!(validate_operating(&sample, 42, 0, Profile::Development).is_err());
    }
    #[test]
    fn cache_estimate_excludes_active_and_avoids_speculative_overlap() {
        let text = "(page size of 4096 bytes)\nPages free: 12.\nPages speculative: 10.\nFile-backed pages: 100.\nPages active: 99999.\n";
        assert_eq!(parse_cache_headroom(text).unwrap(), 102 * 4096);
        assert!(parse_cache_headroom("(page size of 4096 bytes)\nPages free: 12.").is_err());
    }
    #[test]
    fn parses_actual_page_size_and_only_free_pages() {
        assert_eq!(parse_free_memory("Mach Virtual Memory Statistics: (page size of 4096 bytes)\nPages free: 12.\nPages inactive: 999999.\n").unwrap(), 49152);
        assert_eq!(
            parse_free_memory("(page size of 16384 bytes)\nPages free: 12.\n").unwrap(),
            196608
        );
    }
    #[test]
    fn malformed_or_overflowing_memory_is_not_admitted() {
        for text in [
            "",
            "(page size of 0 bytes)\nPages free: 12.",
            "(page size of 16384 bytes)\nPages free: 18446744073709551615.",
        ] {
            assert!(parse_free_memory(text).is_err());
        }
    }

    fn format_apple_vm_stat(
        page_size: u64,
        raw_free_pages: u64,
        speculative_pages: u64,
        file_backed_pages: u64,
        swapouts: u64,
    ) -> String {
        // Apple's `vm_stat` prints `free_count - speculative_count` as "Pages free:".
        let printed_free = raw_free_pages.saturating_sub(speculative_pages);
        format!(
            "Mach Virtual Memory Statistics: (page size of {page_size} bytes)\n\
             Pages free: {printed_free}.\n\
             Pages speculative: {speculative_pages}.\n\
             File-backed pages: {file_backed_pages}.\n\
             Swapouts: {swapouts}.\n"
        )
    }

    fn admission_from_vm_stat(profile: Profile, text: &str) -> Admission {
        let vm = VmSnapshot::parse_vm_stat(text, profile == Profile::Development).unwrap();
        let budget_memory = if profile == Profile::Development {
            vm.free_plus_file_cache_estimate_bytes.unwrap()
        } else {
            vm.free_memory_bytes
        };
        let mut reasons = Vec::new();
        if budget_memory < profile.minimum_free_memory_bytes() {
            reasons.push("memory below floor".into());
        }
        Admission {
            profile,
            host_supported: true,
            free_memory_bytes: Some(vm.free_memory_bytes),
            minimum_free_memory_bytes: profile.minimum_free_memory_bytes(),
            free_plus_file_cache_estimate_bytes: vm.free_plus_file_cache_estimate_bytes,
            memory_budget_basis: if profile == Profile::Research {
                "raw-free-pages"
            } else {
                "free-plus-file-cache-estimate"
            },
            memory_pressure: MemoryPressure::from_level(Some(1)),
            memory_pressure_normal: true,
            disk_free_bytes: Some(200 * 1024 * 1024 * 1024),
            minimum_disk_free_bytes: disk_budget(profile, OwnedPool::Fresh).0,
            disk_budget_basis: disk_budget(profile, OwnedPool::Fresh).1,
            one_minute_load: Some(1.0),
            load_ceiling: load_ceiling(profile),
            thermal_normal: true,
            swapouts: Some(vm.swapouts),
            admitted: reasons.is_empty(),
            reasons,
            retained_reserve_refusal: None,
        }
    }

    #[test]
    fn vm_stat_snapshot_matches_text_parsers_and_preserves_speculative_floors() {
        const PAGE: u64 = 16_384;
        const GIB_PAGES: u64 = (1024 * 1024 * 1024) / PAGE;

        // 15.5 GiB printed free + 1 GiB speculative => raw Mach free_count is 16.5 GiB.
        // Research MUST still refuse because printed "Pages free" is 15.5 GiB < 16 GiB.
        let research_below =
            format_apple_vm_stat(PAGE, (16 * GIB_PAGES) + (GIB_PAGES / 2), GIB_PAGES, 0, 7);
        let research_snap = VmSnapshot::parse_vm_stat(&research_below, false).unwrap();
        assert_eq!(
            research_snap.free_memory_bytes,
            parse_free_memory(&research_below).unwrap()
        );
        assert_eq!(research_snap.free_plus_file_cache_estimate_bytes, None);
        assert_eq!(research_snap.swapouts, 7);
        let research_sample = admission_from_vm_stat(Profile::Research, &research_below);
        assert!(!research_sample.admitted);
        assert!(check(Profile::Research, &research_sample, None).is_err());

        // 16 GiB printed free + 1 GiB speculative (raw 17 GiB) clears the 16 GiB floor.
        let research_at = format_apple_vm_stat(PAGE, 17 * GIB_PAGES, GIB_PAGES, 0, 7);
        let research_ok = admission_from_vm_stat(Profile::Research, &research_at);
        assert!(research_ok.admitted);
        assert_eq!(check(Profile::Research, &research_ok, None).unwrap(), 7);

        // Development subtracts speculative pages from printed free before adding file-backed:
        // 9.5 GiB printed free + 1 GiB speculative (raw 10.5 GiB) + 1 GiB file-backed
        // => (9.5 - 1.0) + 1.0 = 9.5 GiB < 10 GiB => refused.
        let dev_below = format_apple_vm_stat(
            PAGE,
            (10 * GIB_PAGES) + (GIB_PAGES / 2),
            GIB_PAGES,
            GIB_PAGES,
            11,
        );
        let dev_snap = VmSnapshot::parse_vm_stat(&dev_below, true).unwrap();
        assert_eq!(
            dev_snap.free_memory_bytes,
            parse_free_memory(&dev_below).unwrap()
        );
        assert_eq!(
            dev_snap.free_plus_file_cache_estimate_bytes,
            Some(parse_cache_headroom(&dev_below).unwrap())
        );
        let dev_sample = admission_from_vm_stat(Profile::Development, &dev_below);
        assert!(!dev_sample.admitted);
        assert!(check(Profile::Development, &dev_sample, None).is_err());

        // Adding 0.5 GiB file-backed reaches the exact 10 GiB Development floor.
        let dev_at = format_apple_vm_stat(
            PAGE,
            (10 * GIB_PAGES) + (GIB_PAGES / 2),
            GIB_PAGES,
            GIB_PAGES + (GIB_PAGES / 2),
            11,
        );
        let dev_ok = admission_from_vm_stat(Profile::Development, &dev_at);
        assert!(dev_ok.admitted);
        assert_eq!(check(Profile::Development, &dev_ok, None).unwrap(), 11);

        // Malformed, missing swapouts, zero page size, or overflow fail closed.
        for bad in [
            "",
            "(page size of 0 bytes)\nPages free: 12.\nPages speculative: 0.\nFile-backed pages: 0.\nSwapouts: 0.\n",
            "(page size of 16384 bytes)\nPages free: 12.\nPages speculative: 0.\nFile-backed pages: 0.\n",
            "(page size of 16384 bytes)\nPages free: 18446744073709551615.\nPages speculative: 0.\nFile-backed pages: 0.\nSwapouts: 0.\n",
        ] {
            assert_eq!(
                VmSnapshot::parse_vm_stat(bad, true).unwrap_err().code,
                "admission_unavailable"
            );
        }
    }

    fn sh_command(script: &str) -> std::process::Command {
        let mut cmd = clean_command(Path::new("/bin/sh"));
        cmd.args(["-c", script]);
        cmd
    }

    #[test]
    fn operating_sample_bounds_and_reaps_hanging_pressure_and_thermal_probes() {
        assert!(thermal_normal(
            "No thermal warning level has been recorded\nNo performance warning level has been recorded\n"
        ));
        assert!(!thermal_normal("CPU_Speed_Limit = 80\n"));

        let valid_vm_stat = format_apple_vm_stat(16_384, 1_000, 100, 500, 3);
        let vm_cmd = || sh_command(&format!("printf '%s' '{valid_vm_stat}'"));
        let pressure_ok = || sh_command("printf '1\\n'");
        let thermal_ok = || {
            sh_command(
                "printf 'No thermal warning level has been recorded\\nNo performance warning level has been recorded\\n'",
            )
        };

        // Production operating_sample_with path succeeds when all three probes return promptly.
        let sample = operating_sample_with(
            HostProbeCommands {
                vm_stat: vm_cmd(),
                pressure: pressure_ok(),
                thermal: thermal_ok(),
            },
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(sample.free_memory_bytes, 900 * 16_384);
        assert_eq!(sample.free_plus_file_cache_estimate_bytes, 1_300 * 16_384);
        assert_eq!(sample.memory_pressure.memory_pressure_level, Some(1));
        assert!(sample.thermal_normal);
        assert_eq!(sample.swapouts, 3);

        // Both pressure and thermal timeouts must bound caller latency AND kill + reap
        // the overdue subprocess before returning to the caller.
        let dir = crate::private_test_root(&std::env::temp_dir(), "hack-admission-timeout");
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());

        for (label, hang_pressure) in [("pressure", true), ("thermal", false)] {
            let pid_file = dir.join(format!("{label}.pid"));
            let mut hanging = clean_command(Path::new("/bin/sh"));
            hanging.args([
                "-c",
                "printf '%s\\n' \"$$\" > \"$1.tmp\" && mv \"$1.tmp\" \"$1\" && exec sleep 30",
                "sh",
                pid_file.to_str().unwrap(),
            ]);
            let commands = if hang_pressure {
                HostProbeCommands {
                    vm_stat: vm_cmd(),
                    pressure: hanging,
                    thermal: thermal_ok(),
                }
            } else {
                HostProbeCommands {
                    vm_stat: vm_cmd(),
                    pressure: pressure_ok(),
                    thermal: hanging,
                }
            };
            let started = std::time::Instant::now();
            let err = operating_sample_with(commands, Duration::from_millis(500)).unwrap_err();
            assert_eq!(
                err.code, "provider_timeout_uncertain",
                "{label} timeout must report provider_timeout_uncertain"
            );
            assert!(
                started.elapsed() < Duration::from_secs(3),
                "{label} timeout exceeded bounded wall clock: {:?}",
                started.elapsed()
            );
            let pid_text = std::fs::read_to_string(&pid_file)
                .unwrap_or_else(|e| panic!("{label} probe did not record its pid marker: {e}"));
            let pid = pid_text.trim().parse::<libc::pid_t>().unwrap_or_else(|e| {
                panic!("{label} probe recorded invalid pid marker {pid_text:?}: {e}")
            });
            // SAFETY: signal 0 only probes whether the PID still exists.
            let alive = unsafe { libc::kill(pid, 0) };
            assert_eq!(
                alive, -1,
                "{label} probe child {pid} must be killed and reaped before returning"
            );
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ESRCH),
                "{label} probe child {pid} must not remain live or zombie"
            );
        }
    }

    #[test]
    fn failed_worker_creation_returns_error_and_settles_started_worker() {
        use std::sync::atomic::{AtomicBool, Ordering};

        // Failure spawning the first worker returns admission_unavailable without panicking.
        let thermal_ran = AtomicBool::new(false);
        let err = run_three_probes_with(
            || Ok("vm".to_string()),
            || Ok("pressure".to_string()),
            || {
                thermal_ran.store(true, Ordering::SeqCst);
                Ok("thermal".to_string())
            },
            |_scope, _name, _task| Err(std::io::Error::from_raw_os_error(libc::EAGAIN)),
        )
        .unwrap_err();
        assert_eq!(err.code, "admission_unavailable");
        assert!(!thermal_ran.load(Ordering::SeqCst));

        // Failure spawning the second worker settles the already-running first worker
        // before returning admission_unavailable, and does not run the third probe.
        let vm_settled = AtomicBool::new(false);
        let thermal_ran_second = AtomicBool::new(false);
        let mut spawn_calls = 0usize;
        let err = run_three_probes_with(
            || {
                std::thread::sleep(Duration::from_millis(40));
                vm_settled.store(true, Ordering::SeqCst);
                Ok("vm".to_string())
            },
            || Ok("pressure".to_string()),
            || {
                thermal_ran_second.store(true, Ordering::SeqCst);
                Ok("thermal".to_string())
            },
            |scope, name, task| {
                spawn_calls += 1;
                if spawn_calls == 1 {
                    std::thread::Builder::new()
                        .name(name.into())
                        .spawn_scoped(scope, task)
                } else {
                    Err(std::io::Error::from_raw_os_error(libc::EAGAIN))
                }
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "admission_unavailable");
        assert!(
            vm_settled.load(Ordering::SeqCst),
            "first worker must settle before returning on second worker spawn failure"
        );
        assert!(!thermal_ran_second.load(Ordering::SeqCst));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn native_macos_observation_matches_platform_tools_and_probe() {
        let observed = observe_host_probes(true).unwrap();
        assert!(observed.vm.free_plus_file_cache_estimate_bytes.unwrap() > 0);
        let pmset = run(
            clean_command(Path::new("/usr/bin/pmset")).args(["-g", "therm"]),
            ADMISSION_PROBE_TIMEOUT,
        )
        .unwrap();
        assert_eq!(observed.thermal_normal, thermal_normal(&pmset));
        let sysctl = run(
            clean_command(Path::new("/usr/sbin/sysctl"))
                .args(["-n", "kern.memorystatus_vm_pressure_level"]),
            ADMISSION_PROBE_TIMEOUT,
        )
        .unwrap();
        assert!(observed.memory_pressure.memory_pressure_level.is_some());
        assert_eq!(
            observed.memory_pressure.memory_pressure_state,
            MemoryPressure::parse(&sysctl).memory_pressure_state
        );
        let op = operating_sample().unwrap();
        assert!(op.free_plus_file_cache_estimate_bytes > 0);
        assert!(op.memory_pressure.memory_pressure_level.is_some());
        assert_eq!(op.thermal_normal, thermal_normal(&pmset));
        let admission = probe_for(&std::env::temp_dir(), Profile::Development).unwrap();
        assert!(admission.free_memory_bytes.is_some());
        assert!(admission.free_plus_file_cache_estimate_bytes.is_some());
        assert!(admission.swapouts.is_some());
        assert!(admission.disk_free_bytes.is_some());
    }
}
