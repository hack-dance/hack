//! Exercise the same controlling-terminal probe as the compatibility CLI.
//! No terminal or other process belonging to the test runner is targeted.
mod common;
#[path = "common/pty.rs"]
mod pty;
use common::Fixture;
use serde_json::{Value, json};
use std::{
    path::Path,
    process::{Command, Stdio},
};

fn probe(signal: &str, behavior: &str, mode: &str, code: i64) {
    let f = Fixture::new();
    f.script("hack-cli-compat", "exit 72");
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/tty-cancellation.py");
    let out = Command::new("python3")
        .arg("-I")
        .arg(script)
        .arg("probe")
        .arg(&f.binary)
        .args(["", signal, behavior, mode])
        .current_dir(&f.path)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &f.path)
        .env("TMPDIR", &f.path)
        .env("HACK_DAEMON_AUTOSTART_DISABLE", "1")
        .env("HACK_HOST_PROBES_DISABLE", "1")
        .env("HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK", "1")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "{signal} {behavior} {mode}: {out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["exit"], code, "{doc}");
    assert_eq!(doc["echoRestored"], behavior != "keep-mode", "{doc}");
    assert_eq!(doc["foregroundRestored"], true, "{doc}");
    if behavior == "bad-format" {
        assert_eq!(doc["unexpected"], false);
        assert_eq!(doc["recorded"], false);
        assert_eq!(doc["diagnostic"], true, "{doc}");
        return;
    }
    if matches!(behavior, "modes" | "keep-mode") {
        assert_ne!(doc["originalEcho"], doc["changed"]["echo"]);
        if matches!(mode, "resume" | "suspended-loss") {
            assert_eq!(
                doc["stopped"],
                json!({"foregroundRestored": true, "echoRestored": true})
            );
        }
        if mode == "other-job" {
            assert_eq!(
                doc["stopped"],
                json!({"foregroundRestored":false, "echoRestored":false, "otherForeground":true})
            );
            assert_eq!(doc["resumed"]["foreground"], true, "{doc}");
            assert_eq!(doc["resumed"]["echo"], doc["originalEcho"]);
        }
        if mode == "resume" {
            assert_eq!(doc["resumed"]["foreground"], true, "{doc}");
            assert_eq!(doc["resumed"]["echo"], doc["changed"]["echo"]);
        }
    }
    if behavior != "modes" && mode == "resume" {
        assert_eq!(doc["stopped"], json!({"foregroundRestored":true}));
    }
    assert_eq!(doc["siblingAlive"], true, "{doc}");
    for key in ["childAlive", "grandchildAlive"] {
        assert_eq!(doc[key], false, "{doc}");
    }
    let row = &doc["record"];
    if matches!(mode, "wrapper-loss" | "suspended-loss") {
        // The dead wrapper may never have persisted a start. The helper
        // has no receipt access and cannot claim a clean finish.
        assert!(row.is_null() || row["status"] == "running", "{doc}");
        return;
    }
    let expected = match (mode, behavior) {
        ("leader-loss", _) => "interrupted",
        ("timeout", _) => "timed_out",
        (_, "normal" | "keep-mode") => "exited",
        _ => "cancelled",
    };
    assert_eq!(row["status"], expected, "{doc}");
    assert_eq!(row["exitCode"], code);
    for key in [
        "ownsProcessGroup",
        "childMatches",
        "groupDifferentFromChild",
    ] {
        assert_eq!(row[key], true, "{doc}");
    }
    let tty = &doc["tty"];
    assert_eq!(tty["foreground"], true);
    assert_eq!(tty["stdin"], behavior != "pipe");
    assert_eq!(tty["devTty"], true);
    if behavior == "normal" {
        assert!(row["maxRssBytes"].as_u64().is_some_and(|n| n > 0));
        assert!(row["cpuTimeMs"].as_f64().is_some_and(|n| n > 0.));
    }
    if matches!(behavior, "normal" | "io" | "pipe") {
        assert_eq!(doc["input"], "hello tty\n");
        assert_eq!(doc["stdout"], "child stdout\n");
        assert_eq!(doc["stderr"], "child stderr\n");
        assert_eq!(tty["stdout"], false);
        assert_eq!(tty["stderr"], false);
    }
    if behavior == "pipe" {
        assert_eq!(doc["pipeInput"], "piped data\n");
    }
}

#[test]
fn terminal_job_is_cancelled_by_the_wrapper_or_by_the_foreground_keyboard() {
    for (signal, code) in [("SIGTERM", 143), ("SIGINT", 130)] {
        probe(signal, "exit", "wrapper", code);
    }
    probe("SIGTERM", "ignore", "wrapper", 143);
    probe("SIGINT", "exit", "foreground", 130);
    probe("SIGINT", "exit", "paused", 130);
}

#[test]
fn terminal_job_keeps_each_stream_and_the_controlling_device() {
    probe("SIGTERM", "normal", "wrapper", 7);
    probe("SIGTERM", "io", "wrapper", 143);
    probe("SIGTERM", "pipe", "wrapper", 143);
}

#[test]
fn terminal_job_returns_foreground_to_the_shell_on_suspend_and_final_exit() {
    probe("SIGINT", "exit", "resume", 130);
}

#[test]
fn the_private_group_helper_requires_a_prepared_socket() {
    let f = Fixture::new();
    f.script("hack-cli-compat", "exit 72");
    let out = f
        .cmd()
        .arg("--internal-host-group")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty() && out.stderr.is_empty());
}

#[test]
fn terminal_modes_survive_suspend_and_are_restored_only_on_cancellation() {
    probe("SIGINT", "modes", "resume", 130);
    probe("SIGINT", "modes", "other-job", 130);
    probe("SIGTERM", "modes", "wrapper", 143);
    probe("SIGTERM", "keep-mode", "wrapper", 7);
}

#[test]
fn wrapper_loss_returns_the_device_and_stops_the_private_group() {
    probe("SIGKILL", "modes", "wrapper-loss", -9);
    probe("SIGKILL", "modes", "suspended-loss", -9);
}

#[test]
fn losing_the_leader_is_an_interruption_and_never_a_second_launch() {
    probe("SIGKILL", "modes", "leader-loss", 1);
}

#[test]
fn timeout_with_piped_input_and_spawn_failure_both_release_the_device() {
    probe("SIGTERM", "pipe", "timeout", 124);
    probe("SIGTERM", "bad-format", "wrapper", 1);
}

#[test]
fn escalation_still_reaps_a_program_that_detached_from_the_terminal_group() {
    probe("SIGTERM", "escape", "wrapper", 143);
}

#[test]
fn inherited_console_preserves_the_streams_and_records_the_private_group() {
    for controlling in [false, true] {
        let f = Fixture::new();
        let home = f.path.join("state");
        std::fs::write(f.path.join(".hack/docker-compose.yml"), "services: {}\n").unwrap();
        f.script("hack-cli-compat", "exit 72");
        f.script(
            "read-once",
            r#"
            test -t 0 && test -t 1 && test -t 2
            echo $$ >> starts
            if test "$1" = detached;then stty -echo;fi
            echo READY
            IFS= read -r value
            test "$value" = 'one $word'
            echo confirmed
            exit 13
        "#,
        );
        let mut cmd = f.cmd();
        cmd.env("HACK_HOME", &home).args([
            "host",
            "exec",
            "--",
            "read-once",
            if controlling { "attached" } else { "detached" },
        ]);
        let mut input = if controlling {
            pty::Pty::spawn(&mut cmd)
        } else {
            pty::Pty::session(&mut cmd, None, false)
        };
        input.until(|p| p.sent("READY"));
        input.send(b"one $word\n");
        input.expect_exit(13);
        assert!(input.sent("confirmed"));
        let started = std::fs::read_to_string(f.path.join("starts"))
            .unwrap()
            .trim()
            .parse::<u32>()
            .unwrap();
        let receipts = std::fs::read_dir(home.join("host-commands"))
            .unwrap()
            .map(|f| f.unwrap().path())
            .filter(|p| p.extension().is_some_and(|s| s == "json"))
            .collect::<Vec<_>>();
        assert_eq!(receipts.len(), 1);
        let r: Value = serde_json::from_slice(&std::fs::read(&receipts[0]).unwrap()).unwrap();
        assert_eq!(r["child"]["pid"], started);
        assert_eq!(r["exitCode"], 13);
        assert_eq!(r["ownsProcessGroup"], true);
        if !controlling {
            assert_eq!(r["processGroupId"], started)
        }
    }
}
