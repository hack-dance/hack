mod common;
#[path = "common/pty.rs"]
mod pty;
use common::Fixture;
use pty::Pty;
use std::process::Stdio;

fn fixture() -> Fixture {
    let f = Fixture::new();
    for name in ["hack-cli-compat", "secret-tool", "security"] {
        f.script(name, "echo replay >> replay;exit 81");
    }
    f
}

#[test]
fn batch_confirmation_and_disabled_backend_never_accept_input_or_replay() {
    let f = fixture();
    for (args, expected) in [
        (vec!["get"], "a secret name is required"),
        (vec!["set", "entry"], "E_INTERACTIVE_REQUIRED"),
        (vec!["delete", "entry"], "Pass --yes"),
        (
            vec!["delete", "entry", "--yes"],
            "Keychain access is disabled",
        ),
        (vec!["get", "entry"], "Keychain access is disabled"),
    ] {
        let out = f
            .cmd()
            .arg("secrets")
            .args(args)
            .env("HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK", " YeS ")
            .stdin(Stdio::piped())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        let err = String::from_utf8(out.stderr).unwrap();
        assert!(err.contains(expected) && err.lines().count() == 1);
    }
    let out = f
        .cmd()
        .env("HACK_AUTOSTART_LOGIN", "1")
        .args(["secrets", "get", "entry"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("E_ENV_KEY_MISSING")
    );
    assert!(!f.path.join("replay").exists());
}

#[test]
fn debug_diagnostics_do_not_transfer_or_try_a_provider() {
    let f = fixture();
    for (args, expected) in [
        (vec!["get"], "E_INTERACTIVE_REQUIRED"),
        (vec!["set", "entry"], "E_INTERACTIVE_REQUIRED"),
        (vec!["delete", "entry"], "Pass --yes"),
        (vec!["get", "entry"], "Keychain access is disabled"),
        (vec!["retire-store"], "No encrypted file secret store"),
    ] {
        let out = f
            .cmd()
            .args(["--no-interactive", "secrets"])
            .args(&args)
            .env("HACK_DEBUG", "yes")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(out.stdout.is_empty());
        let err = String::from_utf8(out.stderr).unwrap();
        assert!(
            err.lines().next().unwrap().contains(expected),
            "{args:?} {err}"
        );
        assert_eq!(err.contains("DEBUG:"), args[0] != "retire-store");
        assert!(!err.contains(f.path.to_str().unwrap()));
    }
    assert!(!f.path.join("replay").exists());
}

#[test]
fn debug_mode_keeps_hidden_input_private_on_backend_failure() {
    let f = fixture();
    let mut term = Pty::spawn(
        f.cmd()
            .env("HACK_DEBUG", "1")
            .args(["secrets", "set", "entry"]),
    );
    term.until(|p| p.sent("Value for"));
    term.send(b"hidden-fixture\r");
    term.expect_exit(1);
    assert!(term.sent("Keychain access is disabled") && term.sent("DEBUG:"));
    assert!(!term.sent("hidden-fixture"));
    assert!(!f.path.join("replay").exists());
}

#[test]
fn secret_value_is_hidden_and_cancellation_restores_the_foreground_terminal() {
    let f = fixture();
    for sig in [0, libc::SIGTERM, libc::SIGHUP, libc::SIGINT, libc::SIGQUIT] {
        let mut term = Pty::spawn(f.cmd().args(["secrets", "set", "--service", "sample"]));
        term.until(|p| p.sent("Secret name:"));
        term.send(b"entry\r");
        term.until(|p| p.sent("Value for \"entry\" (sample):"));
        term.send(b"hidden-fixture");
        if sig == 0 {
            term.send(b"\x03");
            term.expect_exit(1);
        } else {
            // SAFETY: the signal targets this test's unreaped, foreground child.
            assert_eq!(unsafe { libc::kill(term.child.id() as i32, sig) }, 0);
            term.expect_exit(128 + sig);
        }
        assert!(!term.sent("hidden-fixture") && !term.sent("Keychain access"));
    }
    let mut term = Pty::spawn(f.cmd().args(["secrets", "delete", "entry"]));
    term.until(|p| p.sent("Delete secret"));
    term.send(b"\r");
    term.expect_exit(0);
    assert!(!term.sent("Keychain access"));
    assert!(!f.path.join("replay").exists());
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "explicit Linux run with libsecret against a private, unresponsive session bus"]
fn an_unresponsive_keychain_has_a_deadline_and_unknown_write_outcome() {
    use std::{
        os::unix::net::UnixListener,
        time::{Duration, Instant},
    };
    let f = fixture();
    let socket = f.path.join("bus");
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    for op in ["get", "delete", "set"] {
        let mut cmd = f.cmd();
        cmd.env_remove("HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK")
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}", socket.display()),
            )
            .env("HACK_KEYCHAIN_TIMEOUT_MS", "1000")
            .args([
                "secrets",
                op,
                "fixture-account",
                "--service",
                "fixture-service",
            ]);
        if let Some(ld) = std::env::var_os("HACK_TEST_LIBSECRET_DIR") {
            cmd.env("LD_LIBRARY_PATH", ld);
        }
        let mut term = if op == "set" {
            let mut p = Pty::spawn(&mut cmd);
            p.until(|p| p.sent("Value for"));
            p.send(b"hidden-fixture\r");
            p
        } else {
            if op == "delete" {
                cmd.arg("--yes");
            }
            Pty::spawn(&mut cmd)
        };
        let start = Instant::now();
        term.expect_exit(1);
        assert!(start.elapsed() < Duration::from_secs(5));
        assert!(listener.accept().is_ok());
        assert!(term.sent(&format!("did not answer a {op} request")));
        assert!(!term.sent("hidden-fixture"));
        if op != "get" {
            assert!(term.sent("may or may not have been applied"));
        }
        if op == "get" {
            assert!(!term.sent("fixture-service") && !term.sent("fixture-account"));
        }
    }
    assert!(!f.path.join("replay").exists());
}
