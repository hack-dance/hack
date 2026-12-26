//! Selection is checkout state. A successful save must not start a service.
#[path = "common/checkout.rs"]
mod checkout;
mod common;
#[path = "common/pty.rs"]
mod pty;
use common::Fixture;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};
fn setup() -> Fixture {
    let f = Fixture::new();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "name: example\nservices:\n  pg: {image: scratch}\n",
    )
    .unwrap();
    fs::write(f.path.join(".hack/hack.config.json"),json!({"name":"example","runtime":{"engine":"compose"},"min_cli_version":"4.0.0","remotes":{
 "db":{"default":"local","targets":{"local":{"service":"pg","port":5432},"other":{"hostname":{"env_ref":"SERVER_NAME"},"port":6432,"confirm":true}}},
 "cache":{"default":"west","targets":{"east":{"hostname":"cache.test","port":6001},"west":{"hostname":"c.test","port":6000}}}
 }}).to_string()).unwrap();
    f.script(
        "docker",
        r#"
case "$*" in *"--profile * ps --all --format json") ;; *) exit 56;; esac
echo invoked >> calls
case "${FAKE:-}" in
  malformed) echo 'bad';;
  busy) echo '{"State":"running","Labels":"dev.hack.remote.db=other:abc"}';;
  changed) echo '{"db":"local"}' > .internal/use.json;echo '[]';;
  stale) echo '{"State":"exited","Labels":"dev.hack.remote.db=other:abc"}';;
  *) echo '[]';;
esac
"#,
    );
    f
}
fn cmd(f: &Fixture) -> Command {
    let mut c = f.cmd();
    c.env("PATH", &f.path)
        .env("HACK_HOME", f.path.join("state"))
        .arg("use");
    c
}
fn ok(r: Output) -> String {
    assert!(r.status.success(), "{r:?}");
    String::from_utf8(r.stdout).unwrap()
}
fn failed(r: Output, code: &str) {
    assert!(
        !r.status.success() && String::from_utf8_lossy(&r.stderr).contains(code),
        "{r:?}"
    );
}
#[test]
fn unsupported_git_exclusions_defer_selection_before_locking_or_inspecting() {
    checkout::check_handoff(setup, |f| {
        f.script("hack-cli-compat", "echo transfer >> transfers; exit 81");
        failed(
            f.cmd().args(["use", "db=missing"]).output().unwrap(),
            "E_UNKNOWN_REMOTE_TARGET",
        );
        failed(
            f.cmd()
                .env("HACK_RUNTIME_BACKEND", "native")
                .args(["use", "db=other"])
                .output()
                .unwrap(),
            "E_NATIVE_PROJECT_UNSUPPORTED",
        );
        assert!(!f.path.join("transfers").exists());
        let out = f.cmd().args(["use", "db=other"]).output().unwrap();
        assert_eq!(out.status.code(), Some(81), "{out:?}");
        assert!(!f.path.join(".hack/.internal").exists());
        assert!(!f.path.join(".hack/calls").exists());
        assert!(ok(f.cmd().arg("use").output().unwrap()).contains("pending: local"));
        assert_eq!(
            fs::read_to_string(f.path.join(".hack/calls")).unwrap(),
            "invoked\n"
        );
    });
}

#[test]
fn cancelling_git_selection_never_saves_or_transfers() {
    for (linked, signal) in [(true, libc::SIGINT), (false, libc::SIGTERM)] {
        let f = setup();
        if linked {
            fs::write(f.path.join(".git"), "gitdir: .fixture/worktree\n").unwrap();
        } else {
            checkout::init_with_exclude(&f.path, "# local\n", 0o644);
        }
        f.script("git", r#"touch "$HOME/selecting"; exec sleep 6"#);
        f.script("hack-cli-compat", "echo transfer >> transfers; exit 81");
        let mut child = f
            .cmd()
            .args(["use", "db=other"])
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        while !f.path.join("selecting").exists() {
            assert!(child.try_wait().unwrap().is_none() && Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        // SAFETY: the CLI is our own unreaped child.
        assert_eq!(unsafe { libc::kill(child.id() as i32, signal) }, 0);
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(128 + signal), "{out:?}");
        assert!(!f.path.join("transfers").exists());
        assert!(!f.path.join(".hack/calls").exists());
        assert!(!f.path.join(".hack/.internal").exists());
    }
}

#[test]
fn empty_git_template_keeps_remote_selection_local() {
    let f = setup();
    checkout::git(&f.path, &["init", "-q", "--template="]);
    f.script("hack-cli-compat", "echo transfer >> transfers; exit 81");
    failed(
        f.cmd().args(["use", "db=missing"]).output().unwrap(),
        "E_UNKNOWN_REMOTE_TARGET",
    );
    assert!(!f.path.join(".git/info").exists());
    assert!(
        ok(f.cmd().args(["use", "db=other"]).output().unwrap()).contains("saved for this checkout")
    );
    checkout::git(&f.path, &["check-ignore", "-q", ".hack/.internal/use.json"]);
    assert!(!f.path.join("transfers").exists());
}

#[test]
fn use_inspects_the_selected_checkout_even_inside_another_git_hook() {
    let f = setup();
    let exclude = checkout::init_with_exclude(&f.path, "# local\n", 0o644);
    let other = f.path.join("other");
    fs::create_dir(&other).unwrap();
    let unrelated = checkout::init_with_exclude(&other, "# unrelated\n", 0o644);
    checkout::git(
        &f.path,
        &["add", ".hack/hack.config.json", ".hack/docker-compose.yml"],
    );
    checkout::git(&f.path, &["commit", "-qm", "fixture"]);
    checkout::git(
        &f.path,
        &["worktree", "add", "-q", "-b", "linked", "linked"],
    );
    f.script(
        "hack-cli-compat",
        "echo transfer >> \"$HOME/transfers\"; exit 81",
    );
    f.script(
        "docker",
        r#"
case "$*" in *"--profile * ps --all --format json") ;; *) exit 56;; esac
case " $* " in
    *" -p example--linked "*) echo linked >> calls;;
    *" -p "*) exit 57;;
    *) echo base >> calls;;
esac
if test -f "$HOME/busy"; then echo '{"State":"running"}'; else echo '[]'; fi
"#,
    );
    for (dir, name, key, override_dir) in [
        (f.path.clone(), "base", "GIT_COMMON_DIR", other.join(".git")),
        (
            f.path.join("linked"),
            "linked",
            "GIT_DIR",
            f.path.join(".git"),
        ),
    ] {
        let file = dir.join(".hack/.internal/use.json");
        if name == "linked" {
            let current = fs::read_to_string(&exclude).unwrap();
            let stale = current.replace("/.hack/.internal/", "/.hack/obsolete/");
            assert_ne!(current, stale);
            fs::write(&exclude, stale).unwrap();
        }
        let before = fs::read_to_string(&exclude).unwrap();
        let select = || {
            f.cmd()
                .current_dir(&dir)
                .env(key, &override_dir)
                .args(["--no-interactive", "use", "db=other"])
                .output()
                .unwrap()
        };
        fs::write(f.path.join("busy"), "").unwrap();
        let refused = select();
        failed(refused, "E_USAGE");
        assert_eq!(fs::read_to_string(&exclude).unwrap(), before);
        assert!(!file.exists() && !file.with_file_name("use.json.lock").exists());
        fs::remove_file(f.path.join("busy")).unwrap();
        assert!(ok(select()).contains("saved for this checkout"));
        assert_eq!(
            fs::read_to_string(dir.join(".hack/calls")).unwrap(),
            format!("{name}\n{name}\n")
        );
        let choice: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(choice["db"], "other");
        checkout::git(&dir, &["check-ignore", "-q", ".hack/.internal/use.json"]);
    }
    let text = fs::read_to_string(exclude).unwrap();
    assert_eq!(text.matches("# managed by hack").count(), 1);
    assert!(!text.contains("/.hack/obsolete/"));
    assert!(text.starts_with("# local\n"));
    assert_eq!(fs::read_to_string(unrelated).unwrap(), "# unrelated\n");
    assert!(!f.path.join("transfers").exists());
}

#[test]
fn use_preserves_the_selected_git_scope_when_a_companion_is_needed() {
    let f = setup();
    checkout::init_with_exclude(&f.path, "# local\n", 0o755);
    f.script(
        "hack-cli-compat",
        r#"
test "$1" = "use" && test "$2" = "db=other" || exit 82
if env | grep -Eq '^GIT_(COMMON_DIR|DIR|WORK_TREE|CEILING_DIRECTORIES|DISCOVERY_ACROSS_FILESYSTEM)='; then exit 83; fi
test "$KEEP_ME" = "yes"
echo transfer >> transfers
exit 81
"#,
    );
    let result = f
        .cmd()
        .env("GIT_COMMON_DIR", f.path.join("other"))
        .env("GIT_DIR", f.path.join("other"))
        .env("GIT_WORK_TREE", f.path.join("other"))
        .env("GIT_CEILING_DIRECTORIES", &f.path)
        .env("GIT_DISCOVERY_ACROSS_FILESYSTEM", "0")
        .env("KEEP_ME", "yes")
        .args(["use", "db=other"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(81), "{result:?}");
    assert_eq!(
        fs::read_to_string(f.path.join("transfers")).unwrap(),
        "transfer\n"
    );
    assert!(!f.path.join(".hack/calls").exists() && !f.path.join(".hack/.internal").exists());
}

#[test]
fn normal_git_exclusions_keep_selection_in_rust() {
    let f = setup();
    let exclude = checkout::init_with_exclude(&f.path, "# local\n", 0o644);
    f.script("hack-cli-compat", "echo transfer >> transfers; exit 81");
    assert!(
        ok(f.cmd().args(["use", "db=other"]).output().unwrap()).contains("saved for this checkout")
    );
    checkout::git(&f.path, &["check-ignore", "-q", ".hack/.internal/use.json"]);
    assert!(
        fs::read_to_string(exclude)
            .unwrap()
            .starts_with("# local\n")
    );
    assert!(!f.path.join("transfers").exists());
    assert_eq!(
        fs::read_to_string(f.path.join(".hack/calls")).unwrap(),
        "invoked\n"
    );
}

#[test]
fn selection_keeps_user_and_sibling_rules_when_its_exclusions_are_damaged() {
    let begin = "# managed by hack — machine-local generated files under /.hack/ (do not edit between markers)";
    let end = "# end managed by hack: /.hack/";
    let sibling = "# managed by hack — machine-local generated files under /b/.hack/ (do not edit between markers)\n/b/.hack/.env\n# end managed by hack: /b/.hack/";
    for prior in [
        format!("keep\n{begin}\n# my exclusions\nmy-file"),
        format!("{begin}\nold\n{sibling}\n{end}\nafter\n"),
        format!("{begin}\n# end managed by hack: /other/.hack/\n{end}"),
        format!("{end}\nkeep"),
    ] {
        let f = setup();
        let path = checkout::init_with_exclude(&f.path, &prior, 0o640);
        f.script("hack-cli-compat", "echo transfer >> transfers; exit 81");
        let select = |pair| {
            assert!(
                ok(f.cmd().args(["use", pair]).output().unwrap())
                    .contains("saved for this checkout")
            );
            fs::read_to_string(&path).unwrap()
        };
        let current = select("db=other");
        assert!(current.starts_with(&prior));
        assert!(current.ends_with(&format!("{end}\n")));
        assert_eq!(current.matches("/.hack/.internal/\n").count(), 1);
        checkout::git(&f.path, &["check-ignore", "-q", ".hack/.internal/use.json"]);
        assert_eq!(select("db=local"), current);
        assert!(!f.path.join("transfers").exists());
        assert_eq!(
            fs::read_to_string(f.path.join(".hack/calls")).unwrap(),
            "invoked\ninvoked\n"
        );
    }
}

#[test]
fn pending_is_not_observed_and_a_saved_choice_requires_a_stopped_copy() {
    let f = setup();
    let invalid = cmd(&f).arg("--json").output().unwrap();
    assert!(!invalid.status.success());
    let error: Value = serde_json::from_slice(&invalid.stdout).unwrap();
    assert_eq!(
        error["error"]["message"],
        r#"Option(s) not valid for "use": --json"#
    );
    let dir = f.path.join(".hack/.internal");
    let file = dir.join("use.json");
    assert!(
        ok(cmd(&f).output().unwrap())
            .contains("db · running: stopped · pending: local (default) · pg:5432")
    );
    assert!(
        ok(cmd(&f)
            .arg("db=other")
            .env("FAKE", "stale")
            .output()
            .unwrap())
        .contains("applies on the next up")
    );
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    ok(cmd(&f).arg("cache=east").output().unwrap());
    let saved = fs::read(&file).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&saved).unwrap(),
        json!({"db":"other","cache":"east"})
    );
    fs::write(
        dir.join("runtime-state.json"),
        json!({"entries":[{"composeProject":"example","remoteTargets":{"db":"other:abc:--use"}}]})
            .to_string(),
    )
    .unwrap();
    assert!(
        ok(cmd(&f).env("FAKE", "busy").output().unwrap())
            .contains("running: other (--use) · pending: other (checkout) · $SERVER_NAME:6432")
    );
    failed(
        cmd(&f)
            .env("FAKE", "busy")
            .arg("db=local")
            .output()
            .unwrap(),
        "E_USAGE",
    );
    assert!(
        !cmd(&f)
            .env("FAKE", "malformed")
            .arg("db=local")
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(fs::read(&file).unwrap(), saved);
    assert!(!dir.join("use.json.lock").exists());
}
#[test]
fn validates_before_inspection_and_never_overwrites_a_replacement() {
    let f = setup();
    let dir = f.path.join(".hack/.internal");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("use.json");
    for s in ["db=other,db=local", "db=x=y", "=x", "db="] {
        failed(cmd(&f).arg(s).output().unwrap(), "E_USAGE")
    }
    failed(
        cmd(&f).arg("db=no").output().unwrap(),
        "E_UNKNOWN_REMOTE_TARGET",
    );
    symlink("../hack.config.json", &file).unwrap();
    failed(cmd(&f).arg("db=local").output().unwrap(), "E_PERMISSION");
    fs::remove_file(&file).unwrap();
    fs::write(&file, "[]").unwrap();
    failed(cmd(&f).output().unwrap(), "E_CONFIG_INVALID");
    assert!(!f.path.join(".hack/calls").exists());
    fs::write(&file, "{}").unwrap();
    failed(
        cmd(&f)
            .env("FAKE", "changed")
            .arg("db=other")
            .output()
            .unwrap(),
        "E_CONFIG_INVALID",
    );
    assert_eq!(fs::read_to_string(file).unwrap(), "{\"db\":\"local\"}\n");
    assert_eq!(
        fs::read_to_string(f.path.join(".hack/calls")).unwrap(),
        "invoked\n"
    );
}

// Compose labels are a statement about one particular checkout and binding.
#[test]
fn status_requires_checkout_identity_and_a_matching_target_digest() {
    use sha2::{Digest, Sha256};
    let f = setup();
    let root = f.path.join(".hack").canonicalize().unwrap();
    let owner = format!(
        "{:x}",
        hack_runtime_core::Hex(Sha256::digest(
            serde_json::to_vec(&(root.clone(), Value::Null)).unwrap()
        ))
    );
    let digest = format!(
        "{:x}",
        hack_runtime_core::Hex(Sha256::digest(
            br#"[{"kind":"service","service":"pg"},5432,[]]"#
        ))
    );
    let path = root.join(".internal");
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("use.json"), r#"{"db":"other"}"#).unwrap();
    f.script("docker", r#"printf '%s\n' "$ROWS""#);
    let row = |o: &str, d: &str| json!({"State":"running","Service":"pg","Labels":format!("dev.hack.remote-instance={o},dev.hack.remote.db=local:{d}")});
    for (rows, expected) in [
        (json!([row(&owner, &digest)]), "local"),
        (json!([row("another", &digest)]), "unknown"),
        (json!([row(&owner, "old")]), "unknown"),
        (
            json!([row(&owner, &digest), row(&owner, "other")]),
            "unknown",
        ),
        (json!([]), "unknown"),
    ] {
        let out = f
            .cmd()
            .env("PATH", &f.path)
            .env("ROWS", rows.to_string())
            .args(["ps", "--json"])
            .output()
            .unwrap();
        let data: Value = serde_json::from_str(&ok(out)).unwrap();
        let state = data["remotes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["service"] == "db")
            .unwrap();
        assert_eq!(state["target"], expected);
        assert_eq!(state["probe"], "not checked");
        if expected == "local" {
            assert_eq!(
                state["address"],
                json!({"kind":"service","service":"pg","port":5432})
            )
        } else {
            assert_eq!(state["address"], Value::Null)
        }
    }
}

#[test]
fn partial_starts_never_reselect_backing_services() {
    let f = setup();
    for args in [
        &["up", "-d", "pg"][..],
        &["run", "pg", "true"],
        &["restart", "--json"],
        &["up", "pg", "--use", "db=other"],
    ] {
        let out = f.cmd().env("PATH", &f.path).args(args).output().unwrap();
        assert!(!out.status.success(), "{out:?}");
        let data = if args.contains(&"--json") {
            out.stdout
        } else {
            out.stderr
        };
        assert!(String::from_utf8_lossy(&data).contains("E_REMOTE_START_UNSUPPORTED"));
    }
    assert!(!f.path.join(".hack/calls").exists());
}

#[test]
fn explicit_confirmation_and_dependency_closure_precede_remote_mutation() {
    let f = setup();
    let dir = f.path.join(".hack");
    fs::write(
        dir.join("docker-compose.yml"),
        "name: app\nservices:\n  web:\n    image: scratch\n  storage:\n    image: scratch\n",
    )
    .unwrap();
    fs::write(dir.join("hack.config.json"),json!({"name":"app","dev_host":"app.test","runtime":{"engine":"compose"},"internal":{"dns":false,"tls":false},"min_cli_version":"4.0.0","remotes":{"db":{"default":"local","env":{"DOCKER_HOST":"tcp://{host}:{port}","STORAGE":"{host}:{port}"},"targets":{"local":{"service":"storage","port":5432},"other":{"hostname":"other.example.test","port":6432,"confirm":true}}}}}).to_string()).unwrap();
    fs::create_dir_all(dir.join(".internal")).unwrap();
    let file = dir.join(".internal/use.json");
    fs::write(&file, r#"{"db":"other"}"#).unwrap();
    f.script(
        "docker",
        r#"
[ -z "${DOCKER_HOST:-}" ] || exit 91
echo "$*" >> "$HOME/calls"
case " $* " in
 *" info "*) echo fixture-daemon;;
 *" version "*) echo 2.34.1;;
 *" config --no-env-resolution "*)
   if [ "$FAKE" = change ];then echo '{}' > .internal/use.json;fi
   printf '{"services":{"web":{%s},"storage":{}}}\n' "$FAKE_GRAPH";;
 *" config --services "*) printf 'web\nstorage\n';;
 *" ps "*) echo '[]';;
 *" network "*) echo '[]';;
 *) echo mutation >> "$HOME/effects";exit 98;;
esac
"#,
    );
    let up = || {
        let mut c = f.cmd();
        c.env("HACK_HOME", f.path.join("state")).args(["up", "-d"]);
        c
    };
    failed(up().output().unwrap(), "E_INTERACTIVE_REQUIRED");
    assert!(!f.path.join("calls").exists());
    let choose = |mode: &str, graph: &str| {
        up().env("FAKE", mode)
            .env("FAKE_GRAPH", graph)
            .args(["--use", "db=other"])
            .output()
            .unwrap()
    };
    for dep in [
        r#""depends_on":{"storage":{}}"#,
        r#""network_mode":"service:storage""#,
        r#""links":["storage:db"]"#,
    ] {
        failed(
            choose("graph", dep),
            "requires excluded backing service storage",
        );
    }
    failed(choose("change", ""), "Remote selection inputs changed");
    assert_eq!(fs::read_to_string(file).unwrap(), "{}\n");
    assert!(!f.path.join("effects").exists());
}

fn prerequisite(f: &Fixture, requires: Value) {
    let dir = f.path.join(".hack");
    fs::write(
        dir.join("docker-compose.yml"),
        "name: example\nservices:\n  web:\n    image: scratch\n",
    )
    .unwrap();
    let remote = json!({"default":"here","targets":{"here":{"hostname":"db.test","port":5432,"requires":["cloud"]},"other":{"hostname":"other.test","port":4543,"requires":["elsewhere"]}}});
    fs::write(dir.join("hack.config.json"),json!({"name":"example","dev_host":"example.test","min_cli_version":"4.0.0","runtime":{"engine":"compose"},"internal":{"dns":false,"tls":false},
 "tools":{"shell":{"bins":["missing-tool"],"os":{"linux":{"bins":["sh"]},"darwin":{"bins":["sh"]}}}},
 "requires":{"cloud":requires,"elsewhere":{"check":["never"],"login":["never"]}},
 "remotes":{"db":remote,"redis":remote},"lifecycle":{"up":{"before":["touch ran-hook"]}}}).to_string()).unwrap();
    f.script("docker", "touch \"$HOME/engine\"; exit 88");
    f.script("never", "touch \"$HOME/ran-unselected\"; exit 99");
}
fn start(f: &Fixture) -> Command {
    let mut c = f.cmd();
    c.env("HACK_HOME", f.path.join("state")).args(["up", "-d"]);
    c
}
fn blocked(f: &Fixture) -> Value {
    let r = start(f)
        .args(["--no-interactive", "--json"])
        .output()
        .unwrap();
    assert_eq!(r.status.code(), Some(1), "{r:?}");
    for text in [&r.stdout, &r.stderr] {
        assert!(!String::from_utf8_lossy(text).contains("private-check-output"))
    }
    for entry in ["engine", "ran-hook", "ran-unselected", "login"] {
        assert!(!f.path.join(entry).exists(), "{entry}")
    }
    serde_json::from_slice::<Value>(&r.stdout).unwrap()["error"].clone()
}

#[test]
fn selected_tools_resolve_from_caller_and_never_echo_probe_output() {
    let f = setup();
    prerequisite(
        &f,
        json!({"tools":["shell"],"check":["probe","two words"],"login":["touch","login"]}),
    );
    let error = blocked(&f);
    assert_eq!(error["code"], "E_PREREQUISITE_TOOL_MISSING");
    f.script(
        "probe",
        r#"
[ "$AWS_CLI_AUTO_PROMPT" = off ] && [ "$1" = "two words" ] || exit 11
[ "$PWD" = "$HOME" ] || exit 12
echo private-check-output
echo private-check-output >&2
exit 37
"#,
    );
    let error = blocked(&f);
    assert_eq!(error["code"], "E_PREREQUISITE_CHECK_FAILED");
    assert_eq!(error["detail"], json!({"exitCode":37}));
    assert_eq!(
        error["message"],
        "! cloud  sign-in expired\n  db (here) needs it. run:\n  touch login"
    );
    f.script("probe", "kill -TERM \"$PPID\"; sleep 30; touch ran-hook");
    let error = blocked(&f);
    assert_eq!(error["code"], "E_CANCELLED");
    assert_eq!(
        error["message"],
        "! cloud  sign-in check cancelled by SIGTERM"
    );
    f.script("probe", "kill -KILL $$");
    let error = blocked(&f);
    assert_eq!(error["detail"]["signal"], "SIGKILL");
}

#[test]
fn interactive_consent_runs_login_once_and_rechecks_the_selected_target() {
    let f = setup();
    prerequisite(&f, json!({"check":["probe"],"login":["consent"]}));
    f.script("probe", "echo checked >> checks; test -f login");
    f.script("consent", "test -t 0;echo yes >> login");
    let mut child = pty::Pty::spawn(&mut start(&f));
    child.until(|p| p.sent("run it now?"));
    assert!(!f.path.join("login").exists());
    child.send(b"y");
    child.expect_exit(1);
    assert_eq!(
        fs::read_to_string(f.path.join("checks")).unwrap(),
        "checked\nchecked\n"
    );
    assert_eq!(fs::read_to_string(f.path.join("login")).unwrap(), "yes\n");
    assert!(f.path.join("engine").exists());
    assert!(!f.path.join("ran-unselected").exists());
}

#[test]
fn a_probe_cannot_change_the_target_between_check_and_start() {
    let f = setup();
    prerequisite(&f, json!({"check":["probe"],"login":["never"]}));
    f.script(
        "probe",
        r#"mkdir -p .hack/.internal; echo '{"db":"other"}' > .hack/.internal/use.json"#,
    );
    let e = blocked(&f);
    assert_eq!(e["code"], "E_COMPOSE_FAILED");
}

#[test]
fn explicit_decline_does_not_start_login_or_a_service() {
    let f = setup();
    prerequisite(&f, json!({"check":["probe"],"login":["consent"]}));
    f.script("probe", "echo checked >> checks; exit 37");
    f.script("consent", "touch login");
    let mut child = pty::Pty::spawn(&mut start(&f));
    child.until(|p| p.sent("run it now?"));
    child.send(b"n");
    child.expect_exit(1);
    assert_eq!(
        fs::read_to_string(f.path.join("checks")).unwrap(),
        "checked\n"
    );
    for path in ["login", "engine", "ran-hook"] {
        assert!(!f.path.join(path).exists())
    }
}
