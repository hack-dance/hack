//! A desktop key selects one exact copy. A successful command alone does
//! not establish which checkout or Docker client was used.
mod common;
#[path = "common/launch.rs"]
mod evidence;

use common::Fixture;
use evidence::{launch_with_endpoint, state};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

const DOCKER: &str = r#"
test "$PWD" = "$HOME/.hack"
echo "$*" >> "$HOME/calls"
if test "$1" != compose || test "$4" != --project-directory; then
    test -z "$(printenv APP_ONLY HACK_HOME DEMO || true)"
    test "$PATH" = "$HOME:/usr/bin:/bin"
fi
case " $* " in
  " info --format {{.ID}} ")
    cat "$HOME/id"
    exit 0 ;;
  *" ps --all --no-trunc "*)
    echo listing-diagnostic >&2
    cat "$HOME/list"
    if test -e "$HOME/modify"; then /bin/sh "$HOME/modify"; fi
    exit "$(cat "$HOME/code")" ;;
  *" ps --format json "*) echo '[]'; exit 0 ;;
  *" logs "*) echo 'shop-api-1 | observed'; exit 0 ;;
  *" exec "*)
    test "$APP_ONLY" = caller
    echo ran
    exit "$(cat "$HOME/child")" ;;
  *) exit 97 ;;
esac
"#;

fn setup() -> Fixture {
    let f = Fixture::new();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "name: shop\nservices:\n  api:\n    image: scratch\n  worker:\n    image: scratch\n",
    )
    .unwrap();
    for (name, data) in [
        ("list", "[]"),
        ("code", "0"),
        ("child", "23"),
        ("id", "fixture-daemon\n"),
    ] {
        fs::write(f.path.join(name), data).unwrap();
    }
    f.script("docker", DOCKER);
    f.script(
        "hack-cli-compat",
        r#"echo transfer >> "$HOME/calls"; exit 42"#,
    );
    f
}

fn saved(f: &Fixture) -> Value {
    let mut entry = launch_with_endpoint(f, "default", json!("unix:///var/run/docker.sock"));
    entry["composeProject"] = json!("shop");
    entry["launchComposeBase"] = json!("shop");
    entry["launchBranch"] = Value::Null;
    entry
}

fn cmd(f: &Fixture, verb: &str, name: &str) -> Command {
    fs::write(f.path.join("calls"), "").unwrap();
    let mut c = f.cmd();
    c.env("HACK_HOME", f.path.join("state"))
        .env("APP_ONLY", "caller")
        .args([verb, "--expect-compose-project", name]);
    c
}

fn request(f: &Fixture, verb: &str) -> Command {
    let mut c = cmd(f, verb, "shop");
    if verb == "exec" {
        c.args(["api", "tool", "--help"]);
    } else {
        c.args(["--json", "api"]);
    }
    c
}

fn calls(f: &Fixture) -> Vec<String> {
    fs::read_to_string(f.path.join("calls"))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn listing(f: &Fixture, rows: Value) {
    fs::write(f.path.join("list"), rows.to_string()).unwrap();
}

fn row(service: &str, owner: &std::path::Path) -> Value {
    json!({"ID":"abc","Service":service,"State":"exited",
           "Labels":{"com.docker.compose.project.working_dir":owner}})
}

fn error(out: &Output, verb: &str, code: &str) -> String {
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let message = if verb == "logs" {
        assert!(out.stderr.is_empty());
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["ok"], false);
        assert_eq!(v["error"]["code"], code);
        v["error"]["message"].as_str().unwrap().to_owned()
    } else {
        assert!(out.stdout.is_empty());
        let stderr = String::from_utf8(out.stderr.clone()).unwrap();
        if code == "E_USAGE" {
            assert!(stderr.ends_with("See `hack exec --help` for usage.\n"));
        } else {
            assert!(stderr.contains(code), "{stderr}");
        }
        stderr
    };
    assert!(!message.contains("listing-diagnostic"));
    message
}

#[test]
fn pinned_logs_bracket_the_label_listing_and_resolve_checkout_aliases() {
    let f = setup();
    let alias = f.path.join("alias,one");
    symlink(f.path.join(".hack"), &alias).unwrap();
    let mut selected = row("api", &alias);
    selected["Labels"] = json!(format!(
        "com.docker.compose.project.working_dir=/old,com.docker.compose.project.working_dir={},com.docker.compose.oneoff=False",
        alias.display()
    ));
    let mut one_off = row("api", &f.path);
    one_off["Labels"]["com.docker.compose.oneoff"] = json!("TrUe");
    listing(&f, json!([selected, one_off, row("worker", &f.path)]));
    state(&f, &[saved(&f)]);
    let out = request(&f, "logs")
        .env(
            "PATH",
            format!(".:relative:{}:/usr/bin:/bin", f.path.display()),
        )
        .env("HACK_CANDIDATE_DEFAULT", "native")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8(out.stdout).unwrap().contains("observed"));
    assert!(out.stderr.is_empty());
    let protocol: Value = serde_json::from_str(include_str!("../docker.json")).unwrap();
    let format = protocol["containerList"].as_str().unwrap();
    let info = "info --format {{.ID}}";
    assert_eq!(
        calls(&f),
        [
            info,
            &format!(
                "ps --all --no-trunc --filter label=com.docker.compose.project=shop --format {format}"
            ),
            info,
            "compose -p shop logs --tail 200 --timestamps --no-color api"
        ]
    );
}

#[test]
fn pinned_exec_uses_the_same_files_and_profiles_and_explains_exit_one_once() {
    let f = setup();
    let dir = f.path.join(".hack");
    state(&f, &[saved(&f)]);
    let file = dir.join(".internal/compose.runtime.override.yml");
    fs::write(&file, "services:\n  api: {}\n").unwrap();
    let dir = dir.display();
    let common = format!(
        "compose -p shop --project-directory {dir} -f {dir}/docker-compose.yml -f {} --profile dev --profile web",
        file.display()
    );
    let base = [
        "info --format {{.ID}}".to_owned(),
        format!("{common} ps --all --no-trunc --format json"),
        format!("{common} exec -T -w /srv api tool --help"),
    ];
    for status in [23, 1] {
        fs::write(f.path.join("child"), status.to_string()).unwrap();
        let out = cmd(&f, "exec", "shop")
            .args([
                "--profile",
                "dev,web,dev",
                "--workdir",
                "/srv",
                "api",
                "tool",
                "--help",
            ])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(status), "{out:?}");
        assert_eq!(out.stdout, b"ran\n");
        let mut expected = base.to_vec();
        if status == 1 {
            assert!(
                String::from_utf8(out.stderr)
                    .unwrap()
                    .contains("is not running")
            );
            expected.push(format!("{common} ps --format json"));
        } else {
            assert!(out.stderr.is_empty());
        }
        assert_eq!(calls(&f), expected);
    }
}

#[test]
fn incomplete_or_foreign_listings_cannot_start_a_stream_or_command() {
    let f = setup();
    let own = row("api", &f.path.join(".hack"));
    let foreign = row("api", &f.path);
    for verb in ["logs", "exec"] {
        for (data, expected) in [
            (format!("{own}\n{foreign}\n"), "do not all belong"),
            (
                format!("[{own},{{\"ID\":\"x\",\"State\":\"running\",\"Service\":\"api\"}}]"),
                "do not all belong",
            ),
            (
                format!("{own}\n{{\"Service\":\"worker\"}}"),
                "unexpected entry",
            ),
            (format!("{own}\ninvalid"), "unreadable line"),
            ("[broken".into(), "unreadable output"),
        ] {
            fs::write(f.path.join("list"), data).unwrap();
            let out = request(&f, verb).output().unwrap();
            assert!(error(&out, verb, "E_COMPOSE_FAILED").contains(expected));
            let calls = calls(&f);
            assert_eq!(calls.len(), 1);
            assert!(calls[0].contains("ps --all --no-trunc"));
        }
    }
    listing(&f, json!([row("worker", &f.path)]));
    let out = cmd(&f, "logs", "shop").arg("--json").output().unwrap();
    assert!(error(&out, "logs", "E_COMPOSE_FAILED").contains("read logs for this copy"));
}

#[test]
fn failed_listings_are_not_empty_or_retried_and_daemon_change_wins() {
    let f = setup();
    state(&f, &[saved(&f)]);
    for (verb, expected, count) in [
        ("exec", "docker compose ps timed out", 2),
        ("logs", "docker ps failed (exit 124)", 3),
    ] {
        fs::write(f.path.join("code"), "124").unwrap();
        let out = request(&f, verb).output().unwrap();
        assert!(error(&out, verb, "E_COMPOSE_FAILED").contains(expected));
        assert_eq!(calls(&f).len(), count);
    }
    fs::write(f.path.join("modify"), r#"echo replacement > "$HOME/id""#).unwrap();
    let out = request(&f, "logs").output().unwrap();
    assert!(error(&out, "logs", "E_USAGE").contains("different Docker daemon"));
    assert_eq!(calls(&f).len(), 3);
}

#[test]
fn stale_keys_and_unverified_engines_refuse_before_any_listing() {
    let f = setup();
    for (verb, args) in [
        ("exec", &["api", "tool"][..]),
        ("logs", &["--json", "api"][..]),
    ] {
        let mut entry = saved(&f);
        entry["dockerDaemonIdentityState"] = json!("unverified");
        state(&f, &[entry]);
        let out = cmd(&f, verb, "before").args(args).output().unwrap();
        assert!(error(&out, verb, "E_COMPOSE_FAILED").contains("desktop listing"));
        assert!(calls(&f).is_empty());
        let out = request(&f, verb).output().unwrap();
        assert!(error(&out, verb, "E_USAGE").contains("could not be verified"));
        assert!(calls(&f).is_empty());
        let out = request(&f, verb)
            .env("DOCKER_CONTEXT", "changed")
            .output()
            .unwrap();
        assert!(error(&out, verb, "E_USAGE").contains("different Docker connection"));
        assert!(calls(&f).is_empty());
    }
    let out = cmd(&f, "logs", "before")
        .args(["--since", "3m", "api"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(42));
    assert_eq!(calls(&f), ["transfer"]);
}

#[test]
fn dynamic_selection_and_unresolved_executable_defer_before_observation() {
    let f = setup();
    for verb in ["exec", "logs"] {
        for (key, value) in [
            ("COMPOSE_PROJECT_NAME", "override"),
            ("COMPOSE_ENV_FILES", "custom.env"),
            ("PATH", ""),
        ] {
            let out = request(&f, verb).env(key, value).output().unwrap();
            assert_eq!(out.status.code(), Some(42), "{verb} {key} {out:?}");
            assert_eq!(calls(&f), ["transfer"]);
        }
    }
    fs::write(f.path.join(".hack/.env"), "COMPOSE_PROJECT_NAME=fromfile\n").unwrap();
    for verb in ["exec", "logs"] {
        let out = request(&f, verb).output().unwrap();
        assert_eq!(out.status.code(), Some(42));
        assert_eq!(calls(&f), ["transfer"]);
    }
}

#[test]
fn launch_or_checkout_drift_after_a_probe_never_transfers_or_dispatches() {
    for change in [
        r#"echo '{"entries":[]}' > .internal/runtime-state.json"#,
        r#"echo 'name: other' > docker-compose.yml"#,
        r#"echo 'DEMO=updated' > .env"#,
    ] {
        for verb in ["exec", "logs"] {
            let f = setup();
            state(&f, &[saved(&f)]);
            fs::write(f.path.join("modify"), change).unwrap();
            let out = request(&f, verb).output().unwrap();
            assert!(error(&out, verb, "E_COMPOSE_FAILED").contains("desktop listing"));
            let seen = calls(&f);
            assert_eq!(seen.len(), if verb == "logs" { 3 } else { 2 });
            assert!(seen[1].contains("ps --all --no-trunc"));
        }
    }
}

#[test]
fn pinned_branch_process_logs_still_require_a_complete_daemon_listing() {
    let f = setup();
    let root = f.path.join(".hack/.internal/lifecycle");
    fs::create_dir_all(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let time = "2026-01-02T03:04:05.123Z";
    let entry = json!({"projectName":"shop","composeProject":"shop--dev","sessionName":"local",
        "backend":"supervisor","updatedAt":time,"processes":[{"name":"worker","windowName":"worker","logPath":"ignored.log"}]});
    for (file, data) in [
        ("state.json", json!({"entries":[entry]}).to_string()),
        (
            "shop--dev.log",
            format!("{time}\tworker\tstdout\tlocal line\n"),
        ),
        ("shop.log", format!("{time}\tworker\tstdout\tbase line\n")),
    ] {
        fs::write(root.join(file), data).unwrap();
        fs::set_permissions(root.join(file), fs::Permissions::from_mode(0o600)).unwrap();
    }
    let run = || {
        cmd(&f, "logs", "shop--dev")
            .args(["--json", "--branch", "dev", "worker"])
            .output()
            .unwrap()
    };
    let out = run();
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("local line") && !text.contains("base line"));
    let seen = calls(&f);
    assert_eq!(seen.len(), 1);
    assert!(
        seen[0].starts_with(
            "ps --all --no-trunc --filter label=com.docker.compose.project=shop--dev "
        )
    );
    listing(&f, json!([row("worker", &f.path)]));
    assert!(error(&run(), "logs", "E_COMPOSE_FAILED").contains("read logs for worker"));
    assert_eq!(calls(&f), seen);
    listing(&f, json!([]));
    fs::write(
        f.path.join("modify"),
        "echo '{\"entries\":[]}' > .internal/lifecycle/state.json",
    )
    .unwrap();
    assert!(error(&run(), "logs", "E_COMPOSE_FAILED").contains("desktop listing"));
    assert_eq!(calls(&f), seen);
}

#[test]
fn invalid_executables_do_not_run_through_a_shell_or_another_cli() {
    let f = setup();
    fs::write(f.path.join("docker"), r#"echo unintended >> "$HOME/calls""#).unwrap();
    for verb in ["exec", "logs"] {
        let out = request(&f, verb).output().unwrap();
        assert!(error(&out, verb, "E_COMPOSE_FAILED").contains("complete docker"));
        assert!(calls(&f).is_empty());
    }
    state(&f, &[saved(&f)]);
    for verb in ["exec", "logs"] {
        let out = request(&f, verb).output().unwrap();
        assert!(error(&out, verb, "E_USAGE").contains("two attempts"));
        assert!(calls(&f).is_empty());
    }
}

#[test]
fn signal_during_a_listing_prevents_launch_and_replay() {
    let f = setup();
    fs::write(
        f.path.join("modify"),
        r#"touch "$HOME/started"; exec sleep 12"#,
    )
    .unwrap();
    for verb in ["exec", "logs"] {
        let mut child = request(&f, verb)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let marker = f.path.join("started");
        while !marker.exists() {
            assert!(child.try_wait().unwrap().is_none());
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        // SAFETY: this fixture is the sole owner of the unreaped child.
        assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(143), "{out:?}");
        assert!(out.stdout.is_empty() && out.stderr.is_empty());
        let seen = calls(&f);
        assert_eq!(seen.len(), 1);
        assert!(seen[0].contains("ps --all --no-trunc"));
        fs::remove_file(marker).unwrap();
    }
}

#[test]
fn pinned_exec_checks_the_engine_then_the_env_then_ownership() {
    let f = setup();
    let mut entry = saved(&f);
    entry["envFingerprint"] =
        json!({"version":1,"salt":"12".repeat(16),"services":{"api":"0".repeat(64)}});
    state(&f, &[entry]);
    let run = || {
        cmd(&f, "exec", "shop")
            .args(["--env", "qa", "api", "tool"])
            .output()
            .unwrap()
    };
    fs::write(f.path.join("id"), "another-daemon").unwrap();
    let out = run();
    let message = error(&out, "exec", "E_USAGE");
    assert!(message.contains("different Docker daemon") && !message.contains("WARNING"));
    assert_eq!(calls(&f), ["info --format {{.ID}}"]);
    fs::write(f.path.join("id"), "fixture-daemon").unwrap();
    let out = run();
    assert!(error(&out, "exec", "E_USAGE").starts_with("ERROR: The running stack uses env base"));
    assert_eq!(calls(&f), ["info --format {{.ID}}"]);
    listing(&f, json!([row("api", &f.path)]));
    let out = request(&f, "exec").output().unwrap();
    let message = error(&out, "exec", "E_COMPOSE_FAILED");
    assert!(message.starts_with("WARNING: Env for service \"api\" changed"));
    assert!(message.contains("\nERROR: E_COMPOSE_FAILED: Cannot run a command in api"));
    assert_eq!(calls(&f).len(), 2);
}

#[test]
fn an_oversized_listing_with_a_valid_prefix_is_never_empty_success() {
    let f = setup();
    let mut bytes = b"[]".to_vec();
    bytes.resize(4 * 1024 * 1024 + 1, b' ');
    fs::write(f.path.join("list"), bytes).unwrap();
    for verb in ["exec", "logs"] {
        let out = request(&f, verb).output().unwrap();
        assert!(error(&out, verb, "E_COMPOSE_FAILED").contains("complete docker"));
        let seen = calls(&f);
        assert_eq!(seen.len(), 1);
        assert!(seen[0].contains("ps --all --no-trunc"));
    }
}

#[test]
fn pinned_branch_usage_precedes_the_listing_and_override_drift_stops_exec() {
    let f = setup();
    let dir = f.path.join(".hack");
    let root = dir.join(".branch");
    fs::create_dir(&root).unwrap();
    fs::write(
        root.join("compose.dev.override.yml"),
        "services:\n  api: {}\n",
    )
    .unwrap();
    fs::write(
        f.path.join("modify"),
        r#"
        set -eu
        test -s .internal/branch-usage.json
        echo checked > "$HOME/before"
        echo "services: {}" > .branch/compose.dev.override.yml
    "#,
    )
    .unwrap();
    let out = cmd(&f, "exec", "shop--dev")
        .args(["--branch", "dev", "api", "tool"])
        .output()
        .unwrap();
    assert!(error(&out, "exec", "E_COMPOSE_FAILED").contains("desktop listing"));
    assert_eq!(fs::read(f.path.join("before")).unwrap(), b"checked\n");
    let seen = calls(&f);
    assert_eq!(seen.len(), 1);
    assert!(seen[0].starts_with("compose -p shop--dev "));
    assert!(seen[0].contains("compose.dev.override.yml ps --all --no-trunc"));
}
