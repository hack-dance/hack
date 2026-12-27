//! Re-exec only this unit test on a controlling PTY. The synthetic owner is
//! a sibling executable in a private home, never a developer runtime or VM.
use super::*;
use crate::pty::Pty;
use std::{env, os::unix::fs::PermissionsExt, process::Command};

const CHILD: &str = "HACK_CLI_TEST_PTY_EXEC";

const RUNTIME: &str = r#"#!/bin/sh
set -eu
test "$1" = --candidate-root && test "$2" = "$(cat "$HOME/root")/runtime" && test "$3" = graph || exit 96
test "$(pwd -P)" = "$(cat "$HOME/root")/work"
test -z "${HACK_CLI_TEST_PTY_EXEC:-}${HACK_NATIVE_HOME:-}${HACK_RUNTIME_BACKEND:-}" || exit 92
printf '%s\n' "$4" >> "$HOME/calls"
mode=$(cat "$HOME/mode")
if test "$4" = interactive-sessions; then
  test "$5" = --session && test "$6" = "$(cat "$HOME/id")" && test "$7" = --run-id || exit 96
  test "$8" = "$(cat "$HOME/run")" && test "$9" = --service && test "${10}" = web || exit 96
  test "${11}" = --json && test "$#" = 11 || exit 96
  if test -f "$HOME/settle"; then
    : > "$HOME/checking"
    n=0
    while test ! -f "$HOME/checked"; do
      n=$((n + 1))
      test "$n" -lt 250
      sleep 0.01
    done
  fi
  test "$(stty -g </dev/tty)" = "$(cat "$HOME/stty")"
  : > "$HOME/verified"
  case "$mode" in
    retained|abrupt) printf '{"version":1,"reconciled":null,"sessions":[{"session":"%s","run":"%s","service":"web","has_exec":true}]}\n' "$6" "$8" ;;
    wrong) printf '{"version":1,"reconciled":null,"sessions":[{"session":"%s","run":"%s","service":"different","has_exec":true}]}\n' "$6" "$8" ;;
    *) printf '{"version":1,"reconciled":null,"sessions":[]}\n' ;;
  esac
  exit 0
fi
test "$4" = exec-interactive && test "$5" = --session-id || exit 96
test "$7" = --run-id && test "$9" = --service && test "${10}" = web || exit 96
test "${11}" = --expect-owner && test "${12}" = "$(cat "$HOME/owner")" || exit 96
test "${13}" = --expect-plan && test "${14}" = "$(cat "$HOME/plan")" || exit 96
test "${15}" = --expect-namespace && test "${16}" = "$(cat "$HOME/namespace")" || exit 96
test "${17}" = --native && test "${18}" = --workdir && test "${19}" = "/a b" || exit 96
test "${20}" = -- && test "${21}" = tool && test "${22}" = "" && test "${23}" = --json && test "$#" = 23 || exit 96
id=$6
printf '%s' "$id" > "$HOME/id"
test -t 0 && test -t 1 || exit 96
if test "$mode" != paused; then test -t 2; fi
prefix=$(dd bs=1 count=4 <&3 2>/dev/null | od -A n -t x1 | tr -d ' ')
case "$mode" in
  managed|managed-refused|managed-cancel|managed-lost)
    test -z "${SOURCE:-}${DEST:-}${ALSO:-}${SIBLING:-}"
    expected=$(printf '{"version":1,"plan":"%s","run":"%s","lifetime_seconds":75,"services":{"web":{"ALSO":"003","COUNT":"1","DEST":"003","EMPTY":"","FLAG":"true"}}}' "${14}" "$8")
    test "$prefix" = "$(printf '%08x' "${#expected}")"
    test "$(dd bs=1 count="${#expected}" <&3 2>/dev/null)" = "$expected"
    printf "version: 1\nsecretsprovider: project_key\nvalues: {web: {SOURCE: changed}}\n" > .hack/hack.env.qa.local.yaml ;;
  *) test "$prefix" = 00000000 ;;
esac
stty -g > "$HOME/stty"
stty raw -echo
printf '%s\n' '{"outcome":"completed","version":1,"completion":{"exit_code":99}}'
case "$mode" in
 complete|managed)
    printf '{"version":1,"event":"lease-wait","hol' >&3
    printf 'der":"project-stop"}\n{"version":1,"event":"lease-wait","holder":"start"}\n' >&3
    printf 'ready-for-input'
    test "$(dd bs=1 count=1 2>/dev/null)" = y
    printf '{"outcome":"completed","version":1,"completion":{"exit_code":37,"session":"%s","retained":true}}\n' "$id" >&3
    exit 37 ;;
 refused|managed-refused)
    printf '{"outcome":"refused","version":1,"code":"provider_busy","holder":"project-stop","session":null}\n' >&3 ;;
 retained)
    printf '{"outcome":"refused","version":1,"code":"provider_busy","session":"%s"}\n' "$id" >&3 ;;
 wrong)
    printf '{"outcome":"completed","version":1,"completion":{"exit_code":0,"session":"00000000-0000-0000-0000-000000000000","retained":false}}\n' >&3 ;;
 success)
    printf '{"outcome":"completed","version":1,"completion":{"exit_code":0,"session":"%s","retained":false}}\n' "$id" >&3
    exit 19 ;;
 limit)
    printf '{"outcome":"refused","version":1,"code":"session_receipt_limit","session":null}' >&3 ;;
 bad)
    printf '{"outcome":"refused","version":1,"code":"provider_busy","session":null,"detail":"CONTROL-CANARY"}\n' >&3 ;;
 changed)
    mv "$HOME/hack-native" "$HOME/replaced"
    cp "$HOME/replaced" "$HOME/hack-native" ;;
 closed)
    exec 3>&-
    read -r unused ;;
 lost|managed-lost) exit 23 ;;
 oversize) dd if=/dev/zero bs=4097 count=1 >&3 2>/dev/null ;;
 abrupt) kill -KILL $$ ;;
 paused)
    printf '{"version":1,"event":"lease-wait","holder":"project-stop"}\n' >&3
    printf 'cancel-now'
    read -r unused ;;
 cancel|managed-cancel) trap '' TERM; printf 'cancel-now'; read -r unused ;;
 *) exit 95 ;;
esac
exit 0
"#;

fn prepare(store: &Store, mode: &str) {
    store.save();
    if mode.starts_with("managed") {
        super::delivery::prepare(store, None);
    }
    let path = store.home.join("hack-native");
    write(&path, RUNTIME.as_bytes());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    let d = &store.home;
    let receipt = &store.wire["record"]["receipt"];
    for (key, value) in [
        ("root", store.root.to_str().unwrap()),
        (
            "run",
            receipt["review"]["provenance"]["run"].as_str().unwrap(),
        ),
        ("owner", receipt["owner"].as_str().unwrap()),
        ("plan", receipt["review"]["review_id"].as_str().unwrap()),
        (
            "namespace",
            receipt["review"]["provenance"]["namespace"]
                .as_str()
                .unwrap(),
        ),
        ("mode", mode),
    ] {
        write(&d.join(key), value.as_bytes());
    }
}

// Darwin sets PENDIN on return to canonical mode. Like the native frontend
// fixture, let the next foreground read process it before comparing every
// setting. The read must be empty. Never mask a flag or flush input.
#[cfg(target_os = "macos")]
fn settle_pending(home: PathBuf) -> thread::JoinHandle<()> {
    use std::io::Read;
    write(&home.join("settle"), b"");
    thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !home.join("checking").exists() {
            assert!(Instant::now() < deadline, "no receipt query");
            thread::sleep(Duration::from_millis(5));
        }
        let mut tty = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
            .open("/dev/tty")
            .unwrap();
        assert!(matches!(tty.read(&mut [0; 1]), Err(e) if e.kind() == io::ErrorKind::WouldBlock));
        write(&home.join("checked"), b"");
    })
}

fn queries(mode: &str) -> bool {
    !matches!(
        mode,
        "complete" | "managed" | "managed-refused" | "success" | "limit" | "refused" | "changed"
    )
}

fn frontend(mode: &str) {
    let home = PathBuf::from(env::var_os("HOME").unwrap());
    #[cfg(target_os = "macos")]
    let check = queries(mode).then(|| settle_pending(home.clone()));
    let cmd = parse(&[
        "exec",
        "--workdir",
        "/a b",
        "web",
        "--",
        "tool",
        "",
        "--json",
    ]);
    // Exercise the full selector on the shipping platform. The portable
    // harness drives the same request past only the platform boundary.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    let result = crate::dispatch(&cmd, &home.join("hack"), crate::tui::Request::Public);
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    let result = {
        let project = Project::select(&cmd).unwrap();
        let mut candidate = Candidate::discover_installed(&home).unwrap();
        candidate.executable = home.join("hack-native");
        let saved = Selection::read(&project, &home, None, &candidate).unwrap();
        let binary = RuntimeFile::open(&candidate.executable).unwrap();
        command::ServiceCommand::parse(&cmd, true).unwrap().start(
            Session {
                candidate,
                project,
                saved,
                binary,
            },
            None,
        )
    };
    let result = result.expect("selected terminal exec").unwrap();
    #[cfg(target_os = "macos")]
    if let Some(check) = check {
        check.join().unwrap();
    }
    assert_eq!(home.join("verified").exists(), queries(mode), "{mode}");
    let expected = match mode {
        "complete" | "managed" => 37,
        "success" => 0,
        "lost" | "managed-lost" => 23,
        "cancel" | "managed-cancel" | "paused" => 130,
        _ => 1,
    };
    assert_eq!(result, ExitCode::from(expected));
}

#[test]
fn foreground_control_and_terminal_restore() {
    if let Ok(mode) = env::var(CHILD) {
        return frontend(&mode);
    }
    for scenario in [
        "nested",
        "complete",
        "managed",
        "managed-refused",
        "managed-cancel",
        "managed-lost",
        "success",
        "refused",
        "limit",
        "retained",
        "wrong",
        "oversize",
        "bad",
        "changed",
        "lost",
        "closed",
        "abrupt",
        "cancel",
        "paused",
    ] {
        let (mode, store, _primary) = if scenario == "nested" {
            let (store, primary) = super::delivery::nested();
            ("success", store, Some(primary))
        } else {
            (scenario, Store::new(), None)
        };
        prepare(&store, mode);
        let mut cmd = Command::new(env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "authored::tests::interactive::foreground_control_and_terminal_restore",
            "--nocapture",
            "--test-threads=1",
        ])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &store.home)
        .env("TMPDIR", &store.home)
        .env("HACK_NATIVE_HOME", &store.home)
        .env("HACK_RUNTIME_BACKEND", "native")
        .env(CHILD, mode)
        .current_dir(&store.project.root);
        // The terminal stays readable but a redirected diagnostic stream
        // is already full. Keep its idle peer alive until the CLI exits.
        let _reader;
        let mut tty = if mode == "paused" {
            use std::os::{fd::OwnedFd, unix::net::UnixStream};
            let (reader, mut writer) = UnixStream::pair().unwrap();
            _reader = reader;
            writer.set_nonblocking(true).unwrap();
            loop {
                match writer.write(&[0; 4096]) {
                    Ok(n) if n > 0 => (),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    other => panic!("could not fill diagnostic stream: {other:?}"),
                }
            }
            writer.set_nonblocking(false).unwrap();
            Pty::spawn_with_stderr(&mut cmd, Some(OwnedFd::from(writer).into()))
        } else {
            Pty::spawn(&mut cmd)
        };
        if matches!(mode, "complete" | "managed") {
            tty.until(|t| t.sent("ready-for-input"));
            tty.send(b"y");
        }
        if matches!(mode, "cancel" | "managed-cancel" | "paused") {
            tty.until(|t| t.sent("cancel-now"));
            // SAFETY: signal only this test's unreaped frontend, not its process group.
            assert_eq!(
                unsafe { libc::kill(tty.child.id() as i32, libc::SIGTERM) },
                0
            );
        }
        tty.expect_exit(0);
        let output = String::from_utf8_lossy(&tty.bytes);
        assert!(tty.sent(r#""exit_code":99"#), "{mode}: {output}");
        let calls = fs::read_to_string(store.home.join("calls")).unwrap();
        assert!(!tty.sent("CONTROL-CANARY"), "{mode}");
        if mode == "changed" {
            assert_eq!(calls, "exec-interactive\n");
            assert!(tty.sent("evidence unavailable for session"));
            continue;
        }
        if !queries(mode) {
            assert_eq!(calls, "exec-interactive\n");
            assert!(!tty.sent("session_cleanup_uncertain"));
        } else {
            assert_eq!(calls, "exec-interactive\ninteractive-sessions\n", "{mode}");
        }
        assert_eq!(
            output.matches("WARNING: Env for service").count(),
            usize::from(mode == "managed"),
            "{mode}"
        );
        assert!(
            !tty.sent("SOURCE") && !tty.sent("DEST") && !tty.sent("SIBLING"),
            "{mode}"
        );
        let expected = match mode {
            "complete" | "managed" => {
                assert_eq!(
                    output
                        .matches("Waiting for the native runtime lock")
                        .count(),
                    1
                );
                "held by a project stop"
            }
            "success" | "paused" => continue,
            "limit" => "session_receipt_limit: the native home has 1024",
            "refused" | "managed-refused" => "Holder: project stop.",
            "wrong" => "evidence unavailable for session",
            "retained" | "abrupt" => "session_cleanup_uncertain: session",
            _ => "No receipt is currently retained",
        };
        assert!(tty.sent(expected), "{mode}: {output}");
        if mode == "retained" {
            assert!(!tty.sent("nothing ran"));
            assert!(tty.sent("no request was replayed"));
        }
    }
}
