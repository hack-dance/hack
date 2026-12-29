//! Host memory pressure telemetry for live boot reports.

use serde::{Deserialize, Serialize};

/// Host free+inactive memory ratio thresholds in basis points (`0..=10_000`).
pub const HOST_PRESSURE_CRITICAL_BPS: u32 = 800; // < 8.00%
pub const HOST_PRESSURE_WARN_BPS: u32 = 1_500; // < 15.00%

/// Host memory pressure classification ordered by increasing severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostMemoryPressure {
    /// Host memory pressure is low or telemetry is unavailable.
    Normal,
    /// Host memory is constrained.
    Warn,
    /// Host memory pressure is critical.
    Critical,
}

/// Classify host available (free + inactive) memory ratio in basis points
/// (`0..=10_000`) into [`HostMemoryPressure`].
pub const fn classify_available_ratio_bps(available_bps: u32) -> HostMemoryPressure {
    if available_bps < HOST_PRESSURE_CRITICAL_BPS {
        HostMemoryPressure::Critical
    } else if available_bps < HOST_PRESSURE_WARN_BPS {
        HostMemoryPressure::Warn
    } else {
        HostMemoryPressure::Normal
    }
}

/// Sample Mach VM statistics on macOS, or Linux memory availability and PSI.
/// Unavailable telemetry falls back to [`HostMemoryPressure::Normal`].
pub fn sample_host_pressure() -> HostMemoryPressure {
    #[cfg(target_os = "macos")]
    {
        sample_host_pressure_macos().unwrap_or(HostMemoryPressure::Normal)
    }
    #[cfg(target_os = "linux")]
    {
        let meminfo = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
        let pressure = std::fs::read_to_string("/proc/pressure/memory").unwrap_or_default();
        linux_host_pressure(&meminfo, &pressure)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        HostMemoryPressure::Normal
    }
}

/// Combine Linux `MemAvailable / MemTotal` with ten-second PSI averages.
/// At least 10% partial stalls warn; at least 5% full stalls are critical.
/// Either signal can raise pressure; missing PSI never hides low available memory.
/// These are host-wide signals, not a replacement for a launcher's cgroup limits.
pub fn linux_host_pressure(meminfo: &str, pressure: &str) -> HostMemoryPressure {
    fn kib(input: &str, name: &str) -> Option<u64> {
        let mut fields = input
            .lines()
            .find_map(|line| line.strip_prefix(name))?
            .split_whitespace();
        let value = fields.next()?.parse::<u64>().ok()?;
        (fields.next()? == "kB" && fields.next().is_none()).then_some(value)
    }
    fn average(input: &str, name: &str) -> Option<f64> {
        let line = input.lines().find_map(|line| line.strip_prefix(name))?;
        let value = line
            .split_whitespace()
            .find_map(|field| field.strip_prefix("avg10="))?
            .parse::<f64>()
            .ok()?;
        (value.is_finite() && (0.0..=100.0).contains(&value)).then_some(value)
    }
    let available = kib(meminfo, "MemAvailable:");
    let total = kib(meminfo, "MemTotal:");
    let ratio = match (available, total) {
        (Some(available), Some(total)) if total > 0 && available <= total => {
            ((u128::from(available) * 10_000) / u128::from(total)) as u32
        }
        _ => 10_000,
    };
    let available_pressure = classify_available_ratio_bps(ratio);
    if available_pressure == HostMemoryPressure::Critical
        || average(pressure, "full ").is_some_and(|value| value >= 5.0)
    {
        HostMemoryPressure::Critical
    } else if available_pressure == HostMemoryPressure::Warn
        || average(pressure, "some ").is_some_and(|value| value >= 10.0)
    {
        HostMemoryPressure::Warn
    } else {
        HostMemoryPressure::Normal
    }
}

#[cfg(test)]
mod linux_pressure_tests {
    use super::{HostMemoryPressure, linux_host_pressure};

    #[test]
    fn availability_and_stalls_independently_raise_pressure() {
        let normal = "MemTotal: 10000 kB\nMemAvailable: 7000 kB\n";
        assert_eq!(linux_host_pressure(normal, ""), HostMemoryPressure::Normal);
        assert_eq!(
            linux_host_pressure("MemTotal: 10000 kB\nMemAvailable: 1499 kB", ""),
            HostMemoryPressure::Warn
        );
        assert_eq!(
            linux_host_pressure("MemTotal: 10000 kB\nMemAvailable: 799 kB", ""),
            HostMemoryPressure::Critical
        );
        assert_eq!(
            linux_host_pressure(normal, "some avg10=10.00 avg60=0.00 total=42"),
            HostMemoryPressure::Warn
        );
        assert_eq!(
            linux_host_pressure(normal, "full avg10=5.00 avg60=0.00 total=42"),
            HostMemoryPressure::Critical
        );
        assert_eq!(
            linux_host_pressure("", "full avg10=5.00"),
            HostMemoryPressure::Critical
        );
    }

    #[test]
    fn malformed_or_unavailable_metrics_do_not_invent_pressure() {
        for meminfo in [
            "",
            "MemTotal: 0 kB\nMemAvailable: 0 kB",
            "MemTotal: 1 kB\nMemAvailable: 2 kB",
            "MemTotal: 100 bytes\nMemAvailable: 1 bytes",
        ] {
            for pressure in [
                "",
                "full avg10=NaN",
                "full avg10=inf",
                "full avg10=-1",
                "full avg10=101",
                "full avg60=100",
            ] {
                assert_eq!(
                    linux_host_pressure(meminfo, pressure),
                    HostMemoryPressure::Normal
                );
            }
        }
        let maximum = format!("MemTotal: {} kB\nMemAvailable: {} kB", u64::MAX, u64::MAX);
        assert_eq!(
            linux_host_pressure(&maximum, ""),
            HostMemoryPressure::Normal
        );
    }
}

#[cfg(target_os = "macos")]
fn sample_host_pressure_macos() -> Option<HostMemoryPressure> {
    use std::mem::MaybeUninit;

    // `libSystem.B.dylib` is always linked on macOS; declaring the three Mach
    // port functions directly avoids `libc`'s deprecated wrappers and ensures
    // we release the host port send right via `mach_port_deallocate`.
    unsafe extern "C" {
        static mach_task_self_: libc::mach_port_t;
        fn mach_host_self() -> libc::mach_port_t;
        fn mach_port_deallocate(
            task: libc::mach_port_t,
            name: libc::mach_port_t,
        ) -> libc::kern_return_t;
    }

    // SAFETY: `mach_host_self` returns a Mach send right for the host port that
    // we explicitly release with `mach_port_deallocate` before returning.
    let host_port = unsafe { mach_host_self() };
    let mut stats = MaybeUninit::<libc::vm_statistics64>::zeroed();
    let mut count = libc::HOST_VM_INFO64_COUNT;

    // SAFETY: `stats` is valid writable storage sized for `vm_statistics64`,
    // `count` is initialized to `HOST_VM_INFO64_COUNT` in `integer_t` units,
    // and `host_port` is released immediately afterward.
    let kr = unsafe {
        let rc = libc::host_statistics64(
            host_port,
            libc::HOST_VM_INFO64,
            stats.as_mut_ptr().cast::<libc::integer_t>(),
            &mut count,
        );
        let _ = mach_port_deallocate(mach_task_self_, host_port);
        rc
    };

    if kr != libc::KERN_SUCCESS {
        return None;
    }

    // SAFETY: `host_statistics64` returned `KERN_SUCCESS` and populated `stats`.
    let vm = unsafe { stats.assume_init() };
    let free = u64::from(vm.free_count);
    let inactive = u64::from(vm.inactive_count);
    let active = u64::from(vm.active_count);
    let wired = u64::from(vm.wire_count);
    let speculative = u64::from(vm.speculative_count);
    let compressed = u64::from(vm.compressor_page_count);

    let available = free.saturating_add(inactive);
    let total = available
        .saturating_add(active)
        .saturating_add(wired)
        .saturating_add(speculative)
        .saturating_add(compressed);

    if total == 0 {
        return None;
    }

    let ratio_bps = available.saturating_mul(10_000) / total;
    let ratio_bps_u32 = u32::try_from(ratio_bps).unwrap_or(10_000);
    Some(classify_available_ratio_bps(ratio_bps_u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classification_preserves_report_values_at_pressure_boundaries() {
        for (bps, expected) in [
            (799, "critical"),
            (800, "warn"),
            (1499, "warn"),
            (1500, "normal"),
        ] {
            let pressure = classify_available_ratio_bps(bps);
            assert_eq!(serde_json::to_value(pressure).unwrap(), expected);
        }
    }

    #[test]
    fn host_pressure_classifier_and_sampler_behave_cleanly() {
        assert_eq!(
            classify_available_ratio_bps(500),
            HostMemoryPressure::Critical
        );
        assert_eq!(
            classify_available_ratio_bps(1_000),
            HostMemoryPressure::Warn
        );
        assert_eq!(
            classify_available_ratio_bps(2_500),
            HostMemoryPressure::Normal
        );

        let sampled = sample_host_pressure();
        assert!(matches!(
            sampled,
            HostMemoryPressure::Normal | HostMemoryPressure::Warn | HostMemoryPressure::Critical
        ));
    }
}
