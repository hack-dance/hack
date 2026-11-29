//! HACK-2775: the frontend watch a native authored owner registers once Ready.
//! Real processes, no guest or VM: a helper frontend starts the owner in its
//! own process group, as the CLI does, and exits when the test closes its stdin.
use super::*;
use std::{
    fs,
    io::Read,
    os::{
        fd::AsFd,
        unix::{fs::DirBuilderExt, net::UnixListener, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
const PROBE: &str = "provider::graph::foreground::frontend_watch_tests::frontend_watch_probe";

struct Root(PathBuf);
impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Publish one marker whole, so a poll never reads it half written.
fn mark(root: &Path, name: &str, value: &str) {
    let partial = root.join(format!("{name}.partial"));
    fs::write(&partial, value).unwrap();
    fs::rename(partial, root.join(name)).unwrap();
}
fn await_mark(root: &Path, name: &str, deadline: Instant) -> String {
    loop {
        if let Ok(value) = fs::read_to_string(root.join(name)) {
            return value;
        }
        assert!(Instant::now() < deadline, "no {name} marker");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn exercise(case: &str) -> String {
    let root = fs::canonicalize("/tmp")
        .unwrap()
        .join(format!("frontend-watch-{}-{case}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    let _cleanup = Root(root.clone());
    let mut frontend = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", PROBE, "--nocapture"])
        .env("HACK_FRONTEND_WATCH_ROLE", "frontend")
        .env("HACK_FRONTEND_WATCH_CASE", case)
        .env("HACK_FRONTEND_WATCH_ROOT", &root)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let armed = await_mark(&root, "armed", deadline);
    assert_eq!(armed, "frontend-present", "{case}");
    // The frontend goes, as a killed `hack up` or a closed terminal takes it.
    drop(frontend.stdin.take());
    assert!(frontend.wait().unwrap().success());
    await_mark(&root, "result", deadline)
}

#[test]
fn a_ready_owner_wakes_when_its_frontend_exits_and_reports_it_lost() {
    assert_eq!(exercise("watch"), "woke lost");
}
#[test]
fn a_frontend_lost_before_the_watch_is_reported_lost_at_once() {
    assert_eq!(exercise("late"), "pending lost");
}

#[test]
fn frontend_watch_probe() {
    let Ok(role) = std::env::var("HACK_FRONTEND_WATCH_ROLE") else {
        return;
    };
    let root = PathBuf::from(std::env::var_os("HACK_FRONTEND_WATCH_ROOT").unwrap());
    let case = std::env::var("HACK_FRONTEND_WATCH_CASE").unwrap();
    if role == "frontend" {
        // This helper exits before its owner; the owner's own deadline bounds it.
        #[allow(
            clippy::zombie_processes,
            reason = "frontend exits first; bounded owner is reparented"
        )]
        let _owner = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", PROBE, "--nocapture"])
            .env("HACK_FRONTEND_WATCH_ROLE", "owner")
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        std::io::stdin().read_to_end(&mut Vec::new()).unwrap();
        return;
    }
    // SAFETY: read-only observation of this process's original supervisor.
    let started = unsafe { libc::getppid() };
    let listener = UnixListener::bind(root.join("owner.sock")).unwrap();
    let events = signals::Events::new_descriptor(listener.as_fd()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    if case == "late" {
        mark(&root, "armed", "frontend-present");
        // SAFETY: read-only observation, polled until the frontend is gone.
        while unsafe { libc::getppid() } == started {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        events.watch_started_frontend(started).unwrap();
        let state = if events.pending() {
            "pending"
        } else {
            "missed"
        };
        let lost = if signals::frontend_lost() {
            "lost"
        } else {
            "present"
        };
        mark(&root, "result", &format!("{state} {lost}"));
        return;
    }
    events.watch_started_frontend(started).unwrap();
    // A present frontend is neither pending nor lost; the wait just times out.
    let idle = events.wait_until(Some(Instant::now() + Duration::from_millis(200)));
    let present = matches!(idle, Ok(signals::Wake::Timeout))
        && !events.pending()
        && !signals::frontend_lost();
    mark(
        &root,
        "armed",
        if present {
            "frontend-present"
        } else {
            "frontend-missing"
        },
    );
    let wake = events.wait_until(Some(deadline));
    let state = match wake {
        Ok(signals::Wake::Signal | signals::Wake::FrontendExit) => "woke",
        _ => "timeout",
    };
    let lost = if signals::frontend_lost() {
        "lost"
    } else {
        "present"
    };
    mark(&root, "result", &format!("{state} {lost}"));
}
