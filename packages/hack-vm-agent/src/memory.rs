//! Zero-fork native Rust memory telemetry and reclaim (`CAP_MEMORY`).
use crate::system::SystemOps;
use hack_vm_protocol::Response;
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

/// Upper bound for procfs files read by memory telemetry (64 KiB).
const MAX_PROC_FILE_BYTES: u64 = 64 * 1024;

/// Parsed fields from `/proc/meminfo` in KiB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemInfo {
    pub total_kib: u64,
    pub available_kib: u64,
    pub free_kib: u64,
    pub buffers_kib: u64,
    pub cached_kib: u64,
    pub reclaimable_kib: u64,
}

fn read_bounded(path: &Path) -> io::Result<String> {
    let file = File::open(path)?;
    let mut buf = String::new();
    file.take(MAX_PROC_FILE_BYTES).read_to_string(&mut buf)?;
    Ok(buf)
}

/// Parse `/proc/meminfo` content without spawning any subprocesses or using floating point.
pub fn parse_meminfo(content: &str) -> Option<MemInfo> {
    let mut total = None;
    let mut available = None;
    let mut free = 0u64;
    let mut buffers = 0u64;
    let mut cached = 0u64;
    let mut reclaimable = 0u64;

    for line in content.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let target = match key {
            "MemTotal" => {
                let value = rest.split_ascii_whitespace().next()?.parse::<u64>().ok()?;
                total = Some(value);
                continue;
            }
            "MemAvailable" => {
                let value = rest.split_ascii_whitespace().next()?.parse::<u64>().ok()?;
                available = Some(value);
                continue;
            }
            "MemFree" => &mut free,
            "Buffers" => &mut buffers,
            "Cached" => &mut cached,
            "SReclaimable" => &mut reclaimable,
            _ => continue,
        };
        *target = rest.split_ascii_whitespace().next()?.parse::<u64>().ok()?;
    }

    let total_kib = total?;
    let available_kib = available.unwrap_or_else(|| {
        free.saturating_add(buffers)
            .saturating_add(cached)
            .saturating_add(reclaimable)
    });
    Some(MemInfo {
        total_kib,
        available_kib,
        free_kib: free,
        buffers_kib: buffers,
        cached_kib: cached,
        reclaimable_kib: reclaimable,
    })
}

/// Parse a non-negative fixed-point decimal percentage (e.g. `"12.34"`, `"0.5"`, `"100.00"`)
/// into hundredths of a percent (`0..=10_000`) using integer arithmetic only.
pub fn parse_percent_x100(raw: &str) -> Option<u32> {
    if raw.is_empty() {
        return None;
    }
    let (whole_str, frac_str) = match raw.split_once('.') {
        Some((w, f)) => (w, Some(f)),
        None => (raw, None),
    };
    if whole_str.is_empty() || !whole_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let whole: u32 = whole_str.parse().ok()?;
    let frac: u32 = match frac_str {
        None => 0,
        Some(f) => {
            if f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let bytes = f.as_bytes();
            let tenths = u32::from(bytes[0] - b'0');
            let hundredths = if bytes.len() >= 2 {
                u32::from(bytes[1] - b'0')
            } else {
                0
            };
            tenths * 10 + hundredths
        }
    };
    Some(whole.saturating_mul(100).saturating_add(frac).min(10_000))
}

/// Parse `/proc/pressure/memory` and extract `(some_avg10_x100, full_avg10_x100)`.
pub fn parse_psi_memory(content: &str) -> (u32, u32) {
    let mut some = 0u32;
    let mut full = 0u32;
    for line in content.lines() {
        let mut tokens = line.split_ascii_whitespace();
        let Some(kind) = tokens.next() else {
            continue;
        };
        let target = match kind {
            "some" => &mut some,
            "full" => &mut full,
            _ => continue,
        };
        for token in tokens {
            if let Some(raw) = token.strip_prefix("avg10=") {
                if let Some(val) = parse_percent_x100(raw) {
                    *target = val;
                }
                break;
            }
        }
    }
    (some, full)
}

/// Read `<proc_root>/meminfo` and optional `<proc_root>/pressure/memory`.
pub fn read_meminfo(proc_root: &Path) -> io::Result<MemInfo> {
    let content = read_bounded(&proc_root.join("meminfo"))?;
    parse_meminfo(&content).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "meminfo"))
}

/// Collect guest memory usage and PSI averages under `proc_root`.
pub fn read_memory_stats(proc_root: &Path) -> Response {
    let Ok(info) = read_meminfo(proc_root) else {
        return Response::Unknown {};
    };
    let (psi_some_avg10_x100, psi_full_avg10_x100) =
        match read_bounded(&proc_root.join("pressure/memory")) {
            Ok(content) => parse_psi_memory(&content),
            Err(_) => (0, 0),
        };
    Response::MemoryStats {
        total_kib: info.total_kib,
        available_kib: info.available_kib,
        free_kib: info.free_kib,
        buffers_kib: info.buffers_kib,
        cached_kib: info.cached_kib,
        reclaimable_kib: info.reclaimable_kib,
        psi_some_avg10_x100,
        psi_full_avg10_x100,
    }
}

/// Optionally sync, drop kernel caches, and compact memory, reporting the measured
/// `MemAvailable` gain in KiB.
pub fn reclaim_memory(
    system: &dyn SystemOps,
    sync_first: bool,
    drop_caches: u8,
    compact: bool,
) -> Response {
    if drop_caches > 3 {
        return Response::Invalid {};
    }
    let Ok(before) = read_meminfo(system.proc_root()) else {
        return Response::Unknown {};
    };
    if sync_first {
        system.sync();
    }
    if drop_caches > 0 {
        let level = match drop_caches {
            1 => "1\n",
            2 => "2\n",
            3 => "3\n",
            _ => unreachable!(),
        };
        if system.write_sysctl("sys/vm/drop_caches", level).is_err() {
            return Response::Unknown {};
        }
    }
    if compact {
        match system.write_sysctl("sys/vm/compact_memory", "1\n") {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound && drop_caches > 0 => {
                // Kernels without CONFIG_COMPACTION omit compact_memory; keep the drop_caches result.
            }
            Err(_) => return Response::Unknown {},
        }
    }
    let Ok(after) = read_meminfo(system.proc_root()) else {
        return Response::Unknown {};
    };
    Response::MemoryReclaimed {
        reclaimed_kib: after.available_kib.saturating_sub(before.available_kib),
        available_after_kib: after.available_kib,
    }
}

/// Drop page cache and/or trigger kernel memory compaction, reporting before/after
/// `MemAvailable` and `Cached` KiB plus elapsed microseconds (`CAP_MEMORY`).
pub fn trim_memory(
    system: &dyn SystemOps,
    drop_caches: bool,
    compact_memory: bool,
) -> Response {
    let started = std::time::Instant::now();
    let Ok(before) = read_meminfo(system.proc_root()) else {
        return Response::Unknown {};
    };
    if drop_caches && system.write_sysctl("sys/vm/drop_caches", "1\n").is_err() {
        return Response::Unknown {};
    }
    if compact_memory {
        match system.write_sysctl("sys/vm/compact_memory", "1\n") {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                // Ignore ENOENT when the guest kernel was built without CONFIG_COMPACTION.
            }
            Err(_) => return Response::Unknown {},
        }
    }
    let Ok(after) = read_meminfo(system.proc_root()) else {
        return Response::Unknown {};
    };
    let elapsed_us = started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
    Response::MemoryTrimResult {
        before_available_kb: before.available_kib,
        after_available_kb: after.available_kib,
        before_cached_kb: before.cached_kib,
        after_cached_kb: after.cached_kib,
        elapsed_us,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        path::PathBuf,
        sync::{
            Mutex,
            atomic::{AtomicUsize, Ordering},
        },
    };

    const SAMPLE_MEMINFO: &str = "\
MemTotal:       16384000 kB
MemFree:         4096000 kB
MemAvailable:   10240000 kB
Buffers:          512000 kB
Cached:          5120000 kB
SwapCached:            0 kB
SReclaimable:     384000 kB
SUnreclaim:       128000 kB
";

    const SAMPLE_PSI: &str = "\
some avg10=12.34 avg60=5.67 avg300=1.23 total=987654
full avg10=0.45 avg60=0.12 avg300=0.03 total=12345
";

    #[test]
    fn parses_meminfo_and_psi_without_floats() {
        let info = parse_meminfo(SAMPLE_MEMINFO).unwrap();
        assert_eq!(
            info,
            MemInfo {
                total_kib: 16_384_000,
                available_kib: 10_240_000,
                free_kib: 4_096_000,
                buffers_kib: 512_000,
                cached_kib: 5_120_000,
                reclaimable_kib: 384_000,
            }
        );
        assert_eq!(parse_psi_memory(SAMPLE_PSI), (1234, 45));
    }

    #[test]
    fn percent_parser_handles_edge_cases_and_bounds() {
        assert_eq!(parse_percent_x100("0.00"), Some(0));
        assert_eq!(parse_percent_x100("0.05"), Some(5));
        assert_eq!(parse_percent_x100("0.5"), Some(50));
        assert_eq!(parse_percent_x100("7"), Some(700));
        assert_eq!(parse_percent_x100("99.99"), Some(9999));
        assert_eq!(parse_percent_x100("100.00"), Some(10_000));
        assert_eq!(parse_percent_x100("105.50"), Some(10_000));
        assert_eq!(parse_percent_x100("12.349"), Some(1234));
        assert_eq!(parse_percent_x100(""), None);
        assert_eq!(parse_percent_x100("12."), None);
        assert_eq!(parse_percent_x100("-1.00"), None);
        assert_eq!(parse_percent_x100("abc"), None);
    }

    #[test]
    fn meminfo_rejects_missing_or_corrupt_fields_and_falls_back_for_available() {
        assert_eq!(parse_meminfo(""), None);
        assert_eq!(parse_meminfo("MemTotal: bogus kB\n"), None);
        assert_eq!(parse_meminfo("MemTotal: 1024 kB\nCached: nope kB\n"), None);

        let without_available = "MemTotal: 4096 kB\nMemFree: 1000 kB\nBuffers: 200 kB\nCached: 300 kB\nSReclaimable: 50 kB\n";
        let info = parse_meminfo(without_available).unwrap();
        assert_eq!(info.available_kib, 1550);
    }

    struct MockProc {
        root: PathBuf,
        sync_calls: AtomicUsize,
        after_meminfo: Mutex<Option<String>>,
    }

    impl MockProc {
        fn new(label: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "hack-vm-agent-mem-{label}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(root.join("pressure")).unwrap();
            fs::create_dir_all(root.join("sys/vm")).unwrap();
            fs::write(root.join("meminfo"), SAMPLE_MEMINFO).unwrap();
            fs::write(root.join("sys/vm/drop_caches"), "").unwrap();
            fs::write(root.join("sys/vm/compact_memory"), "").unwrap();
            Self {
                root,
                sync_calls: AtomicUsize::new(0),
                after_meminfo: Mutex::new(None),
            }
        }
    }

    impl Drop for MockProc {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    impl SystemOps for MockProc {
        fn proc_root(&self) -> &Path {
            &self.root
        }

        fn sync(&self) {
            self.sync_calls.fetch_add(1, Ordering::SeqCst);
        }

        fn write_sysctl(&self, rel_path: &str, value: &str) -> io::Result<()> {
            let path = self.root.join(rel_path);
            let mut file = fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(path)?;
            io::Write::write_all(&mut file, value.as_bytes())?;
            if rel_path == "sys/vm/drop_caches"
                && let Some(updated) = self.after_meminfo.lock().unwrap().take()
            {
                fs::write(self.root.join("meminfo"), updated)?;
            }
            Ok(())
        }

        fn set_realtime_clock(&self, _host_unix_ns: u64) -> io::Result<u64> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
    }

    #[test]
    fn memory_stats_defaults_psi_when_pressure_file_is_absent() {
        let mock = MockProc::new("no-psi");
        assert_eq!(
            read_memory_stats(mock.proc_root()),
            Response::MemoryStats {
                total_kib: 16_384_000,
                available_kib: 10_240_000,
                free_kib: 4_096_000,
                buffers_kib: 512_000,
                cached_kib: 5_120_000,
                reclaimable_kib: 384_000,
                psi_some_avg10_x100: 0,
                psi_full_avg10_x100: 0,
            }
        );
        fs::write(mock.root.join("pressure/memory"), SAMPLE_PSI).unwrap();
        assert_eq!(
            read_memory_stats(mock.proc_root()),
            Response::MemoryStats {
                total_kib: 16_384_000,
                available_kib: 10_240_000,
                free_kib: 4_096_000,
                buffers_kib: 512_000,
                cached_kib: 5_120_000,
                reclaimable_kib: 384_000,
                psi_some_avg10_x100: 1234,
                psi_full_avg10_x100: 45,
            }
        );
    }

    #[test]
    fn reclaim_memory_writes_sysctls_syncs_and_measures_delta() {
        let mock = MockProc::new("reclaim");
        *mock.after_meminfo.lock().unwrap() = Some(
            SAMPLE_MEMINFO.replace("MemAvailable:   10240000 kB", "MemAvailable:   13312000 kB"),
        );

        let reply = reclaim_memory(&mock, true, 3, true);
        assert_eq!(
            reply,
            Response::MemoryReclaimed {
                reclaimed_kib: 3_072_000,
                available_after_kib: 13_312_000,
            }
        );
        assert_eq!(mock.sync_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            fs::read_to_string(mock.root.join("sys/vm/drop_caches")).unwrap(),
            "3\n"
        );
        assert_eq!(
            fs::read_to_string(mock.root.join("sys/vm/compact_memory")).unwrap(),
            "1\n"
        );

        // Saturates to 0 if available memory dropped concurrently.
        *mock.after_meminfo.lock().unwrap() = Some(
            SAMPLE_MEMINFO.replace("MemAvailable:   10240000 kB", "MemAvailable:    9000000 kB"),
        );
        let reply = reclaim_memory(&mock, false, 1, false);
        assert_eq!(
            reply,
            Response::MemoryReclaimed {
                reclaimed_kib: 0,
                available_after_kib: 9_000_000,
            }
        );
        assert_eq!(mock.sync_calls.load(Ordering::SeqCst), 1);
        assert_eq!(reclaim_memory(&mock, false, 4, false), Response::Invalid {});
    }

    #[test]
    fn trim_memory_writes_sysctls_and_ignores_missing_compact_memory() {
        let mock = MockProc::new("trim");
        *mock.after_meminfo.lock().unwrap() = Some(
            SAMPLE_MEMINFO
                .replace("MemAvailable:   10240000 kB", "MemAvailable:   12288000 kB")
                .replace("Cached:          5120000 kB", "Cached:          3072000 kB"),
        );

        let reply = trim_memory(&mock, true, true);
        match reply {
            Response::MemoryTrimResult {
                before_available_kb,
                after_available_kb,
                before_cached_kb,
                after_cached_kb,
                ..
            } => {
                assert_eq!(before_available_kb, 10_240_000);
                assert_eq!(after_available_kb, 12_288_000);
                assert_eq!(before_cached_kb, 5_120_000);
                assert_eq!(after_cached_kb, 3_072_000);
            }
            other => panic!("unexpected trim_memory response: {other:?}"),
        }
        assert_eq!(
            fs::read_to_string(mock.root.join("sys/vm/drop_caches")).unwrap(),
            "1\n"
        );
        assert_eq!(
            fs::read_to_string(mock.root.join("sys/vm/compact_memory")).unwrap(),
            "1\n"
        );

        // Removing compact_memory (simulating ENOENT on kernels without CONFIG_COMPACTION)
        // must still succeed even when drop_caches is false.
        fs::remove_file(mock.root.join("sys/vm/compact_memory")).unwrap();
        let reply_no_compact = trim_memory(&mock, false, true);
        assert!(matches!(
            reply_no_compact,
            Response::MemoryTrimResult {
                before_available_kb: 12_288_000,
                after_available_kb: 12_288_000,
                before_cached_kb: 3_072_000,
                after_cached_kb: 3_072_000,
                ..
            }
        ));
    }
}
