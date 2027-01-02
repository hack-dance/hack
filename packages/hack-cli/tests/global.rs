//! Synthetic global stack. Neither Docker nor a trust tool is installed.
#[path = "global/bootstrap.rs"]
mod bootstrap;
#[path = "global/changes.rs"]
mod changes;
mod common;
#[path = "common/pty.rs"]
mod pty;
#[path = "global/start.rs"]
mod start;
#[path = "global/status.rs"]
mod status;
#[cfg(target_os = "macos")]
#[path = "global/trust.rs"]
mod trust;
use base64::{Engine, engine::general_purpose::STANDARD};
use common::Fixture;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    process::Command,
};

fn fixture() -> Fixture {
    let f = Fixture::new();
    for service in ["logging", "caddy"] {
        let dir = f.path.join("global").join(service);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("docker-compose.yml"), "services: {}").unwrap();
    }
    f.script(
        "hack-cli-compat",
        r#"echo replay >> "$HOME/replayed"; exit 42"#,
    );
    f.script(
        "docker",
        r#"
        test -z "${HACK_ENV_SECRET_KEY+x}"
        printf '%s %s\n' "$PWD" "$*" >> "$HOME/docker.calls"
        case "$1" in
            info) echo ready ;;
            compose)
                if [ "$4" = ps ]; then
                    if [ -f "$HOME/replaced" ];then echo 000000000000;else echo abcdef123456;fi
                else
                    printf 'loki-1 | single line\nlast'
                    printf 'warning from fixture\n' >&2
                    exit 7
                fi ;;
            cp)
                test "$2" = 'abcdef123456:/data/caddy/pki/authorities/local/root.crt'
                cp "$HOME/input" "$3"
                if [ -f "$HOME/replace" ];then touch "$HOME/replaced";fi ;;
            *) exit 34 ;;
        esac
    "#,
    );
    f.script(
        "mkcert",
        r#"
        test -z "${HACK_ENV_SECRET_KEY+x}"
        printf '%s\n' "$*" >> "$HOME/cert.calls"
        if [ "$1" = -install ];then exit "${TEST_INSTALL:-0}";fi
        if [ "$1" = -CAROOT ];then echo "$HOME/absent";fi
    "#,
    );
    f
}
fn cmd(f: &Fixture, action: &str) -> Command {
    let mut cmd = f.cmd();
    if action == "install" {
        // The Docker fixture exercises the proxy, never a release download.
        cmd.env("HACK_MUTAGEN_VERSION", "fixture");
    }
    cmd.env("HACK_HOME", f.path.join("global"))
        .env("HACK_ENV_SECRET_KEY", "test-marker-only")
        .args(["--no-interactive", "global", action]);
    cmd
}

#[test]
fn logs_keep_the_stack_scope_both_streams_and_exit_status() {
    let f = fixture();
    let raw = cmd(&f, "logs").output().unwrap();
    assert_eq!(raw.status.code(), Some(7), "{raw:?}");
    assert_eq!(raw.stdout, b"loki-1 | single line\nlast");
    assert_eq!(raw.stderr, b"warning from fixture\n");
    let pretty = cmd(&f, "logs")
        .args(["LoKi", "--pretty", "--no-follow", "--tail", "7"])
        .output()
        .unwrap();
    assert_eq!(pretty.status.code(), Some(7), "{pretty:?}");
    assert!(String::from_utf8_lossy(&pretty.stdout).contains("single line"));
    assert!(String::from_utf8_lossy(&pretty.stderr).contains("from fixture"));
    let calls = fs::read_to_string(f.path.join("docker.calls")).unwrap();
    for (stack, args) in [
        ("caddy", "-f --tail 200"),
        ("logging", "--tail 7 --timestamps --no-color loki"),
    ] {
        let dir = f.path.join("global").join(stack);
        assert!(
            calls.contains(&format!(
                "{0} compose -f {0}/docker-compose.yml logs {args}\n",
                dir.display()
            )),
            "{calls}"
        );
    }
    assert_eq!(calls.lines().count(), 4);
    assert!(!f.path.join("replayed").exists());
}

#[test]
fn mkcert_receives_hosts_verbatim_and_install_failure_prevents_generation() {
    let f = fixture();
    let names = ["*.Dev.EXAMPLE", "localhost"];
    let run = || {
        cmd(&f, "cert")
            .args(names)
            .args(["--out", "custom directory"])
            .output()
            .unwrap()
    };
    let out = run();
    assert!(out.status.success(), "{out:?}");
    let base = f.path.join("custom directory/wildcard-dev-example+1");
    let calls = f.path.join("cert.calls");
    let request = fs::read_to_string(&calls).unwrap();
    assert_eq!(
        request,
        format!(
            "-CAROOT\n-cert-file {0}.pem -key-file {0}-key.pem *.Dev.EXAMPLE localhost\n",
            base.display()
        )
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("CA is not installed"));
    let failed = cmd(&f, "cert")
        .env("TEST_INSTALL", "9")
        .args(["--install", "localhost"])
        .output()
        .unwrap();
    assert_eq!(failed.status.code(), Some(9));
    assert_eq!(
        fs::read_to_string(&calls).unwrap(),
        format!("{request}-install\n")
    );
    symlink(
        &calls,
        base.with_file_name("wildcard-dev-example+1-key.pem"),
    )
    .unwrap();
    assert!(!run().status.success());
    assert_eq!(
        fs::read_to_string(calls).unwrap(),
        format!("{request}-install\n")
    );
    assert!(!f.path.join("replayed").exists());
}

#[test]
fn candidate_global_logs_use_the_selected_installation_only() {
    for native in [false, true] {
        let f = fixture();
        let state = f.path.join("global");
        let candidate = f.path.join("candidate");
        let logging = candidate.join("logging");
        fs::create_dir_all(&logging).unwrap();
        fs::write(logging.join("docker-compose.yml"), "services: {}\n").unwrap();
        if !native {
            fs::write(
                state.join("hack.config.json"),
                br#"{"runtime":{"engine":"compose"}}"#,
            )
            .unwrap();
        }
        let out = cmd(&f, "logs")
            .env("HACK_CANDIDATE_DEFAULT", "native")
            .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
            .env("HACK_CANDIDATE_CLI_HOME", &candidate)
            .env("HACK_CANDIDATE_NATIVE_HOME", f.path.join("managed"))
            .env("HACK_NATIVE_BINARY", f.path.join("not-installed"))
            .args(["loki", "--no-follow"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(7), "{out:?}");
        let calls = fs::read_to_string(f.path.join("docker.calls")).unwrap();
        let root = if native { candidate } else { state };
        let lines: Vec<_> = calls
            .lines()
            .filter(|line| line.contains(" compose "))
            .collect();
        assert_eq!(lines.len(), 1);
        let dir = root.join("logging");
        assert_eq!(
            lines[0],
            format!(
                "{0} compose -f {0}/docker-compose.yml logs --tail 200 loki",
                dir.display()
            )
        );
        assert!(!f.path.join("replayed").exists());
    }
}

#[test]
fn slim_never_contacts_machine_infrastructure() {
    let f = fixture();
    for action in ["logs", "ca", "cert", "install"] {
        let mut command = cmd(&f, action);
        if action == "cert" {
            command.arg("example.invalid");
        } else if action == "install" {
            // Pin this stack so the standard launcher's machine selection
            // cannot take precedence over the slim-mode diagnostic.
            command.env("HACK_RUNTIME_BACKEND", "compose");
        }
        let out = command
            .env("HACK_EXECUTION_MODE", " codex ")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(error.contains("slim execution mode"));
        if action == "install" {
            assert!(error.contains("Next: Slim mode runs no proxy"));
        }
    }
    for name in ["docker.calls", "cert.calls", "replayed"] {
        assert!(!f.path.join(name).exists());
    }
}

// Unsigned DER test structure with BasicConstraints CA=true. The public
// bits and signature are placeholders. No key is generated or installed.
fn public_root() -> String {
    let mut bytes: Vec<u8> = vec![
        48, 129, 237, 48, 129, 160, 160, 3, 2, 1, 2, 2, 1, 1, 48, 5, 6, 3, 43, 101, 112, 48, 22,
        49, 20, 48, 18, 6, 3, 85, 4, 3, 12, 11, 67, 76, 73, 32, 102, 105, 120, 116, 117, 114, 101,
        48, 30, 23, 13, 50, 48, 48, 49, 48, 49, 48, 48, 48, 48, 48, 48, 90, 23, 13, 52, 57, 49, 50,
        51, 49, 50, 51, 53, 57, 53, 57, 90, 48, 22, 49, 20, 48, 18, 6, 3, 85, 4, 3, 12, 11, 67, 76,
        73, 32, 102, 105, 120, 116, 117, 114, 101, 48, 42, 48, 5, 6, 3, 43, 101, 112, 3, 33, 0, 66,
        66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66,
        66, 66, 66, 66, 66, 66, 66, 66, 163, 19, 48, 17, 48, 15, 6, 3, 85, 29, 19, 1, 1, 255, 4, 5,
        48, 3, 1, 1, 255, 48, 5, 6, 3, 43, 101, 112, 3, 65, 0,
    ];
    bytes.extend([0; 64]);
    format!(
        "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
        STANDARD.encode(bytes)
    )
}

#[test]
fn only_the_same_running_caddy_can_replace_the_public_root() {
    let f = fixture();
    let pem = public_root();
    let input = f.path.join("input");
    fs::write(&input, &pem).unwrap();
    let run = || cmd(&f, "ca").arg("--print").output().unwrap();
    let out = run();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, pem.as_bytes());
    let dir = f.path.join("global/caddy/pki");
    let path = dir.join("caddy-local-authority.crt");
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o644
    );
    fs::write(&path, "prior export").unwrap();
    fs::write(&input, format!("{pem}unexpected payload")).unwrap();
    let invalid = run();
    assert!(!invalid.status.success());
    assert!(invalid.stdout.is_empty());
    assert_eq!(fs::read_to_string(&path).unwrap(), "prior export");
    fs::write(input, pem).unwrap();
    fs::write(f.path.join("replace"), "").unwrap();
    let stale = run();
    assert!(!stale.status.success());
    assert!(stale.stdout.is_empty());
    assert_eq!(fs::read_to_string(path).unwrap(), "prior export");
    assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
    assert!(!f.path.join("replayed").exists());
}

#[test]
#[ignore = "requires a compiled TypeScript reference"]
fn compare_global_clients_and_streams() {
    let f = fixture();
    let path = std::path::PathBuf::from(std::env::var_os("HACK_CLI_REFERENCE").unwrap());
    assert!(path.is_absolute() && path.is_file());
    let home = f.path.join("global");
    let invoke = |exe: &std::path::Path, args: &[&str]| {
        f.command_at(exe)
            .env("HACK_HOME", &home)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["--no-interactive", "global"])
            .args(args)
            .output()
            .unwrap()
    };
    let read = |file: &str| {
        let path = f.path.join(file);
        let calls = fs::read_to_string(&path).unwrap();
        fs::write(path, "").unwrap();
        calls
    };
    for args in [
        &["logs"][..],
        &["logs", "GRAFANA", "--tail", "12", "--no-follow"],
        &["logs", "loki", "--pretty", "--no-follow", "--tail", "8"],
    ] {
        let baseline = invoke(&path, args);
        let expected = read("docker.calls");
        let actual = invoke(&f.binary, args);
        assert_eq!(baseline.status.code(), Some(7), "{baseline:?}");
        assert_eq!(read("docker.calls"), expected);
        assert_eq!(actual.status, baseline.status);
        assert_eq!(
            String::from_utf8_lossy(&actual.stdout),
            String::from_utf8_lossy(&baseline.stdout),
            "{args:?}"
        );
        assert_eq!(
            String::from_utf8_lossy(&actual.stderr),
            String::from_utf8_lossy(&baseline.stderr),
            "{args:?}"
        );
    }
    fs::write(f.path.join("input"), public_root()).unwrap();
    let flags = ["ca", "--print"];
    let baseline = invoke(&path, &flags);
    let actual = invoke(&f.binary, &flags);
    assert!(baseline.status.success() && actual.status.success());
    assert_eq!(baseline.stdout, actual.stdout);
    let flags = ["cert", "*.Dev.EXAMPLE", "::1", "--out", "space here"];
    let baseline = invoke(&path, &flags);
    let expected = read("cert.calls");
    let actual = invoke(&f.binary, &flags);
    assert!(baseline.status.success() && actual.status.success());
    assert_eq!(read("cert.calls"), expected);
    assert!(!f.path.join("replayed").exists());
}

fn observe_fixture() -> Fixture {
    let f = fixture();
    // The deliberately invalid suffix makes both engines report unknown
    // DNS without reading a host resolver, probing loopback or using brew.
    fs::write(
        f.path.join("global/hack.config.json"),
        r#"{"default_domain":"not a domain"}"#,
    )
    .unwrap();
    fs::write(
        f.path.join("global/caddy/docker-compose.yml"),
        "services:\n  caddy:\n    networks:\n      hack-dev:\n        ipv4_address: 172.30.0.2\n",
    )
    .unwrap();
    f.script("docker",r#"
printf '%s\n' "$*" >> "$HOME/status.calls"
case "$1" in
    info)
        test "$2" = --format
        case "$SCENARIO" in
            stopped) exit 1 ;;
            expired) exit 124 ;;
            slow) sleep 12; exit 8 ;;
            *) echo fixture ;;
        esac ;;
    compose)
        test "$4" = ps
        case "$3" in
          */logging/*) printf '%s\n' '{"ID":"bbb","Service":"loki","Name":"logs","Status":"Running"}' ;;
          *)
            case "$SCENARIO" in
                caddy-stopped) echo '{"ID":"ccc","Service":"coredns","Status":"Up 4 seconds","Name":"dns"}'; exit 0 ;;
                paused) echo '{"ID":"aaa","Service":"caddy","Status":"Up 4 seconds (Paused)","Name":"edge"}'; exit 0 ;;
                unhealthy) echo '{"ID":"aaa","Service":"caddy","Status":"Up 4 seconds (unhealthy)","Name":"edge"}'; exit 0 ;;
            esac
            echo '{"ID":"aaa","Service":"caddy","Status":"Up 4 seconds","Name":"edge","Ports":"80/tcp"}'
            if [ "$SCENARIO" = malformed ]; then echo '{invalid}'; fi ;;
        esac ;;
    inspect)
        case "$SCENARIO" in
            short) echo '[]' ;;
            caddy-stopped) echo '[{"Id":"ccc","Name":"/dns","Config":{"Labels":{"com.docker.compose.service":"coredns"}},"State":{"Running":true,"Restarting":false,"Paused":false},"NetworkSettings":{"Networks":{"hack-dev":{"IPAddress":"172.30.0.53"}}}}]' ;;
            partial) echo '[{"Config":{"Labels":{"com.docker.compose.service":"caddy"}}}]' ;;
            *)
                address=172.30.0.2
                if [ "$SCENARIO" = drift ];then address=192.0.2.21;fi
                paused=false
                if [ "$SCENARIO" = paused ];then paused=true;fi
                printf '[{"Id":"aaa","Name":"/edge","Config":{"Labels":{"com.docker.compose.service":"caddy"}},"State":{"Running":true,"Restarting":false,"Paused":%s},"NetworkSettings":{"Networks":{"hack-dev":{"IPAddress":"%s"}}}}]\n' "$paused" "$address"
                ;;
        esac ;;
    network)
        test "$2" = ls
        if [ "$SCENARIO" = missing ];then echo '[]';else echo '[{"Name":"hack-logging"},{"Name":"unrelated"},{"Name":"hack-dev"}]';fi ;;
    ps) printf 'other\t%s/other/logging\n' "$HOME"
        if [ "$SCENARIO" = leftover ];then printf 'local\t%s/logging\n' "$HACK_HOME";fi ;;
    *) echo action >> "$HOME/unwanted";exit 25 ;;
esac
"#);
    f
}
fn observe(f: &Fixture, path: &std::path::Path, scenario: &str) -> serde_json::Value {
    let result = f
        .command_at(path)
        .env("HACK_HOME", f.path.join("global"))
        .env("HACK_RUNTIME_BACKEND", "compose")
        .env("HACK_EXECUTION_MODE", "slim")
        .env("SCENARIO", scenario)
        .args(["global", "status", "--json", "--observe"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert!(!f.path.join("unwanted").exists() && !f.path.join("replayed").exists());
    let mut report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["ok"], true);
    assert_eq!(report["data"]["schema"], "hack.global-status.observe.v1");
    assert!(
        report["data"]
            .as_object_mut()
            .unwrap()
            .remove("generated_at")
            .unwrap()
            .is_string()
    );
    report["data"].clone()
}

#[test]
fn observe_on_a_native_preview_keeps_homes_separate_and_suggests_a_read_only_check() {
    let f = observe_fixture();
    let preview = f.path.join("preview");
    fs::create_dir(&preview).unwrap();
    fs::write(
        preview.join("hack.config.json"),
        r#"{"default_domain":"not a domain","logging":{"enabled":true}}"#,
    )
    .unwrap();
    let result = cmd(&f, "status")
        .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
        .env("HACK_CANDIDATE_DEFAULT", "native")
        .env("HACK_CANDIDATE_CLI_HOME", &preview)
        .env("HACK_CANDIDATE_NATIVE_HOME", f.path.join("runtime"))
        .env("HACK_NATIVE_BINARY", f.path.join("hack-native"))
        .env("SCENARIO", "valid")
        .args(["--json", "--observe"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    let data = &report["data"];
    assert_eq!(data["summary"]["ok"], false);
    assert_eq!(data["proxy_network"]["readable"], false);
    assert_eq!(data["caddy"]["error"], data["proxy_network"]["error"]);
    for service in ["caddy", "logging"] {
        let file = preview.join(service).join("docker-compose.yml");
        let message = data[service]["error"].as_str().unwrap();
        assert!(message.contains(file.to_str().unwrap()));
        assert!(!message.contains("global install"), "{message}");
        assert!(message.contains("Native"));
        assert!(message.contains("HACK_RUNTIME_BACKEND=compose"));
        assert!(!file.exists());
    }
    let calls = fs::read_to_string(f.path.join("status.calls")).unwrap();
    assert!(!calls.lines().any(|line| line.starts_with("compose ")));
    assert!(!f.path.join("replayed").exists());
    assert!(!f.path.join("unwanted").exists());

    let compose = observe(&f, &f.binary, "valid");
    assert_eq!(compose["caddy"]["ok"], true);
    assert_eq!(compose["proxy_network"]["ok"], true);
    fs::remove_file(f.path.join("global/caddy/docker-compose.yml")).unwrap();
    let missing = observe(&f, &f.binary, "valid");
    assert!(
        missing["caddy"]["error"]
            .as_str()
            .unwrap()
            .ends_with("(run: hack global install)")
    );
}

#[test]
fn observe_never_boots_or_upgrades_unknown_evidence_to_healthy() {
    let f = observe_fixture();
    let read = |scenario| observe(&f, &f.binary, scenario);
    let usage = cmd(&f, "status").arg("--observe").output().unwrap();
    assert_eq!(usage.status.code(), Some(2));
    assert!(!f.path.join("status.calls").exists());
    assert_eq!(read("stopped")["summary"]["ok"], false);
    assert_eq!(read("expired")["summary"]["ok"], "unknown");
    assert_eq!(
        fs::read_to_string(f.path.join("status.calls"))
            .unwrap()
            .lines()
            .count(),
        2
    );
    let valid = read("valid");
    for key in [
        "docker_ok",
        "logging_ok",
        "caddy_ok",
        "networks_ok",
        "proxy_network_ok",
    ] {
        assert_eq!(valid["summary"][key], true, "{valid}");
    }
    assert_eq!(valid["summary"]["ok"], "unknown");
    for scenario in ["caddy-stopped", "paused", "unhealthy"] {
        let report = read(scenario);
        assert_eq!(report["summary"]["caddy_ok"], false, "{scenario}");
        assert_eq!(report["summary"]["ok"], false, "{scenario}");
        assert_eq!(report["caddy"]["services"].as_array().unwrap().len(), 1);
        assert!(report["caddy"]["error"].is_null());
    }
    assert_eq!(read("malformed")["caddy"]["ok"], "unknown");
    for scenario in ["malformed", "short", "partial"] {
        assert_eq!(read(scenario)["proxy_network"]["ok"], "unknown");
    }
    let drift = read("drift");
    assert_eq!(drift["summary"]["ok"], false);
    assert_eq!(
        drift["proxy_network"]["issues"][0]["problem"],
        "wrong_address"
    );
    assert_eq!(
        read("missing")["networks"]["missing"],
        serde_json::json!(["hack-dev", "hack-logging"])
    );
    fs::write(
        f.path.join("global/hack.config.json"),
        r#"{"default_domain":"not a domain","logging":{"enabled":false}}"#,
    )
    .unwrap();
    assert_eq!(read("valid")["logging"]["ok"], true);
    let off = read("leftover");
    assert_eq!(off["logging"]["enabled"], false);
    assert_eq!(off["summary"]["ok"], false);
}

#[test]
#[ignore = "requires a compiled TypeScript reference"]
fn compare_full_observe_envelopes_for_partial_and_stopped_stacks() {
    let f = observe_fixture();
    let path = std::path::PathBuf::from(std::env::var_os("HACK_CLI_REFERENCE").unwrap());
    assert!(path.is_absolute() && path.is_file());
    for scenario in [
        "valid",
        "caddy-stopped",
        "paused",
        "unhealthy",
        "stopped",
        "expired",
        "malformed",
        "missing",
        "partial",
        "drift",
        "short",
        "leftover",
    ] {
        if scenario == "leftover" {
            fs::write(
                f.path.join("global/hack.config.json"),
                r#"{"default_domain":"not a domain","logging":{"enabled":false}}"#,
            )
            .unwrap();
        }
        assert_eq!(
            observe(&f, &f.binary, scenario),
            observe(&f, &path, scenario),
            "{scenario}"
        );
    }
}

#[test]
fn missing_stalled_or_interrupted_docker_never_triggers_a_start() {
    use std::{
        process::Stdio,
        thread,
        time::{Duration, Instant},
    };
    let f = observe_fixture();
    let command = || {
        let mut command = cmd(&f, "status");
        command
            .env("HACK_RUNTIME_BACKEND", "compose")
            .env("SCENARIO", "slow")
            .args(["--observe", "--json"]);
        command
    };
    let missing = command()
        .env("PATH", f.path.join("empty"))
        .output()
        .unwrap();
    assert!(missing.status.success(), "{missing:?}");
    let report: serde_json::Value = serde_json::from_slice(&missing.stdout).unwrap();
    assert_eq!(report["data"]["docker"]["state"], "not_installed");
    let calls = f.path.join("status.calls");
    let child = command()
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let limit = Instant::now() + Duration::from_secs(5);
    while !calls.exists() && Instant::now() < limit {
        thread::sleep(Duration::from_millis(8));
    }
    // Only the test-owned CLI. It owns the probe group.
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(143));
    assert!(out.stdout.is_empty());
    let started = Instant::now();
    assert_eq!(observe(&f, &f.binary, "slow")["docker"]["state"], "unknown");
    assert!(started.elapsed() < Duration::from_secs(9));
    assert_eq!(fs::read_to_string(calls).unwrap().lines().count(), 2);
}
