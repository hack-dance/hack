//! Passive version-one CPU accounting. The launcher owns the file. No
//! report failure changes command execution or adds a second wait.
use serde::Serialize;
use std::{
    env, io,
    mem::MaybeUninit,
    os::unix::process::ExitStatusExt,
    path::Path,
    process::{Child, Command, ExitCode, ExitStatus},
    sync::{Mutex, OnceLock},
};

const KEY: &str = "HACK_NATIVE_CPU_REPORT_FD";
const MAX_CHILDREN: usize = 2048;
const MAX_BYTES: usize = 512 * 1024;
static REPORT: OnceLock<Report> = OnceLock::new();

struct Report {
    fd: i32,
    original: Identity,
    counts: Mutex<Counts>,
}

#[derive(PartialEq, Eq)]
struct Identity {
    device: libc::dev_t,
    inode: libc::ino_t,
    modified: (libc::time_t, libc::c_long),
    changed: (libc::time_t, libc::c_long),
}

fn identify(fd: i32) -> Option<Identity> {
    let mut file = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: fstat checks the untrusted descriptor. Only read its output on success.
    if unsafe { libc::fstat(fd, file.as_mut_ptr()) } != 0 {
        return None;
    }
    let file = unsafe { file.assume_init() };
    (file.st_mode & libc::S_IFMT == libc::S_IFREG
        && file.st_mode & 0o7777 == 0o600
        && file.st_uid == unsafe { libc::getuid() }
        && file.st_nlink == 1
        && file.st_size == 0)
        .then_some(Identity {
            device: file.st_dev,
            inode: file.st_ino,
            modified: (file.st_mtime, file.st_mtime_nsec),
            changed: (file.st_ctime, file.st_ctime_nsec),
        })
}

fn descriptor(value: &str) -> Option<i32> {
    if value.len() > 3 || value.starts_with('0') || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse().ok().filter(|fd| (3..=255).contains(fd))
}

/// # Safety
/// Only call before starting workers or allowing another thread to read
/// the process environment. The flag is private to this invocation.
pub(super) unsafe fn initialize() {
    let Some(raw) = env::var_os(KEY) else { return };
    // SAFETY: main calls this once, on entry, while single-threaded.
    unsafe { env::remove_var(KEY) };
    let Some(fd) = raw.to_str().and_then(descriptor) else {
        return;
    };
    let Some(original) = identify(fd) else { return };
    // Do not leak the preopened descriptor to a command's children.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == 0 {
        let _ = REPORT.set(Report {
            fd,
            original,
            counts: Mutex::default(),
        });
    }
}

/// Only the final exec transfer can pass the original capability onward.
pub(super) fn transfer(cmd: &mut Command) {
    if let Some(report) = REPORT.get()
        && identify(report.fd).as_ref() == Some(&report.original)
        && unsafe { libc::fcntl(report.fd, libc::F_SETFD, 0) } == 0
    {
        cmd.env(KEY, report.fd.to_string());
    }
}

#[derive(Default)]
struct Counts {
    started: usize,
    missing: usize,
    unclassified: usize,
    records: Vec<Record>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    sequence: usize,
    category: &'static str,
    exit_code: Option<i32>,
    cpu_time_ms: Option<f64>,
    max_rss_bytes: Option<u64>,
}

fn ms(value: libc::timeval) -> Option<f64> {
    if value.tv_sec < 0 || !(0..1_000_000).contains(&value.tv_usec) {
        return None;
    }
    Some(value.tv_sec as f64 * 1000.0 + value.tv_usec as f64 / 1000.0)
}

fn category(cmd: &Command) -> &'static str {
    match Path::new(cmd.get_program())
        .file_name()
        .and_then(|s| s.to_str())
    {
        Some(crate::installation::COMPILER) => "compiler",
        Some("docker") if cmd.get_args().next().is_some_and(|s| s == "compose") => "compose",
        Some("docker") => "docker",
        Some("ps" | "sysctl" | "git") => "other",
        _ => "unclassified",
    }
}

pub(super) struct Sample {
    sequence: usize,
    category: &'static str,
}

impl Sample {
    pub(super) fn begin(cmd: &Command) -> Option<Self> {
        let mut counts = REPORT.get()?.counts.lock().ok()?;
        counts.started += 1;
        if counts.started > MAX_CHILDREN {
            return None;
        }
        let category = category(cmd);
        counts.unclassified += usize::from(category == "unclassified");
        Some(Self {
            sequence: counts.started,
            category,
        })
    }

    fn complete(&self, status: ExitStatus, usage: libc::rusage) {
        let exit_code = status.code().or_else(|| status.signal().map(|s| 128 + s));
        let cpu_time_ms = ms(usage.ru_utime)
            .zip(ms(usage.ru_stime))
            .map(|(user, system)| user + system);
        let max_rss_bytes = u64::try_from(usage.ru_maxrss)
            .ok()
            .and_then(|v| v.checked_mul(if cfg!(target_os = "linux") { 1024 } else { 1 }));
        if let Some(mut counts) = REPORT.get().and_then(|r| r.counts.lock().ok()) {
            counts.missing += usize::from(
                exit_code.is_none() || cpu_time_ms.is_none() || max_rss_bytes.is_none(),
            );
            counts.records.push(Record {
                sequence: self.sequence,
                category: self.category,
                exit_code,
                cpu_time_ms,
                max_rss_bytes,
            });
        }
    }
}

/// Task owns this child. Replace its original wait only when collecting.
/// The caller records the returned status before any further signaling.
pub(super) fn reap(
    child: &mut Child,
    sample: Option<&Sample>,
    block: bool,
) -> io::Result<Option<ExitStatus>> {
    let Some(sample) = sample else {
        return if block {
            child.wait().map(Some)
        } else {
            child.try_wait()
        };
    };
    let mut status = 0;
    let mut usage = MaybeUninit::<libc::rusage>::uninit();
    let options = if block { 0 } else { libc::WNOHANG };
    let pid = child.id() as i32;
    loop {
        // SAFETY: this is the sole waiter for this positive child PID.
        let rc = unsafe { libc::wait4(pid, &mut status, options, usage.as_mut_ptr()) };
        if rc == 0 {
            return Ok(None);
        }
        if rc == pid {
            if !libc::WIFEXITED(status) && !libc::WIFSIGNALED(status) {
                continue;
            }
            let status = ExitStatus::from_raw(status);
            sample.complete(status, unsafe { usage.assume_init() });
            return Ok(Some(status));
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

fn own_cpu() -> Option<(f64, f64)> {
    let mut usage = MaybeUninit::<libc::rusage>::uninit();
    // SAFETY: getrusage initializes the buffer when it succeeds.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } != 0 {
        return None;
    }
    let usage = unsafe { usage.assume_init() };
    Some((ms(usage.ru_utime)?, ms(usage.ru_stime)?))
}

impl Counts {
    fn report(&self, status: ExitCode) -> Option<Vec<u8>> {
        let times = own_cpu();
        // ExitCode is opaque. Unix process exit values fit in a byte.
        let code = (0..=u8::MAX).find(|&n| ExitCode::from(n) == status);
        let complete = self.started == self.records.len()
            && self.unclassified == 0
            && self.missing == 0
            && times.is_some()
            && code.is_some();
        let bytes = serde_json::to_vec(&serde_json::json!({
            "version": 1, "recordsComplete": complete, "exitCode": code,
            "selfUserMs": times.map(|(u,_)| u), "selfSystemMs": times.map(|(_,s)| s),
            "started": self.started, "ended": self.records.len(),
            "duplicates": 0, "unclassified": self.unclassified, "missing": self.missing,
            "overflow": self.started > MAX_CHILDREN, "records": self.records,
        }))
        .ok()?;
        (bytes.len() <= MAX_BYTES).then_some(bytes)
    }
}

pub(super) fn finish(status: ExitCode) {
    let Some(report) = REPORT.get() else { return };
    let Some(bytes) = report.counts.lock().ok().and_then(|v| v.report(status)) else {
        return;
    };
    // A positional write beyond RLIMIT_FSIZE can terminate the process
    // with SIGXFSZ before pwrite returns. Leave the optional report empty.
    let mut limit = MaybeUninit::<libc::rlimit>::uninit();
    if unsafe { libc::getrlimit(libc::RLIMIT_FSIZE, limit.as_mut_ptr()) } != 0
        || unsafe { limit.assume_init() }.rlim_cur < bytes.len() as libc::rlim_t
    {
        return;
    }
    if identify(report.fd).as_ref() == Some(&report.original) {
        // SAFETY: the kernel checks the descriptor. One bounded positional
        // write, without truncation, a retry or a change to the shared offset.
        unsafe {
            libc::pwrite(report.fd, bytes.as_ptr().cast(), bytes.len(), 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn decimal_private_descriptor_only() {
        for value in [
            "", " 3", "03", "-3", "+3", "0", "1", "2", "256", "255\n", "٣",
        ] {
            assert_eq!(descriptor(value), None);
        }
        for fd in 3..=255 {
            assert_eq!(descriptor(&fd.to_string()), Some(fd));
        }
    }

    #[test]
    fn only_complete_small_attributed_observations_are_complete() {
        let mut counts = Counts::default();
        let read = |counts: &Counts| {
            let json = counts.report(ExitCode::from(137)).unwrap();
            serde_json::from_slice::<serde_json::Value>(&json).unwrap()
        };
        let initial = read(&counts);
        assert_eq!(initial["exitCode"], 137);
        assert_eq!(initial["recordsComplete"], true);
        counts.started = 1;
        assert_eq!(read(&counts)["recordsComplete"], false);
        for n in 1..=MAX_CHILDREN {
            counts.records.push(Record {
                sequence: n,
                category: "compiler",
                exit_code: Some(7),
                cpu_time_ms: Some(0.5),
                max_rss_bytes: Some(2048),
            });
        }
        counts.started = MAX_CHILDREN;
        assert_eq!(read(&counts)["recordsComplete"], true);
        counts.unclassified = 1;
        assert_eq!(read(&counts)["recordsComplete"], false);
        counts.unclassified = 0;
        counts.missing = 1;
        assert_eq!(read(&counts)["recordsComplete"], false);
        counts.missing = 0;
        counts.started += 1;
        let capped = read(&counts);
        assert_eq!(capped["overflow"], true);
        assert_eq!(capped["recordsComplete"], false);
    }
}
