mod common;
use common::Fixture;
use serde_json::json;
use std::{
    fs,
    io::{BufRead, BufReader},
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::{Command, Stdio},
};

fn declare(f: &Fixture, text: &str) {
    let file = f.path.join(".hack/dev.json");
    fs::write(&file, text).unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(0o600)).unwrap();
}

fn repository(dir: &Path) {
    assert!(
        Command::new("git")
            .env_clear()
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(dir)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success()
    );
}

fn refused(f: &Fixture, path: &str, reason: &str) {
    let out = f.cmd().args(["dev", "--path", path]).output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(reason),
        "{out:?}"
    );
    assert!(out.stdout.is_empty());
    assert!(!f.path.join("unexpected").exists());
}

#[test]
fn candidate_runner_sees_one_engine_after_inventory_and_home_selection() {
    let f = Fixture::new();
    repository(&f.path);
    declare(&f, r#"{"version":1,"command":["runner"]}"#);
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "name: dashboard\nservices:\n  app: { image: scratch }\n",
    )
    .unwrap();
    fs::create_dir(f.path.join("caller")).unwrap();
    f.script("docker", r#"echo "$1" >> "$HOME/calls"; exit 76"#);
    f.script("runner",r#"
test -z "${HACK_CANDIDATE_DEFAULT-}${HACK_CANDIDATE_CLI_HOME-}${HACK_CANDIDATE_NATIVE_HOME-}"
case "$HACK_RUNTIME_BACKEND" in
    native)
        test "$HACK_HOME" = "$HOME/active" && test "$HACK_NATIVE_HOME" = "$HOME/managed" && test "$HACK_NATIVE_BINARY" = "$HOME/runtime" || exit 98;;
    compose)
        test "$HACK_HOME" = "$HOME/caller" && test -z "${HACK_NATIVE_HOME-}${HACK_NATIVE_BINARY-}" || exit 99;;
    *) exit 97;;
esac
echo "$HACK_RUNTIME_BACKEND" >> "$HOME/ran"
exit 17"#);
    let run = |conflict: bool| {
        let mut cmd = f.cmd();
        cmd.env("HACK_HOME", f.path.join("caller"))
            .env("HACK_CANDIDATE_DEFAULT", "native")
            .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
            .env("HACK_NATIVE_BINARY", f.path.join("runtime"))
            .env("HACK_CANDIDATE_CLI_HOME", f.path.join("active"))
            .env("HACK_CANDIDATE_NATIVE_HOME", f.path.join("managed"))
            .env(
                "DOCKER_HOST",
                format!("unix://{}", f.path.join("unused.sock").display()),
            );
        if conflict {
            cmd.env("HACK_NATIVE_HOME", f.path.join("other"));
        }
        cmd.args(["dev", "--path", "."]).output().unwrap()
    };
    let refused = run(true);
    assert_eq!(refused.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("E_COMPOSE_FAILED"));
    let config = f.path.join(".hack/hack.config.json");
    fs::write(
        &config,
        r#"{"name":"dashboard","runtime":{"engine":"native"}}"#,
    )
    .unwrap();
    let refused = run(true);
    assert_eq!(refused.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("E_CONFIG_INVALID"));
    assert!(!f.path.join("ran").exists());
    assert_eq!(run(false).status.code(), Some(17));
    fs::write(
        config,
        r#"{"name":"dashboard","runtime":{"engine":"compose"}}"#,
    )
    .unwrap();
    assert_eq!(run(true).status.code(), Some(17));
    assert_eq!(
        fs::read_to_string(f.path.join("ran")).unwrap(),
        "native\ncompose\n"
    );
    assert_eq!(fs::read_to_string(f.path.join("calls")).unwrap(), "info\n");
}

#[test]
fn nearest_repo_owns_the_literal_argv_working_directory_and_exit_status() {
    let f = Fixture::new();
    repository(&f.path);
    f.script(
        "runner",
        r#"test -z "${HACK_ENV_SECRET_KEY-}" || exit 2
        pwd -P
        printf '<%s>\n' "$@"
        exit 7"#,
    );
    let nested = f.path.join("child");
    fs::create_dir(&nested).unwrap();
    declare(
        &f,
        &json!({"version":1,"command":["runner","literal $(echo unsafe)",""]}).to_string(),
    );
    let out = f
        .cmd()
        .env("HACK_ENV_SECRET_KEY", "fixture")
        .args(["dev", "--path", "child"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(7), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!("{}\n<literal $(echo unsafe)>\n<>\n", f.path.display())
    );
    repository(&nested);
    refused(&f, "child", "No .hack/dev.json");
}

fn verify_runner_context(reference: Option<&Path>) {
    let f = Fixture::new();
    repository(&f.path);
    declare(&f, r#"{"version":1,"command":["runner"]}"#);
    f.script("runner",r#"
        test -z "${HACK_AUTOSTART_PROJECT_ID+x}${HACK_AUTOSTART_LOGIN+x}${HACK_DAEMON_LOGIN_SERVICE+x}"
        test -z "${HACK_ENV_SECRET_KEY+x}"
        if [ "$KIND" = login ];then
            test "$GIT_CONFIG_NOSYSTEM" = 1
            test "$GIT_CONFIG_GLOBAL" = /dev/null
            test "$GIT_CONFIG_COUNT" = 2
            test "$GIT_CONFIG_KEY_0" = core.fsmonitor
            test "$GIT_CONFIG_VALUE_0" = false
            test "$GIT_CONFIG_KEY_1" = core.hooksPath
            test "$GIT_CONFIG_VALUE_1" = /dev/null
            test -z "${GIT_CONFIG_VALUE_6+x}"
        else
            test "$GIT_CONFIG_COUNT" = 0
            test "$GIT_CONFIG_VALUE_6" = inherited
        fi
        echo ran >> launched
        echo seen
        exit 7
    "#);
    let path = f.path.join("launched");
    for (index, (login, kind, debug)) in [
        ("1", "login", "0"),
        ("0", "ordinary", "0"),
        ("1", "login", "1"),
    ]
    .into_iter()
    .enumerate()
    {
        let output = f
            .command_at(reference.unwrap_or(&f.binary))
            .env("HACK_DEBUG", debug)
            .env("HACK_AUTOSTART_LOGIN", login)
            .env("HACK_AUTOSTART_PROJECT_ID", "selected")
            .env("HACK_DAEMON_LOGIN_SERVICE", "1")
            .env("HACK_ENV_SECRET_KEY", "fixture")
            .env("KIND", kind)
            .env("GIT_CONFIG_COUNT", "0")
            .env("GIT_CONFIG_VALUE_6", "inherited")
            .arg("dev")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(7), "runner {index}");
        assert!(output.stdout == b"seen\n" && output.stderr.is_empty());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "ran\n".repeat(index + 1)
        );
    }
}

#[test]
fn login_runner_inherits_only_the_git_restrictions() {
    verify_runner_context(None);
}

#[test]
#[ignore = "requires the matching TypeScript CLI"]
fn reference_login_runner_inherits_only_the_git_restrictions() {
    let path = std::path::PathBuf::from(std::env::var_os("HACK_CLI_REFERENCE").unwrap());
    verify_runner_context(Some(&path));
}

#[test]
fn malformed_and_writable_declarations_never_launch() {
    let f = Fixture::new();
    f.script("runner", "touch unexpected");
    refused(&f, "missing", "Cannot find the selected dev directory");
    refused(&f, ".", "No .hack/dev.json");
    declare(&f, "{");
    refused(&f, ".", "expected valid JSON");
    for doc in [
        json!({"command":["runner"]}),
        json!({"version":1,"command":[]}),
        json!({"version":1,"command":["runner","a\0b"]}),
        json!({"version":1,"command":["runner",1]}),
    ] {
        declare(&f, &doc.to_string());
        refused(&f, ".", "Invalid .hack/dev.json");
    }
    declare(&f, r#"{"version":1,"command":["runner"]}"#);
    fs::set_permissions(
        f.path.join(".hack/dev.json"),
        fs::Permissions::from_mode(0o660),
    )
    .unwrap();
    refused(&f, ".", "mode 660");
    fs::set_permissions(f.path.join(".hack"), fs::Permissions::from_mode(0o770)).unwrap();
    refused(&f, ".", "mode 770");
}

#[test]
fn declaration_symlink_cannot_escape_the_checkout() {
    let f = Fixture::new();
    f.script("runner", "touch \"$HOME/unexpected\"");
    declare(&f, r#"{"version":1,"command":["runner"]}"#);
    let nested = f.path.join("child/.hack");
    fs::create_dir_all(&nested).unwrap();
    repository(nested.parent().unwrap());
    symlink("../../.hack/dev.json", nested.join("dev.json")).unwrap();
    refused(&f, "child", "must stay inside this repository");
}

#[test]
fn waits_for_the_foreground_runner_to_clean_up() {
    let f = Fixture::new();
    f.script(
        "runner",
        r#"trap 'sleep 0.05; echo clean; exit 0' TERM INT HUP
        echo ready
        n=0; while test "$n" -lt 100;do n=$((n+1)); sleep 0.04;done
        exit 3"#,
    );
    declare(&f, r#"{"version":1,"command":["runner"]}"#);
    for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
        let mut child = f
            .cmd()
            .arg("dev")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        assert_eq!(lines.next().unwrap().unwrap(), "ready");
        let pid = i32::try_from(child.id()).unwrap();
        assert!(pid > 1);
        // SAFETY: this test owns and has not reaped its child.
        assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
        assert!(child.wait().unwrap().success());
        assert_eq!(lines.next().unwrap().unwrap(), "clean");
        assert!(lines.next().is_none());
    }
}
