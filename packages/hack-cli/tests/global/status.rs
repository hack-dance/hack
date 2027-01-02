use super::*;
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    thread,
    time::{Duration, Instant},
};

fn installed() -> Fixture {
    let f = fixture();
    fs::write(
        f.path.join("global/caddy/docker-compose.yml"),
        "services:\n  caddy:\n    networks:\n      hack-dev:\n        ipv4_address: 172.30.0.2\n",
    )
    .unwrap();
    f.script("docker",r#"
test -z "${HACK_ENV_SECRET_KEY+x}"
printf '%s\n' "$*" >> "$HOME/status.calls"
if [ "$CASE" = slow ]; then
    case "$1" in compose|network|ps) /bin/sleep 6 ;; esac
fi
case "$1" in
    info)
        test "$#" = 1
        if [ "$CASE" = down ]; then exit 1; fi
        if [ "$CASE" = stall ]; then exec /bin/sleep 15; fi ;;
    compose)
        test "$4 $5 $6" = "ps --format json"
        case "$3" in
            */logging/*) echo '{"ID":"bbb","Service":"loki","Name":"logs","Status":"Running"}'; exit 0 ;;
        esac
        case "$CASE" in
            empty) exit 0 ;;
            large) exec /bin/cat "$HOME/rows" ;;
            broken) echo "private-docker-output" >&2; exit 4 ;;
            changing) printf '{"logging":{"enabled":false}}' > "$HACK_HOME/hack.config.json" ;;
            changed-log) printf 'services: {changed: {}}\n' > "$HACK_HOME/logging/docker-compose.yml" ;;
            changed-domain) printf '{"default_domain":"new.example"}' > "$HACK_HOME/hack.config.json" ;;
            absent-id) echo '{"Service":"other","Name":"second","Status":"Up"}' ;;
            bad-id) echo '{"ID":"--help","Service":"caddy","Name":"edge","Status":"Up"}';exit 0 ;;
            control) printf '%s\n' '{"ID":"aaa","Service":"caddy","Name":"edge\u001b[2J","Status":"Up\u202eevil"}';exit 0 ;;
            malformed) echo '{invalid}'; echo '[]' ;;
            caddy-stopped) echo '{"ID":"aaa","Service":"coredns","Name":"dns","Status":"Up 4 seconds"}'; exit 0 ;;
            frozen) echo '{"ID":"aaa","Service":"caddy","Name":"edge","Status":"Up 4 seconds (Paused)"}'; exit 0 ;;
            paused) echo '{"ID":"aaa","Service":"caddy","Name":"edge","Status":"Exited (1)"}'; exit 0 ;;
        esac
        echo '{"ID":"aaa","Service":"caddy","Status":"Up 4 seconds","Name":"edge","Ports":"80/tcp"}' ;;
    inspect)
        test "$2" = aaa
        if [ "$CASE" = partial ];then echo '[]';exit 0;fi
        if [ "$CASE" = unreadable ];then echo 'not for stdout' >&2; exit 9;fi
        address=172.30.0.2
        if [ "$CASE" = drift ];then address=192.0.2.21;fi
        service=caddy
        if [ "$CASE" = caddy-stopped ];then service=coredns;address=172.30.0.53;fi
        paused=false
        if [ "$CASE" = frozen ];then paused=true;fi
        printf '[{"Id":"aaa","Name":"/edge","Config":{"Labels":{"com.docker.compose.service":"%s"}},"State":{"Running":true,"Restarting":false,"Paused":%s},"NetworkSettings":{"Networks":{"hack-dev":{"IPAddress":"%s"}}}}]\n' "$service" "$paused" "$address" ;;
    network)
        test "$2" = ls
        if [ "$CASE" = network-timeout ];then exec /bin/sleep 30;fi
        if [ "$CASE" = network-error ];then exit 7;fi
        echo '{"Name":"unrelated"}'
        echo '{"Name":"hack-dev","ID":"dev","Driver":"bridge","Scope":"local"}'
        if [ "$CASE" != missing ];then echo '{"Name":"hack-logging"}';fi ;;
    ps)
        if [ "$CASE" = unknown-logging ];then exit 8;fi
        printf 'other\t%s/other/logging\n' "$HOME"
        if [ "$CASE" = leftover ];then printf 'local\t%s/logging\n' "$HACK_HOME";fi ;;
    *) echo action >> "$HOME/unwanted";exit 25 ;;
esac
"#);
    f
}
fn command(f: &Fixture, exe: &Path, mode: &str) -> Command {
    let mut cmd = f.command_at(exe);
    cmd.env("HACK_HOME", f.path.join("global"))
        .env("HACK_RUNTIME_BACKEND", "compose")
        .env("CASE", mode)
        .env("PATH", &f.path)
        .args(["--no-interactive", "global", "status"]);
    cmd
}

fn read(f: &Fixture, exe: &Path, mode: &str) -> Value {
    let out = command(f, exe, mode).arg("--json").output().unwrap();
    assert!(out.status.success(), "{mode}: {out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    let mut body: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        body.as_object_mut()
            .unwrap()
            .remove("generated_at")
            .unwrap()
            .is_string()
    );
    body
}

#[test]
fn ordinary_status_uses_the_live_daemon_once_and_keeps_the_classic_shape() {
    let f = installed();
    let report = read(&f, &f.binary, "healthy");
    assert_eq!(report["summary"]["ok"], true);
    assert_eq!(report["summary"]["logging_ok"], true);
    assert_eq!(report["summary"]["networks_ok"], true);
    assert_eq!(report["caddy"]["services"][0]["name"], "edge");
    assert!(report.get("data").is_none());
    let calls = fs::read_to_string(f.path.join("status.calls")).unwrap();
    assert_eq!(calls.lines().filter(|s| *s == "info").count(), 1);
    assert_eq!(
        calls
            .lines()
            .filter(|s| s.contains("/caddy/docker-compose.yml"))
            .count(),
        1
    );
    assert_eq!(calls.lines().filter(|s| *s == "inspect aaa").count(), 1);
    let check = |mode| read(&f, &f.binary, mode);
    assert_eq!(check("malformed"), report);
    assert_eq!(
        check("absent-id")["caddy"]["services"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(check("partial")["proxy_network"]["ok"].is_null());
    assert!(check("bad-id")["proxy_network"]["ok"].is_null());
    assert!(
        !fs::read_to_string(f.path.join("status.calls"))
            .unwrap()
            .contains("--help")
    );
    for mode in ["paused", "caddy-stopped", "frozen"] {
        let report = check(mode);
        assert_eq!(report["summary"]["caddy_ok"], false, "{mode}");
        assert_eq!(report["summary"]["ok"], false, "{mode}");
    }
    assert_eq!(
        check("drift")["proxy_network"]["issues"][0]["problem"],
        "wrong_address"
    );
    let unknown = check("unreadable");
    assert!(unknown["summary"]["proxy_network_ok"].is_null());
    assert_eq!(unknown["summary"]["ok"], true);
    assert_eq!(check("missing")["networks"]["missing"][0], "hack-logging");
    assert_eq!(check("broken")["caddy"]["ok"], false);
    fs::write(
        f.path.join("global/hack.config.json"),
        r#"{"logging":{"enabled":false}}"#,
    )
    .unwrap();
    assert_eq!(check("healthy")["logging"]["enabled"], false);
    assert_eq!(check("leftover")["summary"]["ok"], false);
    assert_eq!(check("unknown-logging")["summary"]["logging_ok"], "unknown");
    assert!(!f.path.join("replayed").exists() && !f.path.join("unwanted").exists());
}

#[test]
fn changes_after_selecting_a_live_daemon_do_not_replay_status() {
    for mode in ["changing", "changed-log", "changed-domain"] {
        if mode == "changed-domain" && !cfg!(target_os = "linux") {
            continue;
        }
        let f = installed();
        let output = command(&f, &f.binary, mode).arg("--json").output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{mode}: {output:?}");
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap()["error"]["code"],
            "E_CONFIG_INVALID"
        );
        assert!(!f.path.join("replayed").exists());
    }
}

fn register(f: &Fixture) {
    let registry = serde_json::json!({
        "version":1,"projects":[{
            "id":"app","name":"dashboard","repoRoot":f.path,
            "projectDir":f.path.join(".hack"),"projectDirName":".hack",
            "createdAt":"2025-01-01T00:00:00Z"
        }]
    });
    fs::write(f.path.join("global/projects.json"), registry.to_string()).unwrap();
}

#[test]
fn registered_local_projects_keep_status_native_until_legacy_settings_are_present() {
    let f = installed();
    register(&f);
    assert_eq!(
        read(&f, &f.binary, "healthy")["gateway"]["gateway_projects_enabled"],
        0
    );
    let calls = fs::read(f.path.join("status.calls")).unwrap();
    fs::write(
        f.path.join(".hack/hack.config.json"),
        r#"{"name":"dashboard","controlPlane":{"gateway":{"enabled":true}}}"#,
    )
    .unwrap();
    let out = command(&f, &f.binary, "healthy")
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(42), "{out:?}");
    assert_eq!(fs::read(f.path.join("status.calls")).unwrap(), calls);
    assert_eq!(
        fs::read_to_string(f.path.join("replayed")).unwrap(),
        "replay\n"
    );
}

#[test]
fn a_stopped_backend_transfers_after_only_the_initial_probe() {
    let f = installed();
    let out = command(&f, &f.binary, "down").output().unwrap();
    assert_eq!(out.status.code(), Some(42), "{out:?}");
    assert_eq!(
        fs::read_to_string(f.path.join("status.calls")).unwrap(),
        "info\n"
    );
    assert_eq!(
        fs::read_to_string(f.path.join("replayed")).unwrap(),
        "replay\n"
    );
}

fn terminal(f: &Fixture, exe: &Path, mode: &str, color: bool) -> String {
    let mut cmd = command(f, exe, mode);
    if color {
        cmd.env_remove("NO_COLOR");
    }
    let mut tty = pty::Pty::spawn(&mut cmd);
    tty.expect_exit(0);
    String::from_utf8(tty.bytes.clone()).unwrap()
}

#[test]
fn terminal_docker_cells_cannot_clear_the_screen_or_change_text_direction() {
    let f = installed();
    let text = terminal(&f, &f.binary, "control", false);
    assert!(!text.contains(['\x1b', '\u{202e}']));
    assert!(
        text.contains(r"edge\u{1b}[2J") && text.contains(r"Up\u{202e}evil"),
        "{text:?}"
    );
    let report = read(&f, &f.binary, "control");
    assert_eq!(report["caddy"]["services"][0]["name"], "edge\x1b[2J");
    assert!(!f.path.join("replayed").exists());
}

#[test]
fn legacy_selection_transfers_before_any_probe() {
    let f = installed();
    fs::create_dir_all(f.path.join("global/daemon/gateway")).unwrap();
    let out = command(&f, &f.binary, "healthy").output().unwrap();
    assert_eq!(out.status.code(), Some(42), "{out:?}");
    assert!(!f.path.join("status.calls").exists());
}

#[test]
fn a_closed_diagnostic_pipe_preserves_the_error_status() {
    let f = installed();
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let out = command(&f, &f.binary, "changing")
        .stderr(writer)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(out.stdout.is_empty());
    assert!(!f.path.join("replayed").exists());
}

#[test]
fn a_network_deadline_does_not_claim_both_networks_are_absent() {
    let f = installed();
    let out = command(&f, &f.binary, "network-timeout")
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let error: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(error["error"]["code"], "E_TIMEOUT");
    assert!(error.get("networks").is_none());
    assert!(!f.path.join("replayed").exists());
}

#[test]
fn missing_docker_refuses_classic_status_without_starting_or_replaying() {
    let f = installed();
    fs::rename(f.path.join("docker"), f.path.join("hidden")).unwrap();
    for engine in ["native", "compose"] {
        for json in [false, true] {
            let mut cmd = command(&f, &f.binary, "healthy");
            cmd.env("HACK_RUNTIME_BACKEND", engine);
            if json {
                cmd.arg("--json");
            }
            let out = cmd.output().unwrap();
            assert_eq!(out.status.code(), Some(1), "{out:?}");
            let message = if json {
                let report: Value = serde_json::from_slice(&out.stdout).unwrap();
                assert_eq!(report["error"]["code"], "E_DOCKER_UNAVAILABLE");
                assert!(report.get("summary").is_none());
                report["error"]["message"].as_str().unwrap().to_owned()
            } else {
                String::from_utf8(out.stderr).unwrap()
            };
            assert!(message.contains("Docker is not on PATH"), "{message}");
            assert_eq!(message.contains("hack ps"), engine == "native");
            assert!(!message.contains("global install"));
        }
    }
    assert!(!f.path.join("replayed").exists());
    assert!(!f.path.join("status.calls").exists());
}

#[test]
fn missing_stack_paths_report_uninstalled_without_spawning_in_missing_directories() {
    for missing_file in [false, true] {
        for dir in ["caddy", "logging"] {
            let f = installed();
            fs::write(
                f.path.join("global/hack.config.json"),
                r#"{"logging":{"enabled":true}}"#,
            )
            .unwrap();
            let mut path = f.path.join("global").join(dir);
            if missing_file {
                path.push("docker-compose.yml");
            }
            fs::rename(&path, f.path.join("elsewhere")).unwrap();
            let report = read(&f, &f.binary, "healthy");
            assert_eq!(report["summary"]["ok"], false);
            assert_eq!(report[dir]["ok"], false);
            assert_eq!(report[dir]["services"], serde_json::json!([]));
            assert!(
                report[dir]["error"]
                    .as_str()
                    .unwrap()
                    .contains("hack global install")
            );
            assert_eq!(
                report[if dir == "caddy" { "logging" } else { "caddy" }]["ok"],
                true
            );
            if dir == "caddy" {
                assert!(report["proxy_network"]["ok"].is_null());
            }
            let calls = fs::read_to_string(f.path.join("status.calls")).unwrap();
            assert_eq!(
                calls.lines().filter(|s| s.starts_with("compose ")).count(),
                1
            );
            assert!(!calls.contains(&format!("/{dir}/docker-compose.yml")));
            assert!(!f.path.join("replayed").exists());
            assert!(!path.exists());
        }
    }
}

#[test]
fn empty_native_home_reports_the_shared_stack_selection_in_both_formats() {
    let f = installed();
    for dir in ["caddy", "logging"] {
        fs::rename(f.path.join("global").join(dir), f.path.join(dir)).unwrap();
    }
    for json in [false, true] {
        let mut cmd = command(&f, &f.binary, "healthy");
        cmd.env("HACK_RUNTIME_BACKEND", "native");
        if json {
            cmd.arg("--json");
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.contains("HACK_RUNTIME_BACKEND=compose"), "{text}");
        assert!(!text.contains("hack global install"));
        if json {
            let report: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(report["summary"]["caddy_ok"], false);
            assert_eq!(report["logging"]["enabled"], false);
        }
    }
    let calls = fs::read_to_string(f.path.join("status.calls")).unwrap();
    assert!(
        !calls
            .lines()
            .any(|s| s.starts_with("compose ") || s.starts_with("inspect "))
    );
    assert!(!f.path.join("replayed").exists());
    assert!(!f.path.join("global/caddy").exists());
    assert!(!f.path.join("global/logging").exists());
}

#[test]
fn observe_does_not_treat_invalid_stack_paths_as_missing_installations() {
    for case in ["directory-link", "not-directory", "file-link"] {
        let f = observe_fixture();
        let dir = f.path.join("global/caddy");
        fs::rename(&dir, f.path.join("elsewhere")).unwrap();
        let absent = f.path.join("absent");
        match case {
            "directory-link" => symlink(absent, &dir).unwrap(),
            "not-directory" => fs::write(&dir, "").unwrap(),
            _ => {
                fs::create_dir(&dir).unwrap();
                symlink(absent, dir.join("docker-compose.yml")).unwrap();
            }
        }
        let data = observe(&f, &f.binary, "valid");
        for key in ["caddy", "proxy_network"] {
            assert_eq!(data[key]["ok"], "unknown", "{case}: {data}");
            let message = data[key]["error"].as_str().unwrap();
            assert!(message.starts_with("Could not read"));
            assert!(!message.contains("global install"));
        }
        let calls = fs::read_to_string(f.path.join("status.calls")).unwrap();
        assert!(!calls.contains("/caddy/docker-compose.yml"));
        assert_eq!(data["logging"]["ok"], true);
    }
}

#[test]
fn dangling_stack_directory_is_not_a_missing_installation() {
    let f = installed();
    let dir = f.path.join("global/caddy");
    fs::rename(&dir, f.path.join("elsewhere")).unwrap();
    symlink(f.path.join("missing"), &dir).unwrap();
    let out = command(&f, &f.binary, "healthy").output().unwrap();
    assert_eq!(out.status.code(), Some(42), "{out:?}");
    assert!(!f.path.join("status.calls").exists());
}

#[test]
fn slow_service_network_and_logging_checks_are_not_a_stopped_stack() {
    let f = installed();
    fs::write(
        f.path.join("global/hack.config.json"),
        r#"{"logging":{"enabled":false}}"#,
    )
    .unwrap();
    let report = read(&f, &f.binary, "slow");
    assert_eq!(report["summary"]["ok"], true, "{}", report["summary"]);
    assert_eq!(report["summary"]["logging_ok"], true);
    assert!(!f.path.join("replayed").exists());
}

#[test]
fn both_output_formats_cancel_even_if_the_pipe_stops_draining() {
    use std::io::Read;
    let f = installed();
    let row = serde_json::json!({"Service":"edge", "Name":"caddy", "Status":"Up", "Ports":"x".repeat(8192)});
    fs::write(f.path.join("rows"), format!("{row}\n").repeat(80)).unwrap();
    for flags in [&["--json"][..], &[]] {
        let mut child = command(&f, &f.binary, "large")
            .args(flags)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdout
            .as_mut()
            .unwrap()
            .read_exact(&mut [0u8])
            .unwrap();
        // SAFETY: this is our unreaped child and its output pipe is still open.
        assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGINT) }, 0);
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert_eq!(status.code(), Some(130), "{flags:?}");
                break;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("unresponsive with blocked stdout {flags:?}");
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
    assert!(!f.path.join("replayed").exists());
}

#[test]
fn cancelled_info_probe_cannot_start_a_backend() {
    let f = installed();
    let child = command(&f, &f.binary, "stall")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !f.path.join("status.calls").exists() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(10));
    }
    // SAFETY: this is our unreaped test child.
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGINT) }, 0);
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(130), "{out:?}");
    assert!(out.stdout.is_empty());
    assert!(!f.path.join("replayed").exists());
}

#[test]
#[ignore = "requires a compiled TypeScript reference"]
fn compare_ordinary_text_and_json_for_local_stacks() {
    let f = installed();
    let reference = PathBuf::from(std::env::var_os("HACK_CLI_REFERENCE").unwrap());
    assert!(reference.is_absolute() && reference.is_file());
    register(&f);
    for color in [false, true] {
        let actual = terminal(&f, &f.binary, "drift", color);
        assert_eq!(actual, terminal(&f, &reference, "drift", color));
        assert_eq!(actual.contains('\x1b'), color);
    }
    for mode in [
        "healthy",
        "absent-id",
        "malformed",
        "empty",
        "drift",
        "unreadable",
        "missing",
        "network-error",
        "paused",
        "caddy-stopped",
        "frozen",
        "broken",
        "off",
        "leftover",
        "unknown-logging",
    ] {
        if mode == "off" {
            fs::write(
                f.path.join("global/hack.config.json"),
                r#"{"logging":{"enabled":"false"}}"#,
            )
            .unwrap();
        }
        let observed = read(&f, &f.binary, mode);
        let expected = read(&f, &reference, mode);
        assert_eq!(observed, expected, "{mode}");
        let a = command(&f, &f.binary, mode).output().unwrap();
        let b = command(&f, &reference, mode).output().unwrap();
        assert_eq!(a.status.code(), b.status.code(), "{mode}");
        assert_eq!(a.stderr, b.stderr, "{mode}");
        assert_eq!(
            String::from_utf8(a.stdout).unwrap(),
            String::from_utf8(b.stdout).unwrap(),
            "{mode}"
        );
    }
    assert!(!f.path.join("replayed").exists() && !f.path.join("unwanted").exists());
}
