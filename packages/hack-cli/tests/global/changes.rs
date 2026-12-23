use super::{Fixture, cmd, fixture, pty::Pty};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn setup() -> Fixture {
    let f = fixture();
    f.script(
        "docker",
        r#"
test -z "${HACK_ENV_SECRET_KEY+x}"
printf '%s\n' "$*" >> "$HOME/ops"
case "$1" in
info)
  if test -e "$HOME/changed"; then echo second-id;else echo first-id;fi ;;
context) echo example ;;
volume) test "$2" = ls; if test -f "$HOME/orphans";then cat "$HOME/orphans";fi ;;
compose)
  test "$2" = -f
  test "$PWD" = "$(dirname "$3")"
  test "$4" = down
  if test "$#" -gt 4;then
    test "$PWD" = "$HOME/global/logging"
    test "$DOCKER_CONTEXT" = example
    test "$5" = -v && test "$6" = --remove-orphans
    touch "$HOME/reset"
    exit "${RESET_CODE:-0}"
  fi
  if test "$PWD" = "$HOME/global/caddy";then
    test -s ingress-change.lock
    grep -q '"settled":false' ingress-generation.json
    cp ingress-generation.json "$HOME/active"
    if test -f "$HOME/stall";then
      touch "$HOME/waiting"
      exec sleep 12
    fi
    if test -f "$HOME/takeover";then
      mv "$HOME/takeover" ingress-generation.json
    fi
    exit "${PROXY_CODE:-0}"
  fi
  exit "${LOG_CODE:-0}" ;;
*) exit 99 ;;
esac
"#,
    );
    f
}
fn ops(f: &Fixture) -> String {
    fs::read_to_string(f.path.join("ops")).unwrap()
}
fn generation(path: PathBuf) -> serde_json::Value {
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn down_serializes_proxy_changes_and_preserves_the_first_failure() {
    let f = setup();
    let root = f.path.join("global/caddy");
    for (logging, proxy, expected) in [(0, 0, 0), (0, 7, 7), (3, 5, 3)] {
        fs::write(f.path.join("ops"), "").unwrap();
        let out = cmd(&f, "down")
            .env("LOG_CODE", logging.to_string())
            .env("PROXY_CODE", proxy.to_string())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(expected), "{out:?}");
        assert_eq!(out.stdout == b"Global infra is down\n", expected == 0);
        let calls = ops(&f);
        assert_eq!(calls.lines().count(), 3, "{calls}");
        assert!(
            calls
                .lines()
                .nth(1)
                .unwrap()
                .ends_with("logging/docker-compose.yml down")
        );
        assert!(
            calls
                .lines()
                .nth(2)
                .unwrap()
                .ends_with("caddy/docker-compose.yml down")
        );
        let before = generation(f.path.join("active"));
        let after = generation(root.join("ingress-generation.json"));
        assert_eq!(before["settled"], false);
        assert_eq!(after["settled"], true);
        assert_ne!(before["token"], after["token"]);
        assert!(!root.join("ingress-change.lock").exists());
    }
    fs::write(f.path.join("takeover"), "newer").unwrap();
    assert!(!cmd(&f, "down").status().unwrap().success());
    assert_eq!(
        fs::read_to_string(root.join("ingress-generation.json")).unwrap(),
        "newer"
    );
    assert!(!f.path.join("replayed").exists());
}

#[test]
fn remote_bridge_defers_before_either_stack_is_changed() {
    let f = setup();
    fs::write(
        f.path.join("global/caddy/docker-compose.remote-routes.yml"),
        "",
    )
    .unwrap();
    assert_eq!(cmd(&f, "down").status().unwrap().code(), Some(42));
    assert!(!f.path.join("ops").exists());
}

fn reset(f: &Fixture) -> Pty {
    let mut p = Pty::spawn(
        f.cmd()
            .env("HACK_HOME", f.path.join("global"))
            .args(["global", "logs-reset"]),
    );
    p.until(|p| p.sent("Continue?"));
    p
}

#[test]
fn reset_requires_fresh_evidence_and_an_explicit_answer() {
    let f = setup();
    assert!(cmd(&f, "logs-reset").status().unwrap().success());
    for (key, expected) in [(b'\r', 0), (b'n', 0), (3, 130)] {
        let mut p = reset(&f);
        p.send(&[key]);
        p.expect_exit(expected);
    }
    for file in [
        "changed",
        "global/logging/.env",
        "global/logging/docker-compose.yml",
    ] {
        let mut p = reset(&f);
        fs::write(f.path.join(file), "changed").unwrap();
        p.send(b"y");
        p.expect_exit(1);
        assert!(p.sent("Nothing was reset."));
    }
    assert!(!ops(&f).contains("compose "));
    let mut p = reset(&f);
    p.send(b"y");
    p.expect_exit(0);
    assert!(p.sent("Logs wiped"));
    assert!(f.path.join("reset").exists());
    assert_eq!(ops(&f).matches("down -v --remove-orphans").count(), 1);
    assert!(!f.path.join("replayed").exists());
}

#[test]
fn orphan_reports_cannot_render_arbitrary_shell_fragments() {
    let f = setup();
    fs::remove_dir_all(f.path.join("global/logging")).unwrap();
    fs::write(f.path.join("orphans"), "bad;echo\n--force").unwrap();
    let out = cmd(&f, "logs-reset").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("invalid volume name"));
    assert!(!ops(&f).contains("volume rm"));
}

#[test]
#[ignore = "requires the TypeScript reference"]
fn compare_stack_shutdown_reset_and_disabled_logging() {
    let f = setup();
    let ts = PathBuf::from(std::env::var_os("HACK_CLI_REFERENCE").unwrap());
    let run = |path: &Path, action: &str| {
        fs::write(f.path.join("ops"), "").unwrap();
        let out = f
            .command_at(path)
            .env("HACK_HOME", f.path.join("global"))
            .args(["--no-interactive", "global", action])
            .output()
            .unwrap();
        (
            out.status,
            String::from_utf8(out.stdout).unwrap(),
            String::from_utf8(out.stderr).unwrap(),
            ops(&f),
        )
    };
    let compare = |action: &str| {
        let expected = run(&ts, action);
        assert_eq!(run(&f.binary, action), expected, "{action}");
    };
    if cfg!(target_os = "linux") {
        compare("authorize")
    }
    compare("down");
    if cfg!(target_os = "linux") {
        let file = f.path.join("global/hack.config.json");
        for (config, problem) in [
            (
                r#"{"default_domain":"bad input"}"#,
                "default_domain must be a valid domain suffix",
            ),
            (
                r#"{"default_domain":7}"#,
                "default_domain must be a domain string",
            ),
        ] {
            fs::write(&file, config).unwrap();
            let expected = run(&ts, "down");
            let actual = run(&f.binary, "down");
            assert_eq!(expected.0.code(), Some(1));
            assert_eq!(actual.0, expected.0);
            assert_eq!(actual.3, expected.3);
            for (_, out, err, _) in [expected, actual] {
                assert!(!out.contains("Global infra is down"));
                assert!(err.contains(problem), "{err}");
            }
        }
        fs::remove_file(file).unwrap();
    }

    compare("logs-reset");
    fs::remove_file(f.path.join("global/logging/docker-compose.yml")).unwrap();
    compare("logs-reset");
    fs::remove_dir(f.path.join("global/logging")).unwrap();
    compare("logs-reset");
    fs::write(f.path.join("orphans"), "hack-logging_loki\n").unwrap();
    compare("logs-reset");
    fs::write(
        f.path.join("orphans"),
        "hack-logging_loki\nhack-logging_alloy\n",
    )
    .unwrap();
    compare("logs-reset");
    assert!(!f.path.join("replayed").exists());
}

#[test]
fn cancellation_during_proxy_shutdown_settles_only_our_claim() {
    use std::{
        thread,
        time::{Duration, Instant},
    };
    let f = setup();
    fs::write(f.path.join("stall"), "").unwrap();
    let root = f.path.join("global/caddy");
    let mut child = cmd(&f, "down").spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !f.path.join("waiting").exists() {
        assert!(Instant::now() < deadline, "proxy fixture did not start");
        thread::sleep(Duration::from_millis(10));
    }
    // SAFETY: this PID is our unreaped CLI child.
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
    assert_eq!(child.wait().unwrap().code(), Some(143));
    assert_eq!(
        generation(root.join("ingress-generation.json"))["settled"],
        true
    );
    assert!(!root.join("ingress-change.lock").exists());
    assert_eq!(ops(&f).matches("caddy/docker-compose.yml down").count(), 1);
    assert!(!f.path.join("replayed").exists());
}
