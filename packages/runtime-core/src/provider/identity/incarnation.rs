//! Absence of a recorded incarnation never grants authority over its replacement.
use super::*;

/// Read birth time independently of executable lookup, including unreaped children.
#[cfg(target_os = "macos")]
pub(crate) fn birth(pid: i32) -> Result<(u64, u32), CandidateError> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    // SAFETY: correctly sized writable output, initialized before inspection.
    let count = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            // Nonzero includes zombies: their birth still binds our direct
            // Child before try_wait reaps it. Executable lookup cannot do that.
            1,
            info.as_mut_ptr().cast(),
            std::mem::size_of::<libc::proc_bsdinfo>() as i32,
        )
    };
    if count as usize != std::mem::size_of::<libc::proc_bsdinfo>() {
        return Err(CandidateError::new(
            "process_identity_unavailable",
            "Cannot read the recorded process incarnation. Run hack ps --json to inspect retained state.",
        ));
    }
    // SAFETY: a complete native record was returned into valid storage.
    let info = unsafe { info.assume_init() };
    let start = info
        .pbi_start_tvsec
        .checked_mul(1_000_000)
        .and_then(|value| value.checked_add(info.pbi_start_tvusec))
        .filter(|value| *value > 0)
        .ok_or_else(|| {
            CandidateError::new(
                "process_identity_unavailable",
                "Process birth time is unavailable. Run hack ps --json to inspect retained state.",
            )
        })?;
    Ok((start, info.pbi_uid))
}
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn birth(_pid: i32) -> Result<(u64, u32), CandidateError> {
    Err(CandidateError::new(
        "unsupported_host",
        "Native process birth inspection requires macOS.",
    ))
}

/// Whether `pid` is a zombie: it exited and its parent has not reaped it yet. It runs
/// nothing and holds no resources but its pid, which cannot be reused meanwhile.
#[cfg(target_os = "macos")]
fn zombie(pid: i32) -> bool {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    // SAFETY: correctly sized writable output; the nonzero argument includes zombies.
    let count = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            1,
            info.as_mut_ptr().cast(),
            std::mem::size_of::<libc::proc_bsdinfo>() as i32,
        )
    };
    // SAFETY: inspected only when the complete record was returned.
    count as usize == std::mem::size_of::<libc::proc_bsdinfo>()
        && unsafe { info.assume_init() }.pbi_status == libc::SZOMB
}
#[cfg(all(test, target_os = "linux"))]
fn zombie(pid: i32) -> bool {
    super::linux::current_procfs_view()
        .and_then(|view| super::linux::observe_incarnation(pid, &view))
        .is_ok_and(|observed| observed.linux_thread_group_exited)
}
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn zombie(_pid: i32) -> bool {
    false
}

/// HACK-2579: whether the recorded provider is gone: its pid no longer exists, it is a
/// zombie (killed but not reaped by a parent that is still alive), or the pid now
/// belongs to another process (a different birth). An incarnation that cannot be
/// read is not gone; the caller's own identity checks then decide, as before.
#[cfg(not(target_os = "linux"))]
pub(crate) fn provider_gone(recorded: &ProcessIdentity) -> Result<bool, CandidateError> {
    match alive(recorded.pid) {
        Ok(false) => return Ok(true),
        Ok(true) => {}
        // `kill 0` refused (EPERM): the pid belongs to a process we may not signal. A
        // readable birth under another uid or time proves the recorded provider gone.
        Err(error) => {
            return match birth(recorded.pid) {
                Ok((start, uid)) if start != recorded.start_micros || uid != recorded.uid => {
                    Ok(true)
                }
                _ => Err(error),
            };
        }
    }
    if zombie(recorded.pid) {
        return Ok(true);
    }
    Ok(birth(recorded.pid).is_ok_and(|(start, _)| start != recorded.start_micros))
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn incarnation_gone(recorded: &ProcessIdentity) -> Result<bool, CandidateError> {
    gone_with(recorded, || alive(recorded.pid), || birth(recorded.pid))
}
#[cfg(any(test, not(target_os = "linux")))]
fn gone_with(
    recorded: &ProcessIdentity,
    alive: impl FnOnce() -> Result<bool, CandidateError>,
    birth: impl FnOnce() -> Result<(u64, u32), CandidateError>,
) -> Result<bool, CandidateError> {
    if matches!(alive(), Ok(false)) {
        return Ok(true);
    }
    // UID/executable differences cannot authorize touching a live process. A
    // readable different birth alone proves the recorded incarnation is gone.
    Ok(birth()?.0 != recorded.start_micros)
}

#[cfg(target_os = "linux")]
pub(crate) fn incarnation_gone(recorded: &ProcessIdentity) -> Result<bool, CandidateError> {
    linux_gone_with(
        recorded,
        super::linux::current_procfs_view,
        || alive(recorded.pid),
        |view| super::linux::observe_incarnation(recorded.pid, view),
        false,
    )
}

/// On 64-bit Linux 6.9+ (`fs/pidfs.c`), `pidfs` assigns a monotonic 64-bit inode
/// number per `struct pid` that is never recycled after inode eviction. On 32-bit
/// Linux kernels, `pidfs` allocates 32-bit inodes via `idr` and returns them on
/// eviction, so a differing `st_ino` after reopening a pidfd cannot prove reuse.
#[cfg(any(target_os = "linux", test))]
fn pidfs_mismatch_proves_gone(
    pidfs_durable: bool,
    recorded: Option<u64>,
    observed: Option<u64>,
) -> bool {
    pidfs_durable
        && matches!(
            (recorded, observed),
            (Some(recorded), Some(observed)) if recorded > 0 && observed > 0 && recorded != observed
        )
}

#[cfg(any(target_os = "linux", test))]
fn linux_gone_with(
    recorded: &ProcessIdentity,
    view: impl FnOnce() -> Result<super::linux::ProcfsView, CandidateError>,
    mut alive: impl FnMut() -> Result<bool, CandidateError>,
    observe: impl FnOnce(
        &super::linux::ProcfsView,
    ) -> Result<super::linux::ObservedIncarnation, CandidateError>,
    allow_thread_group_exited: bool,
) -> Result<bool, CandidateError> {
    let boot = recorded
        .linux_boot_id
        .as_deref()
        .filter(|boot| super::linux::valid_boot_id(boot))
        .ok_or_else(|| {
            CandidateError::new(
                "process_identity_unavailable",
                "The retained Linux identity has no boot UUID; preserve unknown resources.",
            )
        })?;
    let recorded_ns = recorded
        .linux_pid_ns_ino
        .filter(|&ino| ino > 0)
        .ok_or_else(|| {
            CandidateError::new(
                "process_identity_unavailable",
                "The retained Linux identity has no PID namespace binding; preserve unknown resources.",
            )
        })?;
    // Prove procfs and syscall PID views agree BEFORE checking `alive()` or
    // thread-group exit so a mismatched view or cross-namespace ESRCH never grants absence.
    let current = view()?;
    if boot != current.boot_id {
        return Ok(true);
    }
    if recorded_ns != current.pid_ns_ino {
        return Err(CandidateError::new(
            "process_identity_unavailable",
            "The retained Linux identity belongs to a different PID namespace; preserve unknown resources.",
        ));
    }
    if matches!(alive(), Ok(false)) {
        return Ok(true);
    }
    let observed = match observe(&current) {
        Ok(observed) => observed,
        Err(_) if matches!(alive(), Ok(false)) => return Ok(true),
        Err(error) => return Err(error),
    };
    if allow_thread_group_exited && observed.linux_thread_group_exited {
        return Ok(true);
    }
    if recorded.start_micros != observed.start_micros {
        return Ok(true);
    }
    if pidfs_mismatch_proves_gone(
        cfg!(target_pointer_width = "64"),
        recorded.linux_pidfs_ino,
        observed.pidfs_ino,
    ) {
        return Ok(true);
    }
    Ok(false)
}

#[cfg(target_os = "linux")]
pub(crate) fn provider_gone(recorded: &ProcessIdentity) -> Result<bool, CandidateError> {
    linux_gone_with(
        recorded,
        super::linux::current_procfs_view,
        || alive(recorded.pid),
        |view| super::linux::observe_incarnation(recorded.pid, view),
        true,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_absence_rejects_mismatched_views_and_cross_namespace_and_detects_same_tick_reuse() {
        let view = super::super::linux::ProcfsView {
            boot_id: "11111111-2222-3333-4444-555555555555".into(),
            pid_ns_ino: 4_026_531_836,
        };
        let recorded = ProcessIdentity {
            pid: 4242,
            start_micros: 123_456,
            uid: 1000,
            executable: "/usr/bin/smolvm".into(),
            linux_boot_id: Some(view.boot_id.clone()),
            linux_pid_ns_ino: Some(view.pid_ns_ino),
            linux_pidfs_ino: Some(7001),
        };
        let obs = |start_micros, linux_thread_group_exited, pidfs_ino| {
            super::super::linux::ObservedIncarnation {
                start_micros,
                linux_thread_group_exited,
                pidfs_ino,
            }
        };
        let unavailable =
            || CandidateError::new("process_identity_unavailable", "procfs view mismatch");

        // Mismatched procfs/syscall PID view refuses even if local `kill(pid, 0)` reports ESRCH.
        for allow_thread_group_exited in [false, true] {
            assert!(
                linux_gone_with(
                    &recorded,
                    || Err(unavailable()),
                    || Ok(false),
                    |_| Ok(obs(recorded.start_micros, true, Some(7001))),
                    allow_thread_group_exited,
                )
                .is_err()
            );
        }

        // Cross-namespace receipt refuses even if local `kill(pid, 0)` reports ESRCH or exited.
        let mut cross_ns = recorded.clone();
        cross_ns.linux_pid_ns_ino = Some(view.pid_ns_ino + 1);
        for allow_thread_group_exited in [false, true] {
            assert!(
                linux_gone_with(
                    &cross_ns,
                    || Ok(view.clone()),
                    || Ok(false),
                    |_| Ok(obs(recorded.start_micros, true, Some(7001))),
                    allow_thread_group_exited,
                )
                .is_err()
            );
        }

        // Missing namespace binding refuses even when local PID is absent.
        let mut missing_ns = recorded.clone();
        missing_ns.linux_pid_ns_ino = None;
        assert!(
            linux_gone_with(
                &missing_ns,
                || Ok(view.clone()),
                || Ok(false),
                |_| Ok(obs(recorded.start_micros, false, Some(7001))),
                false,
            )
            .is_err()
        );

        // Same boot, namespace, PID, and start tick with different pidfs inode proves reuse
        // ONLY on 64-bit targets where pidfs inode numbers are monotonic and never recycled.
        assert!(pidfs_mismatch_proves_gone(true, Some(7001), Some(7002)));
        assert!(!pidfs_mismatch_proves_gone(false, Some(7001), Some(7002)));
        assert!(!pidfs_mismatch_proves_gone(true, Some(7001), Some(7001)));
        assert!(!pidfs_mismatch_proves_gone(true, Some(7001), None));
        assert!(!pidfs_mismatch_proves_gone(true, Some(0), Some(7002)));
        assert_eq!(
            linux_gone_with(
                &recorded,
                || Ok(view.clone()),
                || Ok(true),
                |_| Ok(obs(recorded.start_micros, false, Some(7002))),
                false,
            )
            .unwrap(),
            cfg!(target_pointer_width = "64")
        );

        // Exact matching incarnation is NOT gone, including when only the thread-group
        // leader called `pthread_exit` (`linux_thread_group_exited = false`).
        for allow_thread_group_exited in [false, true] {
            assert!(
                !linux_gone_with(
                    &recorded,
                    || Ok(view.clone()),
                    || Ok(true),
                    |_| Ok(obs(recorded.start_micros, false, Some(7001))),
                    allow_thread_group_exited,
                )
                .unwrap()
            );
        }

        // Confirmed whole-process exit (`linux_thread_group_exited = true`) proves
        // `provider_gone` (`allow_thread_group_exited = true`) but not `incarnation_gone`.
        assert!(
            linux_gone_with(
                &recorded,
                || Ok(view.clone()),
                || Ok(true),
                |_| Ok(obs(recorded.start_micros, true, Some(7001))),
                true,
            )
            .unwrap()
        );
        assert!(
            !linux_gone_with(
                &recorded,
                || Ok(view.clone()),
                || Ok(true),
                |_| Ok(obs(recorded.start_micros, true, Some(7001))),
                false,
            )
            .unwrap()
        );

        // Injected observation failure: reaped during observation -> gone; live unreadable -> error.
        let mut existence = [Ok(true), Ok(false)].into_iter();
        assert!(
            linux_gone_with(
                &recorded,
                || Ok(view.clone()),
                || existence.next().unwrap(),
                |_| Err(unavailable()),
                false,
            )
            .unwrap()
        );
        assert!(
            linux_gone_with(
                &recorded,
                || Ok(view.clone()),
                || Ok(true),
                |_| Err(unavailable()),
                false,
            )
            .is_err()
        );
    }

    /// HACK-2579 (macOS): a provider killed while its parent is still alive stays a
    /// zombie until reaped. `kill 0` still succeeds on it, but it is gone; a live
    /// process is not, and neither is anything once reaped and its pid unused.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn provider_gone_sees_a_killed_unreaped_child_as_gone() {
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        let recorded = super::super::observe(pid).unwrap();
        assert!(
            !provider_gone(&recorded).unwrap(),
            "a live child is not gone"
        );
        // SAFETY: signalling our own child process.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !zombie(pid) {
            assert!(std::time::Instant::now() < deadline, "no zombie appeared");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(alive(pid).unwrap(), "kill 0 still answers for a zombie");
        assert!(provider_gone(&recorded).unwrap(), "a zombie is gone");
        child.wait().unwrap();
        assert!(provider_gone(&recorded).unwrap(), "a reaped child is gone");
        // Another incarnation under the recorded pid (a different birth) is gone too.
        let mut other = recorded.clone();
        other.start_micros += 1;
        let live = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let mut reused = super::super::observe(live.id() as i32).unwrap();
        reused.start_micros = other.start_micros;
        assert!(provider_gone(&reused).unwrap(), "a different birth is gone");
        let mut live = live;
        let _ = live.kill();
        let _ = live.wait();
    }
    #[test]
    fn replacement_birth_is_absent_but_unreadable_identity_is_not() {
        let recorded = ProcessIdentity {
            linux_boot_id: None,
            linux_pid_ns_ino: None,
            linux_pidfs_ino: None,
            pid: 123,
            start_micros: 10,
            uid: 1,
            executable: "/unused/publisher".into(),
        };
        assert!(
            gone_with(
                &recorded,
                || Ok(false),
                || panic!("absent PID needs no identity")
            )
            .unwrap()
        );
        assert!(gone_with(&recorded, || Ok(true), || Ok((11, 2))).unwrap());
        assert!(
            gone_with(
                &recorded,
                || Err(CandidateError::new(
                    "process_identity_unavailable",
                    "permission"
                )),
                || Ok((11, 2))
            )
            .unwrap()
        );
        assert!(!gone_with(&recorded, || Ok(true), || Ok((10, 1))).unwrap());
        assert!(
            gone_with(
                &recorded,
                || Ok(true),
                || Err(CandidateError::new(
                    "process_identity_unavailable",
                    "unreadable"
                ))
            )
            .is_err()
        );
    }
}
