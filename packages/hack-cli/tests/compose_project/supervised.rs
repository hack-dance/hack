//! Docker is simulated. The owner and both children are real processes.
use super::*;

const HELPER: &str = "hack-lifecycle-supervisor";
const LOG: &str = "app/.hack/.internal/lifecycle/orchard.log";
const JOURNAL: &str = "app/.hack/.internal/lifecycle/state.json";
fn project(f: &Fixture, config: &Value) {
    hooks(f, config.clone(), json!([]));
    let checkout = f.path.join("app");
    fs::create_dir(&checkout).unwrap();
    fs::rename(f.path.join(".hack"), checkout.join(".hack")).unwrap();
    let rows = f.path.join("rows");
    fs::write(
        &rows,
        fs::read_to_string(&rows)
            .unwrap()
            .replace("/.hack", "/app/.hack"),
    )
    .unwrap();
    f.script("docker", &DOCKER.replace("$HOME/.hack", "$HOME/app/.hack"));
    f.script(
        "hack-cli-compat",
        "echo replay >> \"$HOME/actions\"; exit 93",
    );
}
fn call(f: &Fixture, action: &str) -> Command {
    let mut c = cmd(f, action);
    c.current_dir(f.path.join("app"))
        .env("HACK_ENV_SECRET_KEY", "fixture-only")
        .env("HACK_LIFECYCLE_RUNNER", "supervisor");
    c
}
fn service(f: &Fixture, action: &str, runner: &str) -> Command {
    let mut c = call(f, action);
    if runner == "mux" {
        c.env_remove("HACK_LIFECYCLE_RUNNER");
    }
    c
}
fn journal(f: &Fixture) -> Value {
    serde_json::from_slice::<Value>(&fs::read(f.path.join(JOURNAL)).unwrap()).unwrap()["entries"]
        .clone()
}
fn actual(f: &Fixture, lifecycle: Value, runner: &str) {
    project(f, &lifecycle);
    if runner == "mux" {
        mux_fixture(f);
        return;
    }
    let archive = std::path::PathBuf::from(
        std::env::var_os("HACK_TEST_CLI_ARCHIVE").expect("archive directory"),
    );
    fs::copy(archive.join(HELPER), f.path.join(HELPER)).unwrap();
}
fn eventually(mut ready: impl FnMut() -> bool) {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(4);
    while !ready() {
        assert!(
            std::time::Instant::now() < until,
            "lifecycle observation did not settle"
        );
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
}

#[test]
#[ignore = "requires the installed lifecycle supervisor"]
fn incremental_start_adoption_replacement_and_verified_shutdown() {
    exercise_start("supervisor");
}
#[test]
#[ignore = "requires a private tmux server"]
fn tmux_incremental_start_and_restart() {
    exercise_start("mux");
}
fn exercise_start(runner: &str) {
    let f = fixture();
    let _socket = Socket(&f);
    let command = |name: &str| {
        format!(
            r#"test -z "${{HACK_ENV_SECRET_KEY+x}}${{MODE+x}}" && echo {name} >> "$HOME/starts" && echo {name}-ready && exec /bin/sleep 40"#
        )
    };
    let before = command("first");
    let second = command("second");
    actual(
        &f,
        json!({"runner":"mux","up":{"before":[
        {"name":"first","persistent":true,"command":before},
        {"command":"echo hook >> \"$HOME/starts\""}]},
        "processes":[{"name":"second","command":second,"cwd":".hack"}]}),
        runner,
    );
    let starts = || fs::read_to_string(f.path.join("starts")).unwrap_or_default();
    let up = |action| {
        let out = service(&f, action, runner).output().unwrap();
        assert!(out.status.success(), "{action} {out:?} {}", actions(&f));
        assert_eq!(decode(&out)["ok"], true);
        journal(&f)[0].clone()
    };
    let exercise = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let first = up("up");
        assert_eq!(
            first["backend"],
            if runner == "mux" {
                "tmux"
            } else {
                "supervisor"
            }
        );
        assert_eq!(first["sessionName"], "orchard--lifecycle");
        assert_eq!(first["processes"].as_array().unwrap().len(), 2);
        eventually(|| starts().lines().count() == 3);
        let adopted = up("up");
        for key in [
            "definitionHash",
            "ownershipToken",
            "supervisorPid",
            "processes",
        ] {
            assert_eq!(first[key], adopted[key], "{key}");
        }
        assert_ne!(first["cleanupEpoch"], adopted["cleanupEpoch"]);
        let restarted = up("restart");
        assert_ne!(first["ownershipToken"], restarted["ownershipToken"]);
        if runner == "supervisor" {
            assert_ne!(first["supervisorPid"], restarted["supervisorPid"]);
        } else {
            assert_ne!(
                first["processes"][0]["panePid"],
                restarted["processes"][0]["panePid"]
            );
            assert_eq!(first["backend"], "tmux");
        }
        eventually(|| starts().lines().count() == 7);
        for name in ["first", "second"] {
            assert_eq!(starts().lines().filter(|line| *line == name).count(), 2);
            assert!(
                fs::read_to_string(f.path.join(LOG))
                    .unwrap()
                    .contains(&format!("{name}-ready"))
            );
        }
        assert!(!actions(&f).contains("replay"));
    }));
    let down = service(&f, "down", runner).output().unwrap();
    if let Err(err) = exercise {
        std::panic::resume_unwind(err);
    }
    assert!(down.status.success(), "{down:?}");
    assert_eq!(journal(&f), json!([]));
}

#[test]
fn a_lost_launch_reply_is_never_replayed_or_reconstructed_from_a_pid() {
    let f = fixture();
    project(
        &f,
        &json!({"processes":[{"name":"once","command":"exit 96"}]}),
    );
    f.script(
        HELPER,
        &r#"
dir=${0%/*}
state="$dir/app/.hack/.internal/lifecycle/state.json"
case "$1" in
    --version) echo PROTOCOL;;
    serve) /bin/cat > "$dir/frame"
        grep -q '"supervisorLaunchAttempted": true' "$state"
        echo launch >> "$dir/actions"
        printf '\000\000\000\010{';;
    stop) /bin/cat > "$dir/abort"; echo stop >> "$dir/actions"; exit 79;;
    *) echo unexpected >> "$dir/actions"; exit 26;;
esac"#
            .replace("PROTOCOL", hack_lifecycle_supervisor::VERSION),
    );
    let out = call(&f, "up").output().unwrap();
    assert!(!out.status.success());
    let data = decode(&out);
    assert_eq!(data["ok"], false);
    assert_eq!(actions(&f), "launch\nstop\n", "{out:?}");
    let state = journal(&f)[0].clone();
    assert_eq!(state["supervisorLaunchAttempted"], true);
    assert!(state["supervisorPid"].is_null());
    for name in ["frame", "abort"] {
        let bytes = fs::read(f.path.join(name)).unwrap();
        let msg: Value = serde_json::from_slice(&bytes[4..]).unwrap();
        assert_eq!(msg["ownerToken"], state["ownershipToken"]);
        assert!(!String::from_utf8_lossy(&bytes).contains("fixture-only"));
    }
}

#[test]
#[ignore = "requires the installed lifecycle supervisor and a PTY"]
fn interrupting_the_creator_retires_only_an_unadopted_owner() {
    exercise_interrupt("supervisor");
}
#[test]
#[ignore = "requires a private tmux server and a PTY"]
fn tmux_interrupts_only_an_unadopted_owner() {
    exercise_interrupt("mux");
}
fn exercise_interrupt(runner: &str) {
    for adopt in [false, true] {
        let f = fixture();
        let _socket = Socket(&f);
        actual(
            &f,
            json!({"up":{"before":[
                {"name":"agent","persistent":true,"command":"echo start >> \"$HOME/starts\"; exec /bin/sleep 45"},
                {"command":r#"if mkdir "$HOME/admission" 2>/dev/null; then stty -echo; echo hook-blocked >&2; read -r line; fi"#}
            ]}}),
            runner,
        );
        let mut c = f.cmd();
        c.current_dir(f.path.join("app"))
            .env("HACK_HOME", f.path.join("state"))
            .env("HACK_LIFECYCLE_RUNNER", runner)
            .args(["--no-interactive", "up", "-d"]);
        let exercise = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut tty = pty::Pty::spawn(&mut c);
            tty.until(|p| p.sent("hook-blocked\r\n"));
            let first = journal(&f)[0].clone();
            if adopt {
                let out = service(&f, "up", runner).output().unwrap();
                assert!(out.status.success(), "{out:?}");
                let owner = journal(&f)[0].clone();
                assert_eq!(first["ownershipToken"], owner["ownershipToken"]);
                assert_ne!(first["cleanupEpoch"], owner["cleanupEpoch"]);
            }
            tty.send(b"\x03");
            tty.expect_exit(130);
            assert_eq!(
                fs::read_to_string(f.path.join("starts")).unwrap(),
                "start\n"
            );
            if adopt {
                let owner = journal(&f)[0].clone();
                assert_eq!(first["supervisorPid"], owner["supervisorPid"]);
                assert_eq!(first["processes"], owner["processes"]);
            } else {
                assert_eq!(journal(&f), json!([]));
                assert!(actions(&f).is_empty());
            }
        }));
        let down = service(&f, "down", runner).output().unwrap();
        if let Err(err) = exercise {
            std::panic::resume_unwind(err);
        }
        assert!(down.status.success(), "{down:?}");
        assert_eq!(journal(&f), json!([]));
    }
}

fn mux_journal(f: &Fixture, pid: u32, group: u32) {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let dir = f.path.join("app/.hack/.internal/lifecycle");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .unwrap();
    let state = json!({"entries":[{"projectName":"orchard","composeProject":"orchard","backend":"tmux",
        "sessionName":"orchard--lifecycle","ownershipToken":"fixture-owner","updatedAt":"2026-02-05T12:00:00Z",
        "processes":[{"name":"web","windowName":"web","logPath":f.path.join(LOG),"panePid":pid,"processGroupId":group}]}]});
    let path = f.path.join(JOURNAL);
    fs::write(&path, state.to_string()).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn absent_tmux_never_retires_a_live_group_or_signals_an_unrelated_pid() {
    let f = fixture();
    project(&f, &json!({}));
    let up = call(&f, "up").output().unwrap();
    assert!(up.status.success(), "{up:?}");
    mux_journal(&f, std::process::id(), unsafe { libc::getpgrp() as u32 });
    f.script(
        "tmux",
        r#"
case "$2" in
list-sessions) echo 'no server running on /tmp/fixture' >&2;exit 1;;
*) echo unexpected >> "$HOME/actions";exit 1;;
esac"#,
    );
    let original = journal(&f);
    let result = call(&f, "down").output().unwrap();
    assert!(!result.status.success());
    assert_eq!(journal(&f), original);
    assert!(!actions(&f).contains("unexpected"));
    assert!(!actions(&f).contains("replay"));
    assert!(!String::from_utf8_lossy(&result.stdout).contains("fixture-owner"));
}

fn mux_fixture(f: &Fixture) {
    f.script("tmux",r#"
bin=/usr/bin/tmux
if test "$(uname -s)" = Darwin; then bin=/opt/homebrew/bin/tmux;fi
if test -f "$HOME/disconnect" && test "$2" = source-file;then
    mv "$HOME/disconnect" "$HOME/lost"
    echo 1 >> "$HOME/attempts"
    "$bin" -f /dev/null -S "$HOME/process.sock" "$@"
    exit 124
fi
if test -f "$HOME/swap" && test "$2" = source-file;then
    "$bin" -f /dev/null -S "$HOME/process.sock" set-option -t orchard--lifecycle @hack_lifecycle_owner replaced
fi
exec "$bin" -f /dev/null -S "$HOME/process.sock" "$@"
"#);
}

fn mux_client(f: &Fixture, args: &[&str]) -> Output {
    f.command_at(&f.path.join("tmux"))
        .args(args)
        .output()
        .unwrap()
}

struct Socket<'a>(&'a Fixture);
impl Drop for Socket<'_> {
    fn drop(&mut self) {
        if self.0.path.join("process.sock").exists() {
            let _ = mux_client(self.0, &["kill-server"]);
        }
    }
}

#[test]
#[ignore = "requires tmux on a private socket"]
fn a_server_side_owner_change_prevents_interrupt_and_replacement() {
    for race in [true, false] {
        let f = fixture();
        project(&f, &json!({}));
        mux_fixture(&f);
        let _socket = Socket(&f);
        assert!(call(&f, "up").output().unwrap().status.success());
        let out = mux_client(
            &f,
            &[
                "new-session",
                "-d",
                "-s",
                "orchard--lifecycle",
                "-n",
                "web",
                "-e",
                "HACK_LIFECYCLE_OWNER_TOKEN=fixture-owner",
                "exec /bin/sleep 60",
            ],
        );
        assert!(out.status.success(), "{out:?}");
        let pane = || {
            mux_client(
                &f,
                &[
                    "display-message",
                    "-p",
                    "-t",
                    "orchard--lifecycle:web",
                    "#{pane_pid}",
                ],
            )
        };
        let pid = String::from_utf8(pane().stdout)
            .unwrap()
            .trim()
            .parse::<u32>()
            .unwrap();
        mux_journal(&f, pid, pid);
        if race {
            fs::write(f.path.join("swap"), "").unwrap();
        }
        let original = journal(&f);
        let out = call(&f, "down").output().unwrap();
        assert_eq!(out.status.success(), !race, "{out:?}");
        assert!(!actions(&f).contains("replay"));
        if race {
            assert_eq!(journal(&f), original);
            assert_eq!(
                String::from_utf8(pane().stdout).unwrap().trim(),
                pid.to_string()
            );
        } else {
            assert_eq!(journal(&f), json!([]));
            assert!(!pane().status.success());
        }
    }
}

#[test]
#[ignore = "requires a private tmux server"]
fn losing_the_window_reply_cannot_release_a_job_or_replay_the_request() {
    let f = fixture();
    project(
        &f,
        &json!({"processes":[{"name":"web","command":"echo replay >> \"$HOME/actions\"; exec /bin/sleep 45"}]}),
    );
    mux_fixture(&f);
    let _socket = Socket(&f);
    fs::write(f.path.join("disconnect"), "").unwrap();
    let out = service(&f, "up", "mux").output().unwrap();
    assert!(!out.status.success());
    assert!(!actions(&f).contains("replay"));
    assert_eq!(fs::read_to_string(f.path.join("attempts")).unwrap(), "1\n");
    assert_eq!(journal(&f), json!([]));
    assert!(
        !mux_client(&f, &["has-session", "-t", "orchard--lifecycle"])
            .status
            .success()
    );
    assert!(!fs::read_dir(&f.path).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("h5-")
    }));
}

#[test]
#[ignore = "requires both installed backends"]
fn singleton_adoption_never_owns_an_external_listener() {
    use std::net::{Ipv4Addr, TcpListener};
    for runner in ["mux", "supervisor"] {
        let f = fixture();
        let _socket = Socket(&f);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let declarations = |policy: &str| {
            json!({"processes":[
                {"name":"outside","command":"echo start >> \"$HOME/external\"; exec /bin/sleep 60","singleton":{"ports":[port,port],"onConflict":policy}},
                {"name":"worker","command":"echo launched >> \"$HOME/worker\"; exec /bin/sleep 60"}
            ]})
        };
        actual(&f, declarations("fail"), runner);
        let run = |action| service(&f, action, runner).output().unwrap();
        let blocked = run("up");
        assert!(!blocked.status.success());
        assert!(
            String::from_utf8_lossy(&blocked.stdout)
                .contains("cannot start because singleton ports")
        );
        assert_eq!(journal(&f), json!([]));
        assert!(!f.path.join("external").exists());
        let config = f.path.join("app/.hack/hack.config.json");
        let mut doc: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
        doc["lifecycle"] = declarations("adopt");
        fs::write(&config, doc.to_string()).unwrap();
        let exercise = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let assert_up = || {
                let out = run("up");
                assert!(out.status.success(), "{out:?}");
                journal(&f)[0].clone()
            };
            let first = assert_up();
            assert_eq!(first["processes"].as_array().unwrap().len(), 1);
            assert_eq!(first["processes"][0]["name"], "worker");
            assert!(
                fs::read_to_string(f.path.join(LOG))
                    .unwrap()
                    .contains("[adopt]")
            );
            assert_eq!(assert_up()["processes"], first["processes"]);
            assert!(!f.path.join("external").exists());
            assert_eq!(
                fs::read_to_string(f.path.join("worker")).unwrap(),
                "launched\n"
            );
            let down = run("down");
            assert!(down.status.success(), "{down:?}");
            assert_eq!(journal(&f), json!([]));
            assert_eq!(
                listener.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
            let outside = assert_up();
            drop(listener);
            let replaced = assert_up();
            assert_eq!(replaced["ownershipToken"], outside["ownershipToken"]);
            assert_eq!(replaced["processes"].as_array().unwrap().len(), 2);
            eventually(|| f.path.join("external").exists());
            assert_eq!(
                fs::read_to_string(f.path.join("external")).unwrap(),
                "start\n"
            );
            assert_eq!(
                fs::read_to_string(f.path.join("worker")).unwrap(),
                "launched\nlaunched\n"
            );
            assert!(!actions(&f).contains("replay"));
        }));
        let down = run("down");
        if let Err(err) = exercise {
            std::panic::resume_unwind(err);
        }
        assert!(down.status.success(), "{down:?}");
    }
}

#[test]
#[ignore = "requires tmux on a private socket"]
fn orphan_repair_rechecks_the_daemon_clients_and_owner_under_the_lease() {
    let f = fixture();
    let _socket = Socket(&f);
    actual(
        &f,
        json!({"processes":[{"name":"watch","command":"echo active > \"$HOME/started\";exec /bin/sleep 60"}]}),
        "mux",
    );
    let up = service(&f, "up", "mux").output().unwrap();
    assert!(up.status.success(), "{up:?}");
    eventually(|| f.path.join("started").exists());
    let state_path = f.path.join(JOURNAL);
    let owner = journal(&f)[0].clone();
    let name = owner["sessionName"].as_str().unwrap();
    let fix = || {
        let out = f
            .cmd()
            .current_dir(f.path.join("app"))
            .env("HACK_HOME", f.path.join("state"))
            .args(["--no-interactive", "doctor", "--fix"])
            .output()
            .unwrap();
        assert!(matches!(out.status.code(), Some(0 | 1)), "{out:?}");
        assert!(!actions(&f).contains("replay"));
        String::from_utf8(out.stdout).unwrap()
    };
    let active = || {
        mux_client(&f, &["has-session", "-t", name])
            .status
            .success()
    };
    fix();
    assert!(active(), "no retirement in the grace period");
    let mut stale = owner.clone();
    stale["updatedAt"] = json!("2020-01-01T00:00:00.000Z");
    fs::write(
        &state_path,
        serde_json::to_vec(&json!({"entries":[stale]})).unwrap(),
    )
    .unwrap();

    // From here, every observation except the one under test reports
    // no remaining containers on the same daemon as the original launch.
    f.script(
        "docker",
        r#"
        case "$1" in
            compose) echo 2.34.4 ;;
            info) if test -f "$HOME/switch"; then echo swapped-daemon;else echo fixture-daemon;fi ;;
            ps)
                if test -f "$HOME/unknown";then exit 1;fi
                if test -f "$HOME/race";then
                    if ! test -f "$HOME/seen";then touch "$HOME/seen";exit 0;fi
                    echo '{"name":"orchard-web-1","state":"running"}'
                fi ;;
            *) exit 2 ;;
        esac
    "#,
    );
    for marker in ["switch", "unknown", "race"] {
        let path = f.path.join(marker);
        fs::write(&path, []).unwrap();
        let status = fix();
        if marker == "race" {
            assert!(
                status.contains("owned lifecycle session") && status.contains("removed 0 of 1"),
                "{status}"
            );
        }
        assert!(
            active() && journal(&f)[0] == stale,
            "{marker} must retain the owned session and entry"
        );
        fs::remove_file(path).unwrap();
    }
    fs::write(f.path.join("swap"), []).unwrap();
    assert!(fix().contains("removed 0 of 1"));
    assert!(active());
    fs::remove_file(f.path.join("swap")).unwrap();
    assert!(
        mux_client(
            &f,
            &["set-option", "-u", "-t", name, "@hack_lifecycle_owner"]
        )
        .status
        .success()
    );
    let text = fix();
    assert!(text.contains("removed 1 of 1"), "{text}");
    assert!(!active());
    assert!(journal(&f).as_array().unwrap().is_empty());
}
