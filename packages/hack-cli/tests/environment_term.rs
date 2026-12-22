mod common;
#[path = "common/pty.rs"]
mod pty;
use common::Fixture;
use pty::Pty;
use std::{fs, process::Stdio};

fn project() -> Fixture {
    let f = Fixture::new();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "services: {web: {image: web}}\n",
    )
    .unwrap();
    f.script("hack-cli-compat", "echo replay > replay;exit 81");
    f.script("op", "echo fetched > fetched;exit 82");
    f
}

#[test]
fn interruptions_and_a_late_change_never_replay_a_hidden_answer() {
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT, 0] {
        let f = project();
        let layer = f.path.join(".hack/hack.env.default.yaml");
        let mut term = Pty::spawn(f.cmd().args(["env", "add", "ENTRY", "--secret"]));
        term.until(|p| p.sent("Value for secret \"ENTRY\":"));
        term.send(b"private-sample");
        if signal == 0 {
            fs::write(&layer, "unrelated change\n").unwrap();
            term.send(b"\r");
            term.expect_exit(1);
            assert_eq!(fs::read(&layer).unwrap(), b"unrelated change\n");
        } else {
            // SAFETY: unreaped fixture child blocked in its prompt.
            assert_eq!(unsafe { libc::kill(term.child.id() as i32, signal) }, 0);
            term.expect_exit(128 + signal);
            assert!(!layer.exists());
        }
        assert!(!term.sent("private-sample"));
        for name in [".hack.secret.key", ".gitignore", "replay"] {
            assert!(!f.path.join(name).exists());
        }
    }
}

#[test]
fn custom_scope_validates_keys_and_a_noninteractive_unset_never_waits() {
    let f = project();
    let mut term = Pty::spawn(f.cmd().args(["env", "add", "--local", "--env", "qa"]));
    term.until(|p| p.sent("Value kind:"));
    term.send(b"\r");
    term.until(|p| p.sent("Target scope:"));
    term.send(b"\x1b[A\r");
    term.until(|p| p.sent("Custom scope name:"));
    term.send(b"worker\r");
    term.until(|p| p.sent("Env key:"));
    term.send(b"bad\r");
    term.until(|p| p.sent("Invalid env key"));
    term.send(b"MODE\r");
    term.until(|p| p.sent("Value:"));
    term.send(b"\r");
    term.until(|p| p.sent("Required"));
    term.send("caféz\u{7f}\r".as_bytes());
    term.expect_exit(0);
    let layer = f.path.join(".hack/hack.env.qa.local.yaml");
    let text = fs::read_to_string(&layer).unwrap();
    assert!(text.contains("worker:") && text.contains("café") && !text.contains("caféz"));
    let mut unset = Pty::spawn(f.cmd().args([
        "--no-interactive",
        "env",
        "unset",
        "worker.MODE",
        "--local",
        "--env",
        "qa",
    ]));
    unset.expect_exit(0);
    assert!(!unset.sent("Unset \"MODE\"") && !fs::read_to_string(layer).unwrap().contains("café"));
    assert!(!f.path.join("replay").exists());
}

#[test]
fn a_terminal_reveal_skips_providers_and_refuses_a_pipe_or_explicit_opt_out() {
    let f = project();
    assert!(
        f.cmd()
            .args(["env", "add", "MODE", "fixture"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        f.cmd()
            .args(["env", "set", "SOURCE", "op://safe/item/field", "--ref"])
            .output()
            .unwrap()
            .status
            .success()
    );
    let mut term = Pty::spawn(f.cmd().args(["env", "list", "--show-values"]));
    term.expect_exit(0);
    assert!(term.sent("\tfixture") && term.sent("\t<external:op>"));
    assert!(!term.sent("op://safe"));
    let mut denied =
        Pty::spawn(
            f.cmd()
                .env("HACK_NO_INTERACTIVE", "1")
                .args(["env", "list", "--show-secrets"]),
        );
    denied.expect_exit(1);
    assert!(!denied.sent("\tfixture"));
    let output = f
        .cmd()
        .args(["env", "list", "--show-values", "--json"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let error: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(error["error"]["code"], "E_USAGE");
    assert!(!f.path.join("fetched").exists() && !f.path.join("replay").exists());
}
