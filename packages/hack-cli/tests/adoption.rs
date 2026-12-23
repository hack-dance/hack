//! A standalone binary, a real controlling terminal and a private checkout.
//! Docker is a strict script: any request outside the saved IDs fails.
mod common;
#[path = "common/pty.rs"]
mod pty;
#[path = "common/retained.rs"]
mod retained;
use common::Fixture;
use pty::Pty;
use retained::{adopted, command};
use std::fs;

#[test]
fn interrupted_publication_does_not_select_an_enclosing_checkout() {
    let f = Fixture::new();
    fs::write(f.path.join(".hack/docker-compose.yml"), "services: {}").unwrap();
    let root = f.path.join("child");
    fs::create_dir_all(root.join(".hack")).unwrap();
    retained::adopt_at(&f, &root);
    fs::rename(root.join(".hack/hack.project.json"), root.join("aside")).unwrap();
    f.script("docker", "touch \"$HOME/probed\"; exit 61");
    for op in ["exec", "run"] {
        let out = command(&f)
            .current_dir(&root)
            .env("HOME", &root)
            .args([op, "--detach", "--json", "api", "--", "true"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&out.stdout).contains("--detach is not supported yet"));
    }
    assert!(!root.join("probed").exists());
    assert!(!f.path.join("probed").exists());
    assert!(!root.join(".hack/hack.project.json").exists());
}

#[test]
fn named_retained_service_keeps_its_own_checkout() {
    let f = adopted();
    let state = retained::register(&f);
    let dir = f.path.join(".hack");
    let receipt = dir.join(".internal/legacy-compose-adoption-v1/receipt.json");
    let dev = f.path.join(".dev");
    fs::create_dir(&dev).unwrap();
    fs::write(dev.join("docker-compose.yml"), "services: {}").unwrap();
    let named = || {
        let mut c = command(&f);
        c.env("HACK_HOME", &state);
        c
    };
    let ps = named()
        .args(["ps", "--project", "demo", "--json"])
        .output()
        .unwrap();
    assert!(ps.status.success());
    let saved = fs::read(&receipt).unwrap();
    f.script("docker", "touch \"$HOME/probed\"; exit 61");
    for (name, code) in [
        ("demo", "E_NATIVE_PROJECT_CONFLICT"),
        ("another", "E_PROJECT_NOT_FOUND"),
    ] {
        for op in ["exec", "run"] {
            let out = named()
                .args([
                    op,
                    "--project",
                    name,
                    "--detach",
                    "--json",
                    "api",
                    "--",
                    "true",
                ])
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(1));
            assert!(String::from_utf8_lossy(&out.stdout).contains(code));
        }
    }
    fs::remove_file(dev.join("docker-compose.yml")).unwrap();
    fs::rename(dir.join("hack.project.json"), f.path.join("aside")).unwrap();
    let out = named()
        .args(["pull", "--project", "demo", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stdout).contains("E_NATIVE_PROJECT_UNSUPPORTED"));
    assert_eq!(fs::read(&receipt).unwrap(), saved);
    assert!(!receipt.with_file_name("mutation.lock").exists());
    assert!(!f.path.join("probed").exists());
}

#[test]
fn retained_exec_keeps_the_tty_for_one_call_and_restores_it_after_interrupt() {
    let f = adopted();
    let mut input = Pty::spawn(command(&f).args(["exec", "api", "input"]));
    input.until(|p| p.sent("READY"));
    input.send(b"literal $value\n");
    input.expect_exit(7);
    assert!(input.sent("confirmed"));
    let mut cancel = Pty::spawn(command(&f).args(["exec", "api", "interrupt"]));
    cancel.until(|p| p.sent("READY"));
    cancel.send(b"\x03");
    cancel.expect_exit(130);
    assert_eq!(
        fs::read_to_string(f.path.join("calls")).unwrap(),
        "input\ninterrupt\n"
    );
    assert!(
        !f.path
            .join(".hack/.internal/legacy-compose-adoption-v1/mutation.lock")
            .exists()
    );
}

#[test]
fn console_stdin_without_a_controlling_group_preserves_modes_and_exit() {
    let f = adopted();
    let mut input = Pty::session(command(&f).args(["exec", "api", "input"]), None, false);
    input.until(|p| p.sent("READY"));
    input.send(b"literal $value\n");
    input.expect_exit(7);
    assert!(input.sent("confirmed"));
    let mut interrupt = Pty::session(command(&f).args(["exec", "api", "interrupt"]), None, false);
    interrupt.until(|p| p.sent("READY"));
    // A detached PTY has no foreground group to receive a keyboard signal.
    // SAFETY: this process owns the wrapper and has not reaped it.
    assert_eq!(
        unsafe { libc::kill(interrupt.child.id() as i32, libc::SIGTERM) },
        0
    );
    interrupt.expect_exit(143);
    assert_eq!(
        fs::read_to_string(f.path.join("calls")).unwrap(),
        "input\ninterrupt\n"
    );
}
