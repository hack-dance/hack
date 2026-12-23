//! One Docker script serves the launcher, the Compose dependency probe
//! and the foreground child. The transcript distinguishes all three.
use super::{
    DOCKER, Fixture, args, calls, cmd,
    internal::{project, stored, trust},
};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::PathBuf,
    process::Command,
    time::{Duration, Instant},
};

const INSPECT: &str = r#"
if test "$1" = compose; then
    case " $* " in
        *" ps --format json "*) case "$REPLY" in
            ps-record) echo 'winner' > "$HACK_HOME/caddy/ingress-addresses.json" ;;
            ps-generation) echo '{"token":"after","settled":true}' > "$HACK_HOME/caddy/ingress-generation.json" ;;
        esac ;;
    esac
else
    test "$PWD" = "$HOME"
    test -z "${HACK_ENV_SECRET_KEY+x}${APP_SETTING+x}"
    if test "$1" = ps; then
        test "$*" = 'ps -a --no-trunc --filter label=com.docker.compose.project --format json'
        echo inventory >> "$HOME/calls"
        printf '{"ID":"fixture","State":"running","Ports":"0.0.0.0:8081->80/tcp, [::]:8081->80/tcp"}\n'
        exit 0
    fi
    test "$1" = inspect
    if test "$2" = --format; then
        test "$4" = fixture
        echo detail >> "$HOME/calls"
        printf '{"Id":"fixture","Config":{"Labels":{"com.docker.compose.project":"shop","com.docker.compose.service":"api","com.docker.compose.project.working_dir":"%s/.hack"}}}\n' "$HOME"
        exit 0
    fi
    test "$#" = 9
    test "$2 $3 $4" = '--type container --format'
    test "$6 $7 $8 $9" = 'hack-dev-proxy-coredns-1 hack-dev-proxy_coredns_1 hack-dev-proxy-caddy-1 hack-dev-proxy_caddy_1'
    test "$5" = "$(cat "$HOME/format")"
    echo inspect >> "$HOME/calls"
    stack="$HACK_HOME/caddy"
    case "$REPLY" in
        generation) echo '{"token":"later","settled":true}' > "$stack/ingress-generation.json" ;;
        compete) echo 'winner' > "$stack/ingress-addresses.json" ;;
        replace) mv "$stack" "$stack.before"; cp -R "$stack.before" "$stack" ;;
        config) echo '{"currentContext":"second"}' > "$HOME/.docker/config.json" ;;
        edit) for f in "$HACK_HOME"/compose-overrides/*/@base.yml; do echo winner > "$f";done ;;
        cancel) echo $$ > "$HOME/ready"; exec sleep 20 ;;
        gone) echo 'Error: No such object: foo' >&2; echo 'No Such Container: bar' >&2; exit 1 ;;
        failed) echo 'No such container: foo' >&2;echo 'synthetic transport error' >&2;exit 1 ;;
        empty) exit 0 ;;
        overflow) dd if=/dev/zero bs=65536 count=40 2>/dev/null; exit 1 ;;
    esac
    cat "$HOME/inspect"
    exit 1
fi
"#;

fn listing(f: &Fixture, caddy: Option<&str>) {
    let mut listing = String::new();
    for (project, service, running, ip) in [
        ("other", "coredns", true, "192.0.2.99"),
        ("hack-dev-proxy", "caddy", false, "192.0.2.99"),
        ("hack-dev-proxy", "db", true, "192.0.2.99"),
        ("hack-dev-proxy", "coredns", true, "192.0.2.53"),
        ("hack-dev-proxy", "coredns", true, "192.0.2.99"),
        ("hack-dev-proxy", "caddy", true, caddy.unwrap_or("")),
    ] {
        let net = json!({"other":{"IPAddress":"192.0.2.88"},"hack-dev":{"IPAddress":ip}});
        listing.push_str(&format!(
            "{project}\t{service}\t{running}\tid-{service}\tstart\t{net}\n"
        ));
    }
    fs::write(f.path.join("inspect"), listing).unwrap();
}

fn installed() -> Fixture {
    let f = project();
    fs::create_dir_all(f.path.join("state/caddy")).unwrap();
    fs::write(
        f.path.join("state/caddy/docker-compose.yml"),
        "services: {}\n",
    )
    .unwrap();
    fs::write(
        f.path.join(".hack/hack.config.json"),
        r#"{"name":"shop","dev_host":"shop.hack.local","internal":{"tls":false}}"#,
    )
    .unwrap();
    fs::write(f.path.join("format"),r#"{{index .Config.Labels "com.docker.compose.project"}}	{{index .Config.Labels "com.docker.compose.service"}}	{{.State.Running}}	{{.Id}}	{{.State.StartedAt}}	{{json .NetworkSettings.Networks}}"#).unwrap();
    f.script("docker", &format!("{INSPECT}\n{DOCKER}"));
    listing(&f, Some("192.0.2.3"));
    f
}

fn record(f: &Fixture) -> PathBuf {
    f.path.join("state/caddy/ingress-addresses.json")
}
fn doc(f: &Fixture) -> Value {
    serde_json::from_slice(&fs::read(record(f)).unwrap()).unwrap()
}
fn invoke(f: &Fixture, mode: &str, reply: &str) -> Command {
    let mut c = cmd(f, mode);
    c.env("REPLY", reply).arg("api");
    c
}
fn warm(f: &Fixture) -> PathBuf {
    let first = invoke(f, "0", "ok").output().unwrap();
    assert!(first.status.success(), "{first:?}");
    assert_eq!(first.stderr, b"child stderr\n");
    calls(f, "inspect\nps\nrun\n");
    fs::remove_file(f.path.join("calls")).unwrap();
    stored(f, "@base")
}

#[test]
fn cold_then_cached_read_keeps_the_launcher_separate_from_the_project_environment() {
    let f = installed();
    fs::write(f.path.join(".hack/hack.env.default.yaml"),"version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    APP_SETTING: yes-value\n    HACK_CADDY_IP: 192.0.2.42\n").unwrap();
    let path = warm(&f);
    let before = record(&f).metadata().unwrap();
    let contents = fs::read_to_string(&path).unwrap();
    assert!(contents.contains("192.0.2.53") && contents.contains("192.0.2.3"));
    assert!(!contents.contains("192.0.2.42") && !contents.contains("192.0.2.99"));
    let r = doc(&f);
    assert_eq!(
        r,
        json!({"schema":1,"generation":"","engine":"context:default",
         "coreDns":"192.0.2.53","caddy":"192.0.2.3","containers":{
         "coredns":{"id":"id-coredns","startedAt":"start"},
         "caddy":{"id":"id-caddy","startedAt":"start"}},"recordedAt":r["recordedAt"]})
    );
    assert_eq!(r["recordedAt"].as_str().unwrap().len(), 24);
    let out = invoke(&f, "0", "gone").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(before.ino(), record(&f).metadata().unwrap().ino());
    assert_eq!(fs::read_to_string(path).unwrap(), contents);
    calls(&f, "ps\nrun\n");
}

#[test]
fn only_a_settled_generation_and_matching_launcher_engine_can_use_the_pair() {
    let f = installed();
    let path = warm(&f);
    let generation = f.path.join("state/caddy/ingress-generation.json");
    fs::create_dir(f.path.join(".docker")).unwrap();
    fs::write(
        f.path.join(".docker/config.json"),
        r#"{"currentContext":"from-file"}"#,
    )
    .unwrap();
    fs::set_permissions(record(&f), fs::Permissions::from_mode(0o600)).unwrap();
    for (raw, expected, probe) in [
        ("bad", "unreadable", true),
        (r#"{"token":"a","settled":false}"#, "a", true),
        (r#"{"token":"a","settled":false}"#, "a", true),
        (r#"{"token":"b","settled":true}"#, "b", true),
        (r#"{"token":"b","settled":true}"#, "b", false),
    ] {
        fs::write(&generation, raw).unwrap();
        let out = invoke(&f, "0", "ok").output().unwrap();
        assert!(out.status.success(), "{raw} {out:?}");
        calls(
            &f,
            if probe {
                "inspect\nps\nrun\n"
            } else {
                "ps\nrun\n"
            },
        );
        fs::remove_file(f.path.join("calls")).unwrap();
        assert_eq!(doc(&f)["engine"], "context:from-file");
        assert_eq!(doc(&f)["generation"], expected);
    }
    for (host, engine) in [
        ("", "context:desktop"),
        (" unix:///fixture.sock ", "host:unix:///fixture.sock"),
    ] {
        let out = invoke(&f, "0", "ok")
            .env("DOCKER_HOST", host)
            .env("DOCKER_CONTEXT", " desktop ")
            .env("HACK_CADDY_IP", "192.0.2.8")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(doc(&f)["engine"], engine);
        assert_eq!(doc(&f)["caddy"], "192.0.2.3");
        assert!(fs::read_to_string(&path).unwrap().contains("192.0.2.8"));
        assert_eq!(record(&f).metadata().unwrap().mode() & 0o777, 0o600);
    }
    calls(&f, "inspect\nps\nrun\ninspect\nps\nrun\n");
}

#[test]
fn one_failed_run_can_refresh_the_next_but_cannot_run_twice() {
    for changed in [true, false] {
        let f = installed();
        let path = warm(&f);
        let original = fs::metadata(&path).unwrap().ino();
        if changed {
            listing(&f, Some("192.0.2.4"));
        }
        let out = invoke(&f, "23", "ok").output().unwrap();
        assert_eq!(out.status.code(), Some(23), "{out:?}");
        assert_eq!(out.stdout, b"ran\0");
        assert_eq!(
            String::from_utf8_lossy(&out.stderr).contains("address changed"),
            changed
        );
        let expected = if changed { "192.0.2.4" } else { "192.0.2.3" };
        assert_eq!(doc(&f)["caddy"], expected);
        assert!(fs::read_to_string(&path).unwrap().contains(expected));
        assert_eq!(fs::metadata(&path).unwrap().ino() != original, changed);
        let next = invoke(&f, "0", "gone").output().unwrap();
        assert!(next.status.success());
        calls(&f, "ps\nrun\ninspect\nps\nrun\n");
    }
}

#[test]
fn partial_reply_invalidates_a_pair_even_if_only_one_address_is_needed() {
    let f = installed();
    let path = warm(&f);
    listing(&f, None);
    let out = invoke(&f, "32", "ok")
        .env("HACK_CADDY_IP", "192.0.2.7")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(32));
    assert!(!record(&f).exists());
    assert!(fs::read_to_string(&path).unwrap().contains("192.0.2.7"));
    assert_eq!(out.stderr, b"child stderr\n");
    let next = invoke(&f, "19", "ok").output().unwrap();
    assert_eq!(next.status.code(), Some(19));
    let contents = fs::read_to_string(path).unwrap();
    assert!(!contents.contains("extra_hosts") && contents.contains("192.0.2.53"));
    assert!(String::from_utf8_lossy(&next.stderr).contains("Caddy is not reachable"));
    calls(&f, "ps\nrun\ninspect\ninspect\nps\nrun\n");
}

#[test]
fn transport_failure_does_not_prove_absence_and_changed_addresses_update_only_the_next_run() {
    for mode in ["failed", "gone", "empty"] {
        let f = installed();
        let path = warm(&f);
        let before = fs::read(record(&f)).unwrap();
        let out = invoke(&f, "7", mode).output().unwrap();
        assert_eq!(out.status.code(), Some(7), "{mode} {out:?}");
        assert_eq!(out.stdout, b"ran\0");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("Reach api directly at 127.0.0.1:8081, [::1]:8081."));
        assert!(!stderr.contains("synthetic") && stderr.contains("address changed"));
        assert!(!path.exists());
        if mode == "failed" {
            assert_eq!(fs::read(record(&f)).unwrap(), before);
        } else {
            assert!(!record(&f).exists());
        }
        calls(&f, "ps\nrun\ninspect\ninventory\ndetail\n");
    }
}

#[test]
fn no_override_after_inspection_uses_the_matching_command_for_both_dependency_paths() {
    for (lines, skip) in [("", false), (super::LISTING, true)] {
        let f = installed();
        fs::write(f.path.join("result"), lines).unwrap();
        let out = invoke(&f, "67", "gone").output().unwrap();
        assert_eq!(out.status.code(), Some(67), "{out:?}");
        assert!(!record(&f).exists() && !f.path.join("state/compose-overrides").exists());
        let argv = args(&f);
        assert_eq!(argv.iter().filter(|a| *a == "-f").count(), 2);
        assert_eq!(argv.iter().any(|a| a == "--no-deps"), skip);
        calls(&f, "inspect\nps\nrun\n");
    }
}

#[test]
fn generation_engine_or_record_drift_during_inspect_preserves_the_winner_without_dispatch() {
    for action in ["generation", "compete", "replace", "config", "overflow"] {
        let f = installed();
        fs::create_dir(f.path.join(".docker")).unwrap();
        let out = invoke(&f, "0", action).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{action} {out:?}");
        assert!(out.stdout.is_empty() && !f.path.join("state/compose-overrides").exists());
        assert!(!f.path.join(".hack/.internal").exists());
        if action == "compete" {
            assert_eq!(fs::read(record(&f)).unwrap(), b"winner\n");
        } else {
            assert!(!record(&f).exists());
        }
        calls(&f, "inspect\n");
    }
}

#[test]
fn a_failed_refresh_preserves_child_status_stdout_and_any_competing_update() {
    for action in ["compete", "generation", "edit", "overflow"] {
        let f = installed();
        let path = warm(&f);
        listing(&f, Some("192.0.2.4"));
        let out = invoke(&f, "57", action).output().unwrap();
        assert_eq!(out.status.code(), Some(57), "{action} {out:?}");
        assert_eq!(out.stdout, b"ran\0");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("could not check the recorded proxy")
        );
        if action == "edit" {
            assert_eq!(fs::read(path).unwrap(), b"winner\n");
        } else {
            assert!(fs::read_to_string(path).unwrap().contains("192.0.2.3"));
        }
        if action == "compete" {
            assert_eq!(fs::read(record(&f)).unwrap(), b"winner\n");
        } else {
            assert_eq!(doc(&f)["caddy"], "192.0.2.3");
        }
        calls(&f, "ps\nrun\ninspect\n");
    }
}

#[test]
fn tls_only_never_inspects_ahead_of_dispatch_and_checks_once_after_failure() {
    let f = installed();
    trust(&f, true);
    fs::write(
        f.path.join(".hack/hack.config.json"),
        r#"{"internal":{"dns":false}}"#,
    )
    .unwrap();
    for (status, reply) in [("0", "gone"), ("8", "ok"), ("11", "gone")] {
        let out = invoke(&f, status, reply).output().unwrap();
        assert_eq!(out.status.code(), Some(status.parse().unwrap()), "{out:?}");
        let path = stored(&f, "@base");
        let body = fs::read_to_string(path).unwrap();
        assert!(body.contains("volumes:") && !body.contains("dns:"));
        assert_eq!(
            String::from_utf8_lossy(&out.stderr).contains("address changed"),
            status == "11"
        );
    }
    calls(&f, "ps\nrun\nps\nrun\ninspect\nps\nrun\ninspect\n");
}

#[test]
fn redirected_cache_files_are_untouched_before_the_first_notice_or_write() {
    for name in ["ingress-addresses.json", "ingress-generation.json"] {
        let f = installed();
        let outside = f.path.join("outside");
        fs::write(&outside, "untouched").unwrap();
        symlink(&outside, f.path.join("state/caddy").join(name)).unwrap();
        let out = cmd(&f, "0")
            .args(["--branch", "copy", "api"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(42), "{name} {out:?}");
        assert!(out.stdout.is_empty() && out.stderr.is_empty());
        assert_eq!(fs::read(outside).unwrap(), b"untouched");
        assert!(!f.path.join(".hack/.internal").exists() && !f.path.join("calls").exists());
    }
}

#[test]
fn cancelling_the_cold_probe_reaps_the_child_and_publishes_nothing() {
    let f = installed();
    let mut child = invoke(&f, "0", "cancel").spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    let pid = loop {
        if let Ok(text) = fs::read_to_string(f.path.join("ready"))
            && let Ok(pid) = text.trim().parse::<i32>()
        {
            break pid;
        }
        assert!(child.try_wait().unwrap().is_none() && Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(pid > 1);
    // SAFETY: the test owns the still-unreaped CLI.
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
    assert_eq!(child.wait().unwrap().code(), Some(143));
    // SAFETY: signal zero only checks the fixture process for existence.
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
    assert!(!record(&f).exists() && !f.path.join("state/compose-overrides").exists());
    calls(&f, "inspect\n");
}

#[test]
fn a_generation_change_or_newer_record_during_the_dependency_check_prevents_run() {
    for action in ["ps-record", "ps-generation"] {
        let f = installed();
        let path = warm(&f);
        let before = fs::read(&path).unwrap();
        let out = invoke(&f, "0", action).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{action} {out:?}");
        assert!(out.stdout.is_empty());
        assert_eq!(fs::read(path).unwrap(), before);
        if action == "ps-record" {
            assert_eq!(fs::read(record(&f)).unwrap(), b"winner\n");
        }
        calls(&f, "ps\n");
    }
}

#[test]
fn incomplete_identities_and_unsupported_record_versions_force_a_single_read() {
    let f = installed();
    warm(&f);
    for (key, value) in [
        ("/schema", json!(2)),
        ("/containers/coredns/startedAt", json!("")),
        ("/containers/caddy/id", Value::Null),
        ("/recordedAt", json!("")),
        ("/generation", json!(42)),
    ] {
        let mut v = doc(&f);
        *v.pointer_mut(key).unwrap() = value;
        fs::write(record(&f), v.to_string()).unwrap();
        let out = invoke(&f, "9", "ok").output().unwrap();
        assert_eq!(out.status.code(), Some(9), "{key} {out:?}");
        assert_eq!(out.stderr, b"child stderr\n");
        calls(&f, "inspect\nps\nrun\n");
        fs::remove_file(f.path.join("calls")).unwrap();
    }
}

#[test]
fn alias_only_runs_check_for_a_stack_change_only_after_failure() {
    let f = installed();
    fs::write(
        f.path.join(".hack/hack.config.json"),
        r#"{"internal":{"dns":false,"tls":false,"extra_hosts":{"alias.test":"host-gateway"}}}"#,
    )
    .unwrap();
    for (status, reply) in [("0", "gone"), ("7", "ok"), ("9", "gone")] {
        let out = invoke(&f, status, reply).output().unwrap();
        assert_eq!(out.status.code(), Some(status.parse().unwrap()), "{out:?}");
        let text = fs::read_to_string(stored(&f, "@base")).unwrap();
        assert!(text.contains("alias.test: host-gateway"));
        assert!(!text.contains("dns:") && !text.contains("volumes:"));
        assert_eq!(
            String::from_utf8_lossy(&out.stderr).contains("address changed"),
            status == "9"
        );
    }
    calls(&f, "ps\nrun\nps\nrun\ninspect\nps\nrun\ninspect\n");
}
