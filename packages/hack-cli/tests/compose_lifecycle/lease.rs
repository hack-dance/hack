//! A real Rust entrypoint with the same shared lock as the compiled manager.
//! The launcher tests separately cover manager validation and exec.
use super::*;
use std::fs::{File, OpenOptions, TryLockError};
use std::os::unix::{fs::OpenOptionsExt, io::AsRawFd, process::CommandExt};

const KEY: &str = "HACK_CANDIDATE_LEASE_FD";

fn installed() -> (Fixture, File, File) {
    let mut f = change_fixture();
    let root = f.path.join(".hack-next");
    let bundle = root.join("versions/5.0.0-next.39/bundle");
    fs::create_dir_all(root.join("bin")).unwrap();
    fs::create_dir_all(&bundle).unwrap();
    fs::write(root.join("bin/hack-next"), b"").unwrap();
    let cli = bundle.join("hack-cli");
    fs::rename(&f.binary, &cli).unwrap();
    f.binary = cli;
    let path = root.join(".manager.lock");
    let lease = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .unwrap();
    lease.lock_shared().unwrap();
    let probe = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    (f, lease, probe)
}

fn launch(cmd: &mut Command, lease: File) -> pty::Pty {
    let fd = lease.as_raw_fd();
    cmd.env(KEY, fd.to_string())
        .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next");
    // SAFETY: the file stays open through spawn. Only change the child's
    // descriptor flags, using async-signal-safe fcntl.
    unsafe {
        cmd.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let tty = pty::Pty::spawn(cmd);
    drop(lease);
    tty
}

#[test]
fn installed_attachment_keeps_lease_out_of_children_and_forwards_once() {
    let (f, lease, probe) = installed();
    f.script(
        "docker",
        &START_CLIENT.replace(
            "test -f .internal/compose.env.override.yml.lock || exit 82",
            r#"
        test -z "${HACK_CANDIDATE_LEASE_FD-}" || exit 82
        # Darwin reports /dev/fd on a different device from the underlying
        # file. Compare two descriptor paths so -ef checks the same device.
        for fd in /dev/fd/*; do
            test "$fd" != /dev/fd/0 || continue
            if test "$fd" -ef /dev/fd/0; then exit 83; fi
        done < "$HOME/.hack-next/.manager.lock"
        trap 'echo signal >> "$HOME/interrupts"' INT
        echo "waiting for interrupt"
        while test ! -f "$HOME/interrupts"; do sleep .05; done
        sleep .25
        exit 0"#,
        ),
    );
    let mut tty = launch(&mut attached(&f), lease);
    tty.until(|t| t.sent("waiting for interrupt"));
    assert!(matches!(probe.try_lock(), Err(TryLockError::WouldBlock)));
    tty.send(b"\x03");
    tty.expect_exit(130);
    probe.try_lock().unwrap();
    assert_eq!(
        fs::read_to_string(f.path.join("interrupts")).unwrap(),
        "signal\n"
    );
    assert_eq!(trace(&f).matches(" up --no-deps web").count(), 1);
}

#[test]
fn installed_compatibility_transfer_keeps_the_same_lock() {
    let (f, lease, probe) = installed();
    f.script(
        ".hack-next/versions/5.0.0-next.39/bundle/hack-cli-compat",
        r#"
        test "/dev/fd/$HACK_CANDIDATE_LEASE_FD" -ef /dev/fd/0 < "$HOME/.hack-next/.manager.lock"
        test "$#" -eq 2 && test "$1" = logs && test "$2" = --timestamps || exit 81
        echo "compat ready"
        read -r line
        exit 17"#,
    );
    // The Rust parser handles unknown commands itself. Use a supported
    // selection that delegates before any log stream is opened.
    let mut tty = launch(f.cmd().args(["logs", "--timestamps"]), lease);
    tty.until(|t| t.sent("compat ready"));
    assert!(matches!(probe.try_lock(), Err(TryLockError::WouldBlock)));
    tty.send(b"done\n");
    tty.expect_exit(17);
    probe.try_lock().unwrap();
}

#[test]
fn unrelated_descriptor_prevents_dispatch() {
    let (f, _lease, _probe) = installed();
    let wrong = File::open(f.path.join(".hack/hack.config.json")).unwrap();
    let mut tty = launch(&mut attached(&f), wrong);
    tty.expect_exit(1);
    assert!(tty.sent("Could not retain the candidate launch lock"));
    assert!(!f.path.join("trace").exists());
}
