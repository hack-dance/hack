//! Foreground Compose exec against a private process and terminal. Verify
//! argv, stdin, output ownership and the exact number of Docker requests.
#[path = "compose_exec/branch.rs"]
mod branch;
mod common;
#[path = "common/repository.rs"]
mod repository;
use common::Fixture;
#[path = "common/pty.rs"]
mod pty;
use pty::Pty;
use serde_json::json;
use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const DOCKER: &str = r#"
test "$PWD" = "$HOME/.hack"
test "$1" = compose
test -z "${HACK_ENV_SECRET_KEY+x}${HACK_SECRETS_FILE_KEY+x}${HACK_CANDIDATE_DEFAULT+x}"
printf '%s\000' "$@" > "$HOME/args"
while [ "$#" -gt 0 ]; do
    case "$1" in
        compose) shift ;;
        -f|-p|--project-directory|--profile) shift 2 ;;
        *) break ;;
    esac
done
echo "$1" >> "$HOME/calls"
if [ "$1" = ps ]; then
    test "$*" = 'ps --format json'
    cat "$HOME/result"
    if test -f "$HOME/change-during-ps"; then
        echo "name: new" > docker-compose.yml
    fi
    if test -f "$HOME/problem"; then cat "$HOME/problem" >&2; exit 2; fi
    exit 0
fi
test "$1" = exec
if test -f "$HOME/managed";then
    test "$DEMO" = override
    test "$HACK_ENV_91C84CF6E9AB_DEMO" = override
    test -z "${HACK_ENV_8C4FE84A996F_DEMO+x}"
    test "$HACK_ENV_F7B0FF1A823A_MODULE" = common
    test "$HACK_ENV_920FB0FB7675_ROLE" = service-value
    test "$HACK_ENV_C6D2CBC6F55B_ROLE" = work-value
    test -z "${ROLE+x}"
    test "$HACK_ENV_UNUSED" = ''
fi
if test -f "$HOME/dotenv-only";then
    test -z "${PRIVATE_MARKER+x}"
fi
case "$MODE" in
    tty)
        test -t 0 && test -t 1
        test "$*" = 'exec api tool'
        echo connected
        read -r message
        echo "received:$message"
        exit 23 ;;
    hold)
        trap 'echo ended > "$HOME/end";exit 0' TERM
        echo ready > "$HOME/ready"
        attempts=0
        while test "$attempts" -lt 160; do
            sleep 0.05
            attempts=$((attempts+1))
        done
        exit 99 ;;
    drift)
        echo "name: new" > docker-compose.yml
        exit 1 ;;
esac
printf 'child\000'
cat
printf 'notice\n' >&2
exit "$MODE"
"#;

fn setup() -> Fixture {
    let f = Fixture::new();
    fs::create_dir(f.path.join(".hack/.internal")).unwrap();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "name: shop\nservices:\n  api:\n    image: scratch\n  worker:\n    image: scratch\n",
    )
    .unwrap();
    fs::write(f.path.join("result"), "").unwrap();
    f.script(
        "hack-cli-compat",
        r#"echo transfer >> "$HOME/transfers";exit 42"#,
    );
    f.script("docker", DOCKER);
    f
}

fn cmd(f: &Fixture, mode: &str) -> Command {
    let mut c = f.cmd();
    c.env("HACK_HOME", f.path.join("state"))
        .env("MODE", mode)
        .env("HACK_ENV_SECRET_KEY", "SYNTHETIC")
        .env("HACK_ENV_UNUSED", "caller")
        .arg("exec");
    c
}

fn ran(f: &Fixture, verbs: &str) {
    assert_eq!(fs::read_to_string(f.path.join("calls")).unwrap(), verbs);
    assert!(!f.path.join("transfers").exists());
}

#[test]
fn foreground_exec_inherits_bytes_and_passes_child_flags_literally() {
    let f = setup();
    let mut c = cmd(&f, "34")
        .args([
            "--profile",
            " load,debug, load ,",
            "--workdir",
            " /custom dir ",
            "--",
            "api",
            "printf",
            "--json",
            "--version",
            "--help",
            "--workdir",
            "; $HOME",
            "",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    c.stdin.take().unwrap().write_all(b"in\n\xff").unwrap();
    let out = c.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(34), "{out:?}");
    assert_eq!(out.stdout, b"child\0in\n\xff");
    assert_eq!(out.stderr, b"notice\n");
    let dir = f.path.join(".hack");
    let expected = [
        "compose",
        "--project-directory",
        dir.to_str().unwrap(),
        "-f",
        dir.join("docker-compose.yml").to_str().unwrap(),
        "--profile",
        "load",
        "--profile",
        "debug",
        "exec",
        "-T",
        "-w",
        "/custom dir",
        "api",
        "printf",
        "--json",
        "--version",
        "--help",
        "--workdir",
        "; $HOME",
        "",
        "",
    ]
    .join("\0");
    assert_eq!(fs::read(f.path.join("args")).unwrap(), expected.as_bytes());
    ran(&f, "exec\n");
    assert_eq!(fs::read_dir(dir.join(".internal")).unwrap().count(), 0);
}

#[test]
fn a_real_terminal_stays_interactive_with_prompts_disabled() {
    let f = setup();
    let mut p = Pty::spawn(cmd(&f, "tty").args(["--no-interactive", "api", "tool"]));
    p.until(|p| p.sent("connected"));
    p.send(b"from-tty\n");
    p.expect_exit(23);
    assert!(p.sent("received:from-tty"));
    ran(&f, "exec\n");
}

#[test]
fn only_a_confirmed_stopped_service_adds_the_usage_hint_after_exit_one() {
    let f = setup();
    for (listing, hint) in [
        (r#"[{"Service":" api ","State":"Running "}]"#, ""),
        ("", "Service \"api\" is not running."),
        (r#"{"Service":"worker","State":"running"}"#, "hack run api"),
        ("not a row CANARY", "E_COMPOSE_OUTPUT_INVALID"),
    ] {
        fs::write(f.path.join("calls"), "").unwrap();
        fs::write(f.path.join("result"), listing).unwrap();
        let out = cmd(&f, "1").args(["api", "tool"]).output().unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(out.stdout, b"child\0");
        let err = String::from_utf8(out.stderr).unwrap();
        if hint.is_empty() {
            assert_eq!(err, "notice\n");
        } else {
            assert!(err.contains(hint), "{err}");
        }
        assert!(!err.contains("CANARY"));
        ran(&f, "exec\nps\n");
    }
}

#[test]
fn a_failed_explanation_redacts_interpolation_and_service_values() {
    let f = setup();
    fs::write(f.path.join(".hack/hack.env.default.yaml"),"version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    DEMO: GLOBAL-CANARY\n  api:\n    ROLE: LOCAL-CANARY\n").unwrap();
    fs::write(
        f.path.join("problem"),
        "Cannot connect to the Docker daemon at GLOBAL-CANARY/LOCAL-CANARY\n",
    )
    .unwrap();
    let out = cmd(&f, "1").args(["api", "tool"]).output().unwrap();
    let err = String::from_utf8(out.stderr).unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        err.contains("E_DOCKER_UNAVAILABLE") && err.contains("[REDACTED]/[REDACTED]"),
        "{err}"
    );
    assert!(!err.contains("CANARY"));
    ran(&f, "exec\nps\n");
}

fn override_store(f: &Fixture) -> std::path::PathBuf {
    use hack_runtime_core::Hex;
    use sha2::{Digest, Sha256};
    let dir = f.path.join(".hack");
    let digest = format!(
        "{:x}",
        Hex(Sha256::digest(dir.to_str().unwrap().as_bytes()))
    );
    let store = f.path.join("state/compose-overrides").join(format!(
        "{}-{}",
        f.path.file_name().unwrap().to_str().unwrap(),
        &digest[..16]
    ));
    fs::create_dir_all(&store).unwrap();
    store
}

#[test]
fn saved_overlay_reuses_generated_files_and_only_warns_for_proven_drift() {
    let f = setup();
    let dir = f.path.join(".hack");
    let internal = dir.join(".internal");
    let store = override_store(&f);
    let stored = store.join("@base.yml");
    let runtime = internal.join("compose.runtime.override.yml");
    let reference = internal.join("compose.env.override.yml");
    for path in [&stored, &runtime] {
        fs::write(path, "services:\n  api: {}\n").unwrap();
    }
    fs::write(
        internal.join("compose.override.yml"),
        "services:\n  old: {}\n",
    )
    .unwrap();
    // The fake requires an obsolete ordinary variable to be blank and
    // key material to be absent, even if an old file refers to both.
    let body = b"services:\n  api:\n    environment:\n      DEMO: ${HACK_ENV_UNUSED}\n      OLD: ${HACK_ENV_SECRET_KEY}\n";
    fs::write(&reference, body).unwrap();
    fs::write(f.path.join("managed"), "").unwrap();
    fs::write(dir.join("hack.env.default.yaml"),"version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    DEMO: global-value\n    MODULE: common\n  api:\n    DEMO: api-value\n    ROLE: service-value\n  worker:\n    ROLE: work-value\n").unwrap();
    fs::write(dir.join("hack.env.qa.yaml"),"version: 1\nenvironment: qa\nsecretsprovider: project_key\nvalues:\n  global:\n    DEMO: override\n").unwrap();
    // The TypeScript launcher produced this fingerprint for api with
    // the synthetic base and qa layers above.
    let expected = "edc2d65928a8a39c93210a2321a57b971297cb7284b6cd8a35c686b5f84648d9";
    for (digest, warn) in [
        (expected.to_owned(), false),
        ("0".repeat(64), true),
        ("invalid".to_owned(), false),
    ] {
        let record = json!({"composeProject":"shop","launchBranch":null,"launchComposeBase":"shop","envName":"qa","updatedAt":"2026-01-01T00:00:00Z","envFingerprint":{"version":1,"salt":"12".repeat(16),"services":{"api":digest}}});
        fs::write(
            internal.join("runtime-state.json"),
            json!({"entries":[record]}).to_string(),
        )
        .unwrap();
        let out = cmd(&f, "0").args(["api", "tool"]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(out.stdout, b"child\0");
        let err = String::from_utf8(out.stderr).unwrap();
        assert_eq!(
            err.starts_with("WARNING: Env for service \"api\" changed"),
            warn
        );
        assert!(
            !err.contains("ROLE") && !err.contains("service-value") && !err.contains("override")
        );
        let args = fs::read_to_string(f.path.join("args")).unwrap();
        let declared: Vec<_> = args.split('\0').collect();
        let files = declared
            .windows(2)
            .filter(|w| w[0] == "-f")
            .map(|w| std::path::PathBuf::from(w[1]))
            .collect::<Vec<_>>();
        assert_eq!(
            files,
            [
                dir.join("docker-compose.yml"),
                stored.clone(),
                runtime.clone(),
                reference.clone()
            ]
        );
        assert_eq!(&declared[..3], &["compose", "-p", "shop"]);
        assert_eq!(fs::read(&reference).unwrap(), body);
    }
    ran(&f, "exec\nexec\nexec\n");
}

#[test]
fn explicit_overlay_checks_the_configured_copy_before_opening_docker() {
    let f = setup();
    let dir = f.path.join(".hack");
    let record = dir.join(".internal/runtime-state.json");
    let save = |base: &str, overlay: Option<&str>| {
        let row = json!({"composeProject":base,"launchBranch":null,
            "launchComposeBase":base,"pinnedComposeBase":base,"envName":overlay,
            "updatedAt":"2026-01-01T00:00:00Z"});
        fs::write(&record, json!({"entries":[row]}).to_string()).unwrap();
    };
    for (live, request, want) in [
        (Some("qa"), "default", "base"),
        (Some("qa"), " NONE ", "base"),
        (Some("qa"), "", "base"),
        (None, " qa ", "qa"),
    ] {
        save("shop", live);
        let out = cmd(&f, "0")
            .args(["--env", request, "api", "tool"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(out.stdout.is_empty());
        let running = live.unwrap_or("base");
        assert_eq!(
            String::from_utf8(out.stderr).unwrap(),
            format!(
                "ERROR: The running stack uses env {running}, but this exec request asks for env {want}. Omit --env to exec with the running env {running}, or restart the stack with `hack restart --env {want}` first.\nSee `hack exec --help` for usage.\n"
            )
        );
        assert!(!f.path.join("calls").exists() && !f.path.join("transfers").exists());
    }
    save("shop", Some("qa"));
    let out = cmd(&f, "0")
        .args(["--env", "qa", "api", "tool"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    ran(&f, "exec\n");
    let args = fs::read_to_string(f.path.join("args")).unwrap();
    assert!(!args.split('\0').any(|a| a == "-p"));
    // A literal request follows the current Compose file. Without an
    // overlay request, the saved launch still owns its original name.
    save("previous", Some("qa"));
    let before = fs::read(&record).unwrap();
    let out = cmd(&f, "0")
        .args(["--env", "base", "api", "tool"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    ran(&f, "exec\nexec\n");
    let args = fs::read_to_string(f.path.join("args")).unwrap();
    assert!(!args.split('\0').any(|a| matches!(a, "-p" | "previous")));
    assert_eq!(fs::read(&record).unwrap(), before);

    let out = cmd(&f, "0").args(["api", "tool"]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    ran(&f, "exec\nexec\nexec\n");
    let args = fs::read_to_string(f.path.join("args")).unwrap();
    assert!(args.contains("-p\0previous\0"));
    assert_eq!(fs::read(&record).unwrap(), before);

    // A name that may depend on dotenv still needs the full resolver.
    fs::write(dir.join(".env"), "COMPOSE_PROJECT_NAME=other\n").unwrap();
    let out = cmd(&f, "0")
        .args(["--env", "base", "api", "tool"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(42));
    assert_eq!(
        fs::read(f.path.join("calls")).unwrap(),
        b"exec\nexec\nexec\n"
    );
    assert_eq!(fs::read(f.path.join("transfers")).unwrap(), b"transfer\n");
}

#[test]
fn a_changed_project_cannot_supply_an_explanation_for_an_earlier_command() {
    let f = setup();
    fs::write(f.path.join("change-during-ps"), "").unwrap();
    let out = cmd(&f, "1").args(["api", "tool"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(out.stderr, b"notice\n");
    ran(&f, "exec\nps\n");
}

#[test]
fn stale_generated_services_and_mutating_selections_defer_before_docker() {
    let f = setup();
    let stale = f.path.join(".hack/.internal/compose.runtime.override.yml");
    fs::write(&stale, "services:\n  removed: {}\n").unwrap();
    let invoke = |args: &[&str]| {
        let out = cmd(&f, "0").args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(42), "{out:?}");
        assert!(out.stdout.is_empty() && out.stderr.is_empty());
        assert!(!f.path.join("calls").exists());
    };
    invoke(&["api", "tool"]);
    invoke(&["--detach", "api", "tool"]);
    fs::remove_file(stale).unwrap();
    invoke(&["--branch", "blue", "--detach", "missing", "tool"]);
    let refused = cmd(&f, "0")
        .args([
            "--expect-compose-project",
            "shop",
            "--detach",
            "api",
            "tool",
        ])
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("requires foreground Compose exec"));
    assert!(!f.path.join("calls").exists());
    fs::write(
        f.path.join(".hack/.env"),
        "export COMPOSE_PROJECT_NAME=other\n",
    )
    .unwrap();
    invoke(&["api", "tool"]);
    assert_eq!(
        fs::read(f.path.join("transfers")).unwrap(),
        b"transfer\n".repeat(4)
    );
}

#[test]
fn failed_docker_spawn_never_runs_a_shell_or_a_second_handler() {
    let f = setup();
    // Retain the executable mode, but remove the interpreter header.
    fs::write(f.path.join("docker"), "echo replay > \"$HOME/calls\"\n").unwrap();
    let out = cmd(&f, "0").args(["api", "tool"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert_eq!(
        out.stderr,
        b"ERROR: E_UNEXPECTED: Unable to run docker compose exec.\n"
    );
    assert!(!f.path.join("calls").exists() && !f.path.join("transfers").exists());
}

#[test]
fn after_dispatch_neither_a_signal_nor_project_drift_may_replay_the_command() {
    let f = setup();
    let mut child = cmd(&f, "hold").args(["api", "tool"]).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    while !f.path.join("ready").exists() {
        assert!(child.try_wait().unwrap().is_none() && Instant::now() < deadline);
        thread::sleep(Duration::from_millis(10));
    }
    // SAFETY: the test owns the still-unreaped CLI.
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
    assert_eq!(child.wait().unwrap().code(), Some(143));
    assert!(f.path.join("end").exists());
    ran(&f, "exec\n");
    let out = cmd(&f, "drift").args(["api", "tool"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    ran(&f, "exec\nexec\n");
}

#[test]
fn exec_reuses_the_generated_host_map_but_never_expands_arbitrary_aliases() {
    let f = setup();
    let stored = override_store(&f).join("@base.yml");
    let body = "services:\n  api:\n    extra_hosts:\n      &extra_hosts\n      api.shop.hack: 192.0.2.3\n  worker:\n    extra_hosts:\n      *extra_hosts\n";
    fs::write(&stored, body).unwrap();
    let out = cmd(&f, "7").args(["api", "tool"]).output().unwrap();
    assert_eq!(out.status.code(), Some(7), "{out:?}");
    let args = fs::read_to_string(f.path.join("args")).unwrap();
    assert!(args.split('\0').any(|s| s == stored.to_str().unwrap()));
    assert_eq!(fs::read_to_string(&stored).unwrap(), body);
    ran(&f, "exec\n");
    for other in [
        body.replace("worker:", "stale:"),
        body.replace("*extra_hosts", "*unexpected"),
        body.replace("    extra_hosts:", "    other:"),
        body.replace("&extra_hosts", "*extra_hosts"),
        body.replace("*extra_hosts", "&extra_hosts"),
    ] {
        fs::write(&stored, other).unwrap();
        let out = cmd(&f, "7").args(["api", "tool"]).output().unwrap();
        assert_eq!(out.status.code(), Some(42), "{out:?}");
    }
    assert_eq!(fs::read_to_string(f.path.join("calls")).unwrap(), "exec\n");
    assert_eq!(
        fs::read_to_string(f.path.join("transfers")).unwrap(),
        "transfer\n".repeat(5)
    );
}

#[test]
fn plain_dotenv_is_left_for_compose() {
    let f = setup();
    fs::write(f.path.join("dotenv-only"), "").unwrap();
    let path = f.path.join(".hack/.env");
    fs::write(&path, "PRIVATE_MARKER=not-for-client\n").unwrap();
    let out = cmd(&f, "0").args(["api", "tool"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    ran(&f, "exec\n");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "PRIVATE_MARKER=not-for-client\n"
    );
    assert!(!String::from_utf8_lossy(&out.stderr).contains("not-for-client"));
    assert!(!f.path.join(".hack/hack.env.local.yaml").exists());
}

#[path = "common/lifecycle.rs"]
mod lifecycle;
#[test]
fn a_one_off_command_has_no_authority_over_lifecycle_ownership() {
    let f = setup();
    lifecycle::unrelated_owner(&f, || {
        let out = cmd(&f, "0").args(["api", "--", "true"]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        ran(&f, "exec\n");
    });
}
