//! No test here may consult an ambient tmux server. The only executable on
//! PATH other than the CLI itself is this fixture's client.
mod common;
use common::Fixture;
use serde_json::{Value, json};
use std::{
    fs,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

fn workspace() -> Fixture {
    let f = Fixture::new();
    fs::write(f.path.join(".hack/docker-compose.yml"), "services: {}\n").unwrap();
    f.script("tmux",r#"
test -z "${HACK_ENV_SECRET_KEY+x}" && test -z "${HACK_CANDIDATE_DEFAULT+x}" || exit 53
if test "$1" = -u; then shift; elif test "$1" = list-sessions || test "$1" = list-panes; then exit 51; fi
echo "$*" >> calls
case "$1" in
  list-sessions)
    if test "$MODE" = replaced && test -f dispatched;then printf 'example\t1\t/path\twith tabs\t1\t1600000000::$2:321\n';exit 0;fi
    if test "$MODE" = slow;then exec /bin/sleep 10;fi
    if test "$MODE" = absent;then exit 1;fi
    case "$MODE" in
      rewrite) printf 'SIZE=7\n' > work/.hack/.env;;
      overlay-added) printf 'SIZE=17\n' > work/.hack/.env.qa;;
      provider) echo '{"controlPlane":{"secrets":{"storePlaintextInBackend":true}}}' > global/hack.config.json;;
      changed) echo 'version: 1' > .hack/hack.env.default.yaml;;
      unregistered) echo '{"version":1,"projects":[]}' > .hack/projects.json;;
      disabled) echo '{"sessions":{"mux":"none"}}' > .hack/hack.config.json;;
    esac
    printf 'example\t1\t/path\twith tabs\t1\t1600000000\nexample-sibling\t0\t/x\t1\t1600000001\n'
    ;;
  list-panes)
    test "$3" = '=example:'
    if test "$MODE" = bad;then printf 'pane failed\n' >&2; exit 1;fi
    printf 'example:1.2\t1\t1\tUnit tests\t2\tsh\t/a path\nexample:1.4\t0\t1\tUnit tests\t4\tvi\t\n'
    ;;
  display-message)
    test "$4" = '=example:'
    if test "$MODE" = fallback;then exit 1;fi
    echo example:1.2
    ;;
  capture-pane)
    if test "$MODE" = large; then
      /usr/bin/head -c 1048576 /dev/zero
      echo read > first
      exit 0
    fi
    if test "$MODE" = bad;then printf 'command failed' >&2; exit 1;fi
    if test -f first;then printf 'first\n\nlast line\nnew\n';else printf 'first\n\nlast';fi
    echo read > first
    ;;
  start-server)
    /bin/cat > source
    if test "$MODE" = replaced;then echo once > dispatched;fi
    if test "$MODE" = after-send;then echo 'version: 1' > .hack/hack.env.default.yaml;fi
    if test "$MODE" = lost;then exit 124;fi
    if test "$MODE" = bad;then /bin/cat source >&2;exit 1;fi
    ;;
  attach|switch-client) exit 9;;
  kill-session)
    if test "$MODE" = lost; then exit 124; fi
    test "$3" = '=example';;
  *) exit 52;;
esac
"#);
    f
}

fn session(f: &Fixture, words: &[&str]) -> Command {
    let mut cmd = f.cmd();
    cmd.env("PATH", &f.path)
        .env("MODE", "")
        .env("HACK_ENV_SECRET_KEY", "")
        .env("LC_ALL", "C")
        .env("HACK_MUX_COMMAND_TIMEOUT_MS", "3000")
        .arg("session")
        .args(words);
    cmd
}

fn log(f: &Fixture) -> String {
    fs::read_to_string(f.path.join("calls")).unwrap_or_default()
}

fn events(output: &Output) -> Vec<Value> {
    assert!(output.stderr.is_empty());
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|s| {
            let mut event: Value = serde_json::from_str(s).unwrap();
            let ts = event.as_object_mut().unwrap().remove("ts").unwrap();
            let stamp = ts.as_str().unwrap();
            assert_eq!(stamp.len(), 24);
            assert!(stamp.ends_with('Z'));
            event
        })
        .collect()
}

fn registered(f: &Fixture) {
    let dir = f.path.join(".hack");
    fs::write(
        dir.join("projects.json"),
        serde_json::to_vec(&json!({
            "version":1, "projects":[{"name":"Example","id":"example","repoRoot":f.path,
            "projectDir":dir,"projectDirName":".hack","createdAt":"2026-01-01T00:00:00Z"}]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        dir.join("hack.env.default.yaml"),
        r#"version: 1
secretsprovider: project_key
environment: default
values:
  global:
    LABEL: 'hello "$word"'
    ORDINAL: 23
    NODE_EXTRA_CA_CERTS: /project/cert
    HACK_ENV_SECRET_KEY: ""
  db:
    LABEL: other
    PORT: 456
"#,
    )
    .unwrap();
}

fn legacy_workspace() -> Fixture {
    let f = workspace();
    f.script("hack-cli-compat", "echo replay > retry; exit 84");
    let root = f.path.join("work");
    let dir = root.join(".hack");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        f.path.join(".hack/projects.json"),
        serde_json::to_vec(&json!({
            "version":1, "projects":[{"name":"Example","id":"example","repoRoot":root,
            "projectDir":dir,"projectDirName":".hack","createdAt":"2026-01-01T00:00:00Z"}]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        dir.join("docker-compose.yml"),
        "services:\n  db: {image: alpine}\n",
    )
    .unwrap();
    fs::write(dir.join("hack.config.json"), r#"{"name":"example"}"#).unwrap();
    fs::write(dir.join("hack.env.json"), r#"{"version":1,"vars":[{"key":"SIZE","source":"plain_env"},{"key":"BANNER","services":["db"]}]}"#).unwrap();
    fs::write(dir.join(".env"), "SIZE=12\nBANNER='two words'\n").unwrap();
    f
}

#[test]
fn registered_workspaces_migrate_the_exact_checkout_once_before_private_delivery() {
    for action in ["start", "exec"] {
        let f = legacy_workspace();
        let dir = f.path.join("work/.hack");
        let args = [
            action,
            "example",
            "--service",
            "db",
            if action == "start" { "-d" } else { "true" },
        ];
        let first = session(&f, &args).output().unwrap();
        assert!(first.status.success(), "{action}: {first:?}");
        let lines = String::from_utf8(first.stdout).unwrap();
        assert!(
            lines.starts_with("Migrated legacy env config to "),
            "{lines}"
        );
        assert!(lines.contains("Moved BANNER to .hack/hack.env.local.yaml (values omitted)."));
        assert!(!lines.contains("two words") && !log(&f).contains("two words"));
        for file in [
            "hack.env.json",
            ".env",
            "hack.env.default.yaml",
            "hack.env.local.yaml",
        ] {
            assert!(dir.join(file).is_file(), "{file}");
        }
        assert!(!f.path.join(".hack/hack.env.local.yaml").exists());
        let source = fs::read_to_string(f.path.join("source")).unwrap();
        if action == "start" {
            assert!(source.contains("SIZE=12") && source.contains("two words"));
            let second = session(&f, &args).output().unwrap();
            assert!(second.status.success(), "{second:?}");
            assert_eq!(second.stdout, b"Created workspace: example.svc-db\n");
        } else {
            assert!(!source.contains("two words") && source.contains("--internal-mux-environment"));
            let paths = deliveries(&f);
            assert_eq!(paths.len(), 1);
            let delivered = f
                .cmd()
                .arg("--internal-mux-environment")
                .arg(paths[0].join("deliver.sock"))
                .args([
                    "--",
                    "/bin/sh",
                    "-c",
                    r#"test "$SIZE" = 12 && test "$BANNER" = 'two words'"#,
                ])
                .output()
                .unwrap();
            assert!(delivered.status.success(), "{delivered:?}");
        }
        assert!(!f.path.join("retry").exists());
    }
}

#[test]
fn missing_or_changed_workspace_never_migrates_on_scoped_exec() {
    for mode in ["absent", "unregistered", "rewrite", "overlay-added"] {
        let f = legacy_workspace();
        let out = session(&f, &["exec", "example", "--service", "db", "true"])
            .env("MODE", mode)
            .output()
            .unwrap();
        assert!(!out.status.success(), "{mode}: {out:?}");
        assert!(!f.path.join("retry").exists(), "{mode}: {out:?}");
        assert!(!f.path.join("work/.hack/hack.env.default.yaml").exists());
        assert!(!f.path.join("work/.hack/hack.env.local.yaml").exists());
        assert!(!f.path.join("source").exists() && deliveries(&f).is_empty());
        assert_eq!(log(&f).matches("list-sessions").count(), 1);
    }
}

#[test]
fn workspace_references_refuse_before_keys_or_delivery_and_shadowed_ones_are_inert() {
    let f = workspace();
    registered(&f);
    f.script("op", r#": > provider; exit 97"#);
    fs::write(
        f.path.join(".hack/hack.env.default.yaml"),
        r#"version: 1
secretsprovider: project_key
values:
  global:
    SHARED: {ref: op://fixture/one/field}
    SEALED: {secure: SYNTHETIC}
  host:
    HOST_ONLY: {ref: op://fixture/two/field}
  other:
    THIRD: {ref: op://fixture/three/field}
    SHARED: {ref: op://fixture/same-name/field}
"#,
    )
    .unwrap();
    for args in [
        &["start", "example", "--service", "db", "-d"][..],
        &["exec", "example", "--service", "db", "true"][..],
    ] {
        let out = session(&f, args).output().unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        let diagnostic = String::from_utf8(out.stderr).unwrap();
        assert!(diagnostic.starts_with("ERROR: E_ENV_SOURCE_UNAVAILABLE: Cannot supply these env values: HOST_ONLY (op), SHARED (op), THIRD (op)."));
        assert!(
            !diagnostic.contains("op://")
                && !diagnostic.contains("fixture")
                && !diagnostic.contains("SEALED")
        );
        assert!(!f.path.join("provider").exists());
        assert!(!f.path.join("source").exists());
        assert!(!f.path.join("replayed").exists());
        assert!(deliveries(&f).is_empty());
        if args[0] == "start" {
            assert!(log(&f).is_empty());
        }
    }
    assert!(log(&f).contains("list-sessions"));
    fs::write(f.path.join(".hack/hack.env.default.yaml"),"version: 1\nsecretsprovider: project_key\nvalues:\n  db:\n    PORT: {ref: op://fixture/item/field}\n").unwrap();
    fs::write(f.path.join(".hack/hack.env.qa.yaml"),"version: 1\nsecretsprovider: project_key\nenvironment: qa\nvalues:\n  db:\n    PORT: 765\n").unwrap();
    let out = session(
        &f,
        &["start", "example", "--service", "db", "--env", "qa", "-d"],
    )
    .output()
    .unwrap();
    assert!(out.status.success());
    let sent = fs::read_to_string(f.path.join("source")).unwrap();
    assert!(sent.contains("PORT=765") && !sent.contains("op://"));
    assert!(!log(&f).contains("PORT=765"));
    assert!(!f.path.join("provider").exists());
}

#[test]
fn start_reuses_or_creates_a_registered_workspace_with_only_its_selected_environment() {
    let f = workspace();
    registered(&f);
    let pki = f.path.join(".hack/caddy/pki");
    fs::create_dir_all(&pki).unwrap();
    let cert = pki.join("caddy-local-authority.crt");
    let bundle = pki.join("caddy-host-trust-bundle.pem");
    fs::write(&cert, []).unwrap();
    fs::write(&bundle, []).unwrap();
    let source = f.path.join("source");
    let reuse = session(&f, &["start", "example", "--detach"])
        .output()
        .unwrap();
    assert!(reuse.status.success(), "{reuse:?}");
    assert_eq!(reuse.stdout, b"Workspace ready: example\n");
    assert!(!source.exists());
    for (args, name) in [
        (&["start", "example", "--new", "--detach"][..], "example--2"),
        (
            &["start", ".hack", "--name", "build", "-d"],
            "example--build",
        ),
    ] {
        let out = session(&f, args).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(
            out.stdout,
            format!("Created workspace: {name}\n").as_bytes()
        );
        let text = fs::read_to_string(&source).unwrap();
        assert!(text.starts_with(&format!(
            r#""new-session" "-d" "-s" "{name}" "-c" "{}""#,
            f.path.display()
        )));
        assert!(text.contains(r#""-e" "LABEL=hello \"\$word\"""#));
        assert!(text.contains(r#""-e" "ORDINAL=23""#));
        assert!(text.contains(&format!("HACK_LOCAL_CA_CERT={}", cert.display())));
        assert!(text.contains(&format!("SSL_CERT_FILE={}", bundle.display())));
        assert!(text.contains("NODE_EXTRA_CA_CERTS=/project/cert"));
        assert!(
            !text.contains("PORT=")
                && !text.contains("other")
                && !text.contains("HACK_ENV_SECRET_KEY")
        );
        assert!(!log(&f).contains("LABEL"));
    }
    assert_eq!(log(&f).matches("start-server ; source-file -").count(), 2);
    assert_eq!(log(&f).matches("list-sessions").count(), 2);
}

#[test]
fn start_checks_the_selected_project_after_listing_and_never_replays_an_ambiguous_create() {
    let f = workspace();
    f.script("hack-cli-compat", "exit 23");
    for mode in ["changed", "unregistered", "disabled"] {
        registered(&f);
        let out = session(&f, &["start", "example", "--new", "-d"])
            .env("MODE", mode)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{mode}: {out:?}");
        assert_eq!(
            out.stderr,
            b"ERROR: Workspace inputs changed. Nothing was created.\n"
        );
        assert!(!f.path.join("source").exists());
        fs::write(
            f.path.join(".hack/hack.config.json"),
            r#"{"name":"dashboard"}"#,
        )
        .unwrap();
    }
    registered(&f);
    for mode in ["bad", "lost"] {
        let out = session(&f, &["start", "example", "--name", "custom", "-d"])
            .env("MODE", mode)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(out.stdout.is_empty());
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(stderr.contains(if mode == "bad" {
            "Failed to create workspace"
        } else {
            "outcome is unknown"
        }));
        assert!(!stderr.contains("LABEL") && !stderr.contains("word"));
    }
    assert_eq!(log(&f).matches("start-server ; source-file -").count(), 2);
}

#[test]
fn empty_compose_inputs_recheck_the_legacy_backend_before_session_creation() {
    let f = workspace();
    registered(&f);
    fs::remove_file(f.path.join(".hack/hack.env.default.yaml")).unwrap();
    f.script("hack-cli-compat", "exit 23");
    let global = f.path.join("global");
    fs::create_dir(&global).unwrap();
    fs::copy(
        f.path.join(".hack/projects.json"),
        global.join("projects.json"),
    )
    .unwrap();
    let run = || {
        session(&f, &["start", "example", "--new", "-d"])
            .env("HACK_GLOBAL_CONFIG_PATH", global.join("hack.config.json"))
            .env("MODE", "provider")
            .output()
            .unwrap()
    };
    let out = run();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(
        out.stderr,
        b"ERROR: Workspace inputs changed. Nothing was created.\n"
    );
    assert_eq!(run().status.code(), Some(23));
    assert_eq!(log(&f).matches("list-sessions").count(), 1);
    assert!(!f.path.join("source").exists());
}

#[test]
fn start_leaves_unsupported_settings_and_environment_owners_untouched() {
    let f = workspace();
    registered(&f);
    f.script("hack-cli-compat", "exit 23");
    for (file, data) in [
        ("hack.env.json", "{}"),
        (".env", ""),
        (
            "hack.env.default.yaml",
            "version: 1\nsecretsprovider: project_key\nvalues: {global: {FIELD: {secure: placeholder}}}\n",
        ),
        ("hack.config.json", "{"),
    ] {
        let path = f.path.join(".hack").join(file);
        registered(&f);
        fs::write(&path, data).unwrap();
        let out = session(&f, &["start", "example", "-d"]).output().unwrap();
        assert_eq!(out.status.code(), Some(23), "{file}: {out:?}");
        fs::remove_file(path).unwrap();
    }
    assert!(log(&f).is_empty());
}

#[test]
fn listing_honors_the_project_and_candidate_registry_and_never_starts_a_disabled_client() {
    let f = workspace();
    let home = f.path.join("candidate");
    fs::create_dir(&home).unwrap();
    fs::write(home.join("projects.json"),serde_json::to_vec(&json!({
        "version":1,"projects":[{"name":"Example","id":"example","projectDirName":".hack","repoRoot":f.path,
            "projectDir":f.path.join(".hack"),"createdAt":"2026-01-01T00:00:00Z"},{"name":"example-sibling"}]
    })).unwrap()).unwrap();
    fs::write(
        f.path.join(".hack/hack.config.json"),
        r#"{"sessions":{"mux":"none"}}"#,
    )
    .unwrap();
    let list = || {
        let mut cmd = session(&f, &["list"]);
        cmd.env("HACK_CANDIDATE_ENTRYPOINT", "1")
            .env("HACK_CANDIDATE_DEFAULT", "native")
            .env("HACK_CANDIDATE_CLI_HOME", &home)
            .env("HACK_CANDIDATE_NATIVE_HOME", home.join("runtime"))
            .env("HACK_NATIVE_BINARY", home.join("hack-native"));
        cmd
    };
    let invalid = list()
        .env_remove("HACK_NATIVE_BINARY")
        .env("HACK_SESSIONS_MUX", "auto")
        .output()
        .unwrap();
    assert_eq!(invalid.status.code(), Some(1));
    assert!(invalid.stdout.is_empty());
    assert_eq!(
        invalid.stderr,
        b"ERROR: E_CONFIG_INVALID: Invalid candidate home selection.\n"
    );
    assert!(log(&f).is_empty());
    let disabled = list().output().unwrap();
    assert!(disabled.status.success());
    assert_eq!(disabled.stdout, b"No active workspaces\n");
    assert!(log(&f).is_empty());
    let enabled = list().env("HACK_SESSIONS_MUX", "auto").output().unwrap();
    assert!(enabled.status.success());
    assert_eq!(
        String::from_utf8(enabled.stdout).unwrap(),
        "Workspace           Project             Backend   Status\n------------------------------------------------------------\nexample             example             tmux      attached\nexample-sibling     -                   tmux      detached\n"
    );
    assert_eq!(log(&f).lines().count(), 1);
}

#[test]
fn snapshots_keep_pane_fields_exact_targets_blank_lines_and_final_fragments() {
    let f = workspace();
    let out = session(&f, &["panes", "example"]).output().unwrap();
    assert!(out.status.success());
    let panes = events(&out);
    assert_eq!(panes[0], json!({"type":"start","session":"example"}));
    assert_eq!(
        panes[1]["pane"],
        json!({"target":"example:1.2","active":true,"windowIndex":1,"windowName":"Unit tests","paneIndex":2,"command":"sh","path":"/a path"})
    );
    assert!(panes[2]["pane"]["path"].is_null());
    assert_eq!(panes[3]["reason"], "snapshot");
    let out = session(&f, &["capture", "example", "--lines", "7"])
        .env("MODE", "fallback")
        .output()
        .unwrap();
    assert!(out.status.success());
    let capture = events(&out);
    assert_eq!(
        capture[0],
        json!({"type":"start","session":"example","target":"example:1.2","lines":7,"follow":false})
    );
    assert_eq!(capture[1]["line"], "first");
    assert_eq!(capture[2]["line"], "");
    assert_eq!(capture[3]["line"], "last");
    assert_eq!(capture[4]["reason"], "snapshot");
    assert!(log(&f).contains("capture-pane -p -J -t =example:1.2 -S -7"));
    fs::remove_file(f.path.join("first")).unwrap();
    let out = session(&f, &["capture", "example", "--target", "%7", "--pretty"])
        .output()
        .unwrap();
    assert_eq!(out.stdout, b"first\n\nlast");
    assert!(log(&f).contains("capture-pane -p -J -t %7 -S -200"));
}

#[test]
fn tail_streams_only_the_difference_and_a_failed_read_ends_the_stream() {
    let f = workspace();
    let out = session(
        &f,
        &["tail", "example", "--interval-ms", "15", "--max-ms", "5"],
    )
    .output()
    .unwrap();
    assert!(out.status.success());
    let tail = events(&out);
    assert_eq!(tail[0]["intervalMs"], 15);
    assert_eq!(tail[0]["maxMs"], 5);
    assert_eq!(tail[0]["follow"], true);
    assert_eq!(tail[1]["line"], " line");
    assert_eq!(tail[2]["line"], "new");
    assert_eq!(tail[3]["reason"], "timeout");
    assert_eq!(tail.len(), 4);
    for (verb, err) in [
        ("panes", "pane failed\n"),
        ("capture", "command failed"),
        ("tail", "command failed"),
    ] {
        let out = session(&f, &[verb, "example", "--json"])
            .env("MODE", "bad")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        let failed = events(&out);
        assert_eq!(failed.len(), 3);
        assert_eq!(failed[0]["type"], "start");
        assert_eq!(failed[1]["type"], "error");
        assert_eq!(failed[1]["message"], err);
        assert_eq!(failed[2]["reason"], "error");
    }
}

#[test]
fn an_absent_name_is_never_a_prefix_and_stop_is_not_replayed_after_timeout() {
    let f = workspace();
    let missing = session(&f, &["stop", "exam"]).output().unwrap();
    assert!(!missing.status.success());
    assert_eq!(missing.stderr, b"ERROR: Workspace not found: exam\n");
    assert!(!log(&f).contains("kill-session"));
    let lost = session(&f, &["stop", "example"])
        .env("MODE", "lost")
        .output()
        .unwrap();
    assert_eq!(lost.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&lost.stderr).contains("outcome is unknown"));
    assert_eq!(log(&f).matches("kill-session -t =example\n").count(), 1);
    let complete = session(&f, &["stop", "example"])
        .env("HACK_LOGGER", "plain")
        .output()
        .unwrap();
    assert!(complete.status.success());
    assert_eq!(complete.stderr, b"SUCCESS: Stopped workspace: example\n");
    for inside in [false, true] {
        let mut cmd = session(&f, &["attach", "example"]);
        if inside {
            cmd.env("TMUX", f.path.join("not-a-socket"));
        }
        assert_eq!(cmd.status().unwrap().code(), Some(9));
    }
    assert!(log(&f).contains("attach -d -t =example\n"));
    assert!(log(&f).contains("switch-client -t =example\n"));
}

#[test]
fn send_uses_stdin_and_does_not_replay_or_quote_an_unsuccessful_request() {
    let f = workspace();
    let input = "printf \"$word\"; echo 'b'\\\n\tsecond";
    let out = session(&f, &["exec", "example", input])
        .env("MODE", "bad")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert_eq!(
        out.stderr,
        b"ERROR: Failed to send command to workspace: example\n"
    );
    let calls = log(&f);
    assert_eq!(calls.matches("start-server ; source-file -").count(), 1);
    assert!(!calls.contains("printf"));
    let source = fs::read_to_string(f.path.join("source")).unwrap();
    assert_eq!(
        source,
        concat!(
            r#""send-keys" "-t" "=example:" "--" "printf \"\$word\"; echo 'b'\\\n\tsecond" "Enter""#,
            "\n"
        )
    );
    let before = calls.len();
    f.script("hack-cli-compat", "exit 23");
    registered(&f);
    fs::write(f.path.join(".hack/hack.env.json"), "{}").unwrap();
    for words in [
        &["exec", "example.env-staging", "pwd"][..],
        &["exec", "example", "--service", "db", "pwd"],
        &["exec", "example", "--env", "other", "pwd"],
    ] {
        let status = session(&f, words).status().unwrap();
        assert_eq!(status.code(), Some(23));
    }
    assert_eq!(log(&f).len(), before);
}

fn wait_for_exit(child: &mut std::process::Child) -> Option<i32> {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3) {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code();
        }
        thread::sleep(Duration::from_millis(10));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    panic!("CLI ignored the closed or paused reader");
}

#[test]
fn snapshot_interrupts_while_a_consumer_is_paused_and_idle_tail_detects_early_close() {
    let f = workspace();
    let marker = f.path.join("first");
    for pretty in [false, true] {
        for tail in [false, true] {
            let mut command = if tail {
                session(
                    &f,
                    &[
                        "tail",
                        "example",
                        "--interval-ms",
                        "10000",
                        "--max-ms",
                        "10000",
                    ],
                )
            } else {
                let mut cmd = session(&f, &["capture", "example"]);
                cmd.env("MODE", "large");
                cmd
            };
            if pretty {
                command.arg("--pretty");
            }
            let mut child = command.stdout(Stdio::piped()).spawn().unwrap();
            let started = Instant::now();
            // A new executable can be held for verification before main()
            // on Darwin. Do not send a signal until the fixture has run
            // and the paused reader really has output waiting in the pipe.
            loop {
                if marker.exists() {
                    if tail {
                        break;
                    }
                    use std::os::fd::AsRawFd;
                    let fd = child.stdout.as_ref().unwrap().as_raw_fd();
                    let mut pending: libc::c_int = 0;
                    // SAFETY: the output pipe is held by child and pending is writable.
                    if unsafe { libc::ioctl(fd, libc::FIONREAD as _, &raw mut pending) } == 0
                        && pending >= 4096
                    {
                        break;
                    }
                }
                if let Some(status) = child.try_wait().unwrap() {
                    panic!("child exited before capture was ready: {status}")
                }
                if started.elapsed() >= Duration::from_secs(25) {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("session never reached the capture fixture");
                }
                thread::sleep(Duration::from_millis(10));
            }
            if tail {
                drop(child.stdout.take());
                assert_eq!(wait_for_exit(&mut child), Some(0));
            } else {
                // SAFETY: The child cannot be reaped until wait_for_exit.
                let sent = unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
                assert_eq!(wait_for_exit(&mut child), Some(143));
                assert_eq!(sent, 0);
            }
            fs::remove_file(&marker).unwrap();
        }
    }
}

#[test]
fn timeouts_and_interrupts_cannot_be_interpreted_as_an_empty_session_list() {
    let f = workspace();
    let out = session(&f, &["panes", "example", "--json"])
        .env("MODE", "slow")
        .env("HACK_MUX_COMMAND_TIMEOUT_MS", "60")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["error"]["code"], "E_UNEXPECTED");
    assert!(
        result["error"]["message"]
            .as_str()
            .unwrap()
            .contains("outcome is unknown")
    );
    let mut child = session(
        &f,
        &[
            "tail",
            "example",
            "--interval-ms",
            "10000",
            "--max-ms",
            "10000",
        ],
    )
    .stdout(Stdio::null())
    .spawn()
    .unwrap();
    let began = Instant::now();
    while !f.path.join("first").exists() && began.elapsed() < Duration::from_secs(5) {
        thread::sleep(Duration::from_millis(10));
    }
    // SAFETY: This is the unreaped fixture process spawned above.
    let result = unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    let code = child.wait().unwrap().code();
    assert!(f.path.join("first").exists());
    assert_eq!(result, 0);
    assert_eq!(code, Some(143));
    assert!(began.elapsed() < Duration::from_secs(7));
}

#[test]
fn scoped_start_delivers_the_selected_values_only_on_tmux_standard_input() {
    let f = workspace();
    registered(&f);
    fs::write(f.path.join(".hack/hack.env.qa.yaml"),"version: 1\nsecretsprovider: project_key\nenvironment: qa\nvalues:\n  global:\n    ORDINAL: 77\n  db:\n    PORT: 789\n").unwrap();
    for (overlay, name, port, ordinal) in
        [("qa", "qa", "789", "77"), ("default", "base", "456", "23")]
    {
        let out = session(
            &f,
            &[
                "start",
                "example",
                "-d",
                "--env",
                overlay,
                "--service",
                "db",
                "--new",
            ],
        )
        .output()
        .unwrap();
        assert!(out.status.success(), "{out:?}");
        let name = format!("example.env-{name}.svc-db--2");
        assert_eq!(
            out.stdout,
            format!("Created workspace: {name}\n").as_bytes()
        );
        let source = fs::read_to_string(f.path.join("source")).unwrap();
        assert!(source.contains(&format!("\"-s\" \"{}\"", name.replace('.', "_"))));
        assert!(source.contains(&format!("@hack-workspace-name \"{name}\"")));
        assert!(source.contains("LABEL=other"));
        assert!(source.contains(&format!("PORT={port}")));
        assert!(source.contains(&format!("ORDINAL={ordinal}")));
        assert!(!source.contains("HACK_ENV_SECRET_KEY") && !source.contains("hello"));
        assert!(!log(&f).contains("LABEL="));
    }
    let before = log(&f);
    let out = session(&f, &["start", "example", "-d", "--service", "unlisted"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("Unknown env scope"));
    assert!(!String::from_utf8_lossy(&out.stderr).contains("unlisted"));
    assert_eq!(before, log(&f));
}

#[path = "common/pty.rs"]
mod pty;

#[test]
fn workspace_picker_never_attaches_after_cancellation_or_a_changed_selection() {
    let f = workspace();
    registered(&f);
    f.script("hack-cli-compat", "exit 23");
    let out = session(&f, &["--no-interactive"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("E_INTERACTIVE_REQUIRED"));
    let mut canceled = pty::Pty::spawn(&mut session(&f, &[]));
    canceled.until(|p| p.sent("Select workspace or project"));
    canceled.send(b"\r");
    canceled.until(|p| p.sent("attached elsewhere"));
    canceled.send(b"\x03");
    canceled.expect_exit(0);
    assert!(canceled.sent("Cancelled"));
    let mut changed = pty::Pty::spawn(&mut session(&f, &[]));
    changed.until(|p| p.sent("Select workspace or project"));
    fs::write(
        f.path.join(".hack/projects.json"),
        r#"{"version":1,"projects":[]}"#,
    )
    .unwrap();
    changed.send(b"j\r");
    changed.expect_exit(1);
    assert!(changed.sent("inputs changed"));
    assert!(
        log(&f)
            .lines()
            .all(|call| call.starts_with("list-sessions "))
    );
    assert!(!f.path.join("source").exists());
}

#[test]
fn workspace_picker_attaches_or_creates_an_isolated_copy_and_restores_tty() {
    let f = workspace();
    registered(&f);
    let mut detached = pty::Pty::spawn(&mut session(&f, &[]));
    detached.until(|p| p.sent("Select workspace or project"));
    detached.send(b"j\r");
    detached.expect_exit(9);
    assert!(log(&f).contains("attach -d -t =example-sibling"));
    let mut isolated = pty::Pty::spawn(&mut session(&f, &[]));
    isolated.until(|p| p.sent("Select workspace or project"));
    isolated.send(b"\r");
    isolated.until(|p| p.sent("attached elsewhere"));
    isolated.send(b"j\r");
    isolated.expect_exit(9);
    assert!(log(&f).contains("attach -d -t =example--2"));
    let source = fs::read_to_string(f.path.join("source")).unwrap();
    assert!(source.contains("ORDINAL=23"));
    assert!(!isolated.sent("ORDINAL="));
    let mut registered = pty::Pty::spawn(session(&f, &[]).env("MODE", "absent"));
    registered.until(|p| p.sent("Select workspace or project"));
    registered.send(b"\r");
    registered.expect_exit(9);
    assert!(registered.sent("Created workspace: example"));
}

fn deliveries(f: &Fixture) -> Vec<std::path::PathBuf> {
    fs::read_dir(&f.path)
        .unwrap()
        .flatten()
        .filter(|v| v.file_name().to_string_lossy().starts_with("hack-mux-env-"))
        .map(|v| v.path())
        .collect()
}
#[test]
fn private_session_exec_delivers_once_without_leaving_values_on_disk() {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    let f = workspace();
    registered(&f);
    let out = session(
        &f,
        &[
            "exec",
            "example",
            "--service",
            "db",
            "LABEL=override /usr/bin/printenv PORT",
        ],
    )
    .output()
    .unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = fs::read_to_string(f.path.join("source")).unwrap();
    assert!(text.contains("--internal-mux-environment"));
    assert!(!text.contains("PORT=456") && !text.contains("other") && !log(&f).contains("PORT=456"));
    let roots = deliveries(&f);
    assert_eq!(roots.len(), 1);
    let root = &roots[0];
    assert_eq!(root.metadata().unwrap().permissions().mode() & 0o777, 0o700);
    let address = root.join("deliver.sock");
    assert_eq!(fs::read_dir(root).unwrap().count(), 1);
    assert!(address.symlink_metadata().unwrap().file_type().is_socket());
    let mut cmd = f.cmd();
    cmd.arg("--internal-mux-environment").arg(&address)
        .args(["--","LABEL=override","/bin/sh","-c",r#"test ! -e "$1" && test "$LABEL" = override && test "$PORT" = 456 && test "$ORDINAL" = 23 && exit 37"#,"test"]).arg(&address);
    let delivered = cmd.output().unwrap();
    assert_eq!(delivered.status.code(), Some(37), "{delivered:?}");
    assert!(!root.exists());
    assert_eq!(cmd.output().unwrap().status.code(), Some(1));
}

#[test]
fn private_session_exec_releases_input_on_failure_and_checks_late_changes() {
    let f = workspace();
    registered(&f);
    f.script("hack-cli-compat", "echo replay > replay;exit 81");
    for mode in ["bad", "lost", "replaced", "after-send", "changed"] {
        registered(&f);
        let calls = log(&f).matches("source-file").count();
        let out = session(&f, &["exec", "example", "--service", "db", "pwd"])
            .env("MODE", mode)
            .output()
            .unwrap();
        assert!(!out.status.success(), "{mode}");
        assert_eq!(
            log(&f).matches("source-file").count(),
            calls + usize::from(mode != "changed")
        );
        assert!(deliveries(&f).is_empty(), "{mode}");
        assert!(!f.path.join("replay").exists());
        assert!(!String::from_utf8_lossy(&out.stderr).contains("PORT=456"));
    }
}

#[test]
fn previously_queued_private_inputs_are_exclusive_expiring_and_never_follow_links() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let f = workspace();
    let dir = f.path.join("hack-mux-env-queued");
    let input = dir.join("env.json");
    let result = f.path.join("observed");
    let stage = || {
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(&input, br#"{"ITEM":"example","ORDER":"old"}"#).unwrap();
        fs::set_permissions(&input, fs::Permissions::from_mode(0o600)).unwrap();
    };
    let read = || {
        let mut cmd = f.cmd();
        cmd.arg("--internal-mux-environment").arg(&input)
            .args(["--","ORDER=second","/bin/sh","-c",r#"test ! -e "$1" && test "$ORDER" = second && test "$ITEM" = example && echo once >> observed"#,"sh"]).arg(&input);
        cmd
    };
    stage();
    let mut children = (0..6).map(|_| read().spawn().unwrap()).collect::<Vec<_>>();
    let successes = children
        .iter_mut()
        .map(|p| p.wait().unwrap())
        .filter(|s| s.success())
        .count();
    assert_eq!(successes, 1);
    assert!(!dir.exists());
    stage();
    let file = fs::File::options().write(true).open(&input).unwrap();
    file.set_modified(std::time::SystemTime::now() - Duration::from_secs(601))
        .unwrap();
    drop(file);
    assert!(!read().status().unwrap().success());
    assert!(!dir.exists());
    stage();
    fs::set_permissions(&input, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!read().status().unwrap().success());
    let outside = f.path.join("unrelated");
    fs::rename(&input, &outside).unwrap();
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o600)).unwrap();
    symlink(&outside, &input).unwrap();
    assert!(!read().status().unwrap().success());
    assert!(input.is_symlink() && outside.is_file());
    assert_eq!(fs::read_to_string(result).unwrap(), "once\n");
}

#[test]
fn session_start_up_runs_the_current_binary_once_and_never_uses_another_hack_in_path() {
    let f = workspace();
    registered(&f);
    fs::create_dir(f.path.join("decoy")).unwrap();
    f.script("decoy/hack", "echo replaced >> other-cli; exit 82");
    f.script("docker", "echo queried >> attempts; exit 72");
    f.script(
        "hack-cli-compat",
        r#"test "$1" = up && test "$2" = -d || exit 88
echo compatibility >> attempts;exit 71"#,
    );
    fs::write(
        f.path.join(".hack/hack.config.json"),
        r#"{"name":"example","internal":{"dns":false,"tls":false}}"#,
    )
    .unwrap();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "name: example\nservices:\n  db:\n    image: scratch\n",
    )
    .unwrap();
    let out = session(
        &f,
        &[
            "start",
            "example",
            "--up",
            "--env",
            "base",
            "--service",
            "db",
            "-d",
        ],
    )
    .env(
        "PATH",
        std::env::join_paths([f.path.join("decoy"), f.path.clone()]).unwrap(),
    )
    .env("HACK_RUNTIME_BACKEND", "compose")
    .env("HACK_NO_INTERACTIVE", "1")
    .output()
    .unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(text.matches("Running hack up -d in").count(), 1);
    assert!(text.contains("Created workspace: example.env-base.svc-db"));
    assert!(!f.path.join("other-cli").exists());
    assert_eq!(log(&f).matches("source-file").count(), 1);
}
