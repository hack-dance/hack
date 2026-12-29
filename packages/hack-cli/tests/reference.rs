//! Differential checks run explicitly against a compiled TypeScript reference.
//! Run the Rust side in a separate directory containing no compatibility CLI.
mod common;
#[path = "reference/legacy_unset.rs"]
mod legacy_unset;
#[path = "reference/progress.rs"]
mod progress;
#[path = "common/pty.rs"]
mod pty;
use common::Fixture;
use pty::Pty;
use serde_json::{Value, json};
use std::{
    env, fs,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
};

fn setup(reference: bool) -> (Fixture, Command) {
    let f = Fixture::new();
    let path = if reference {
        let path = PathBuf::from(
            env::var_os("HACK_CLI_REFERENCE")
                .expect("set HACK_CLI_REFERENCE to the compiled TypeScript CLI"),
        );
        assert!(path.is_absolute() && path.is_file());
        path
    } else {
        f.binary.clone()
    };
    let mut cmd = if reference {
        f.command_at(&path)
    } else {
        f.cmd()
    };
    cmd.env("HACK_HOME", f.path.join("state"))
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HACK_DISABLE_KEYCHAIN", "1");
    fs::create_dir(f.path.join("state")).unwrap();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "name: orchard\nservices:\n  web:\n    image: scratch\n",
    )
    .unwrap();
    fs::write(
        f.path.join(".hack/hack.config.json"),
        r#"{"name":"orchard","dev_host":"orchard.hack","internal":{"dns":false,"tls":false}}"#,
    )
    .unwrap();
    f.script("docker",r#"
case "$1" in
 info) echo fixture-daemon;;
 compose)
   case " $* " in
     *" ps "*) echo "{\"ID\":\"a1\",\"Service\":\"web\",\"Name\":\"orchard-web-1\",\"Project\":\"orchard\",\"State\":\"running\",\"Labels\":{\"com.docker.compose.project.working_dir\":\"$HOME/.hack\"}}";;
     *" exec "*|*" run "*)
        test -t 0 && test -t 1 && test -t 2 || exit 91
        printf '%s\000' "$@" >> "$HOME/actions"
        echo connected
        read -r input
        echo "received:$input"
        exit 23 ;;
     *" up "*|*" down "*) printf '%s\000' "$@" >> "$HOME/actions";;
     *" version "*) echo 2.36.2;;
   esac ;;
 ps) case " $* " in *" --all --no-trunc "*) echo "{\"ID\":\"a1\",\"Service\":\"web\",\"State\":\"running\",\"Labels\":{\"com.docker.compose.project.working_dir\":\"$HOME/.hack\"}}";; esac ;;
 inspect) echo '{"Id":"a1","State":{"Status":"running","StartedAt":"2026-01-02T00:00:00Z"}}';;
 stop) printf '%s\000' "$@" >> "$HOME/actions";echo a1;;
esac
exit 0
"#);
    (f, cmd)
}

fn actions(f: &Fixture) -> String {
    fs::read_to_string(f.path.join("actions"))
        .unwrap()
        .replace(f.path.to_str().unwrap(), "<project>")
}
fn terminal(reference: bool, verb: &str) -> (String, Vec<u8>) {
    let (f, mut command) = setup(reference);
    let mut p = Pty::spawn(command.args([
        "--no-interactive",
        verb,
        "web",
        "tool",
        "--",
        "literal value",
    ]));
    p.until(|p| p.sent("connected"));
    p.send(b"input from terminal\n");
    p.expect_exit(23);
    assert!(p.sent("received:input from terminal"));
    let args = actions(&f);
    assert_eq!(args.split('\0').filter(|s| *s == verb).count(), 1);
    (args, p.bytes.clone())
}

#[test]
#[ignore = "requires the compiled TypeScript CLI"]
fn foreground_argv_exit_streams_and_terminal_restoration() {
    for verb in ["exec", "run"] {
        let ts = terminal(true, verb);
        let rust = terminal(false, verb);
        assert_eq!(rust, ts, "{verb}");
    }
}

fn lifecycle(reference: bool, argv: &[&str]) -> Value {
    let (f, mut cmd) = setup(reference);
    cmd.arg("--no-interactive").args(argv).arg("--json");
    if argv.first() != Some(&"env") {
        cmd.args(["--target", "local", "--expect-compose-project", "orchard"]);
    }
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{argv:?} {out:?}");
    let mut response: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(response["ok"], true);
    response["data"]
        .as_object_mut()
        .unwrap()
        .remove("durationMs");
    if argv.first() == Some(&"down") {
        let at = response["data"]
            .as_object_mut()
            .unwrap()
            .remove("stoppedAt")
            .unwrap();
        assert!(at.as_str().is_some_and(|s| s.ends_with('Z')));
    }
    let metadata =
        fs::read_to_string(f.path.join(".hack/.internal/compose.runtime.override.yml")).ok();
    json!([
        response,
        actions(&f),
        String::from_utf8(out.stderr).unwrap(),
        metadata
    ])
}

#[test]
#[ignore = "requires the compiled TypeScript CLI"]
fn selected_and_whole_project_launches() {
    for args in [
        &["up", "-d"][..],
        &["restart"],
        &["up", "-d", "web"],
        &["restart", "web"],
        &["down", "--service", "web"],
        &["env", "apply", "--service", "web"],
        &["env", "apply"],
    ] {
        assert_eq!(lifecycle(false, args), lifecycle(true, args), "{args:?}");
    }
}

fn mutation(reference: bool, input: &str) -> (Vec<u8>, Vec<u8>, Vec<u8>, u32) {
    use std::os::unix::fs::PermissionsExt;
    let (f, mut cmd) = setup(reference);
    fs::write(
        f.path.join(".hack/hack.env.default.yaml"),
        "version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues: {}\n",
    )
    .unwrap();
    let mut child = cmd
        .args([
            "env",
            "set",
            "--local",
            "--service",
            "web",
            "--value-stdin",
            "MODE",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let file = f.path.join(".hack/hack.env.local.yaml");
    let mode = file.metadata().unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let output = String::from_utf8(out.stdout)
        .unwrap()
        .replace(f.path.to_str().unwrap(), "<project>");
    (
        output.into_bytes(),
        out.stderr,
        fs::read(file).unwrap(),
        mode,
    )
}

#[test]
#[ignore = "requires the compiled TypeScript CLI"]
fn managed_stdin_uses_the_same_private_format() {
    for input in [
        "true\n",
        "003\n",
        "a: b\n",
        "first\nsecond\n",
        "\u{feff}plain\r\n",
    ] {
        assert_eq!(mutation(false, input), mutation(true, input));
    }
}

#[test]
#[ignore = "requires the compiled TypeScript CLI"]
fn read_reference_ciphertext_only_in_its_original_context() {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    for version in [1, 2] {
        let (f, mut producer) = setup(true);
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).unwrap();
        let prefix = if version == 2 { "hack-env-key-v2:" } else { "" };
        let key = format!("{prefix}{}", URL_SAFE_NO_PAD.encode(bytes));
        let mut child = producer
            .args([
                "env",
                "add",
                "ITEM",
                "--value-stdin",
                "--secret",
                "--key-env",
                "SYNTHETIC_ENV",
                "--service",
                "web",
                "--env",
                "qa",
                "--local",
            ])
            .env("SYNTHETIC_ENV", &key)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"fixture-value\n")
            .unwrap();
        let created = child.wait_with_output().unwrap();
        assert!(
            created.status.success(),
            "reference writer failed for format {version}"
        );
        let query = |name: &str| {
            f.cmd()
                .args([
                    "env",
                    "get",
                    name,
                    "--service",
                    "web",
                    "--env",
                    "qa",
                    "--key-env",
                    "SYNTHETIC_ENV",
                ])
                .env("SYNTHETIC_ENV", &key)
                .output()
                .unwrap()
        };
        let got = query("ITEM");
        assert!(got.status.success() && got.stderr.is_empty());
        assert_eq!(got.stdout, b"fixture-value");
        let meta = f
            .cmd()
            .args([
                "env",
                "list",
                "--service",
                "web",
                "--env",
                "qa",
                "--key-env",
                "SYNTHETIC_ENV",
                "--json",
                "--plaintext-values",
            ])
            .env("SYNTHETIC_ENV", &key)
            .output()
            .unwrap();
        assert!(meta.status.success() && meta.stderr.is_empty());
        let text = String::from_utf8(meta.stdout).unwrap();
        assert!(
            !text.contains(&key) && !text.contains("fixture-value") && !text.contains("secure:")
        );
        let report: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(report["key_state"], "ok");
        assert_eq!(report["key_source"]["origin"], "override");
        let file = f.path.join(".hack/hack.env.qa.local.yaml");
        let text = fs::read_to_string(&file).unwrap();
        assert!(text.contains(&format!("version: {version}")));
        assert!(!text.contains(&key) && !text.contains("fixture-value"));

        let from_rust = |input: &[u8]| {
            let mut child = f
                .cmd()
                .args([
                    "env",
                    "set",
                    "--value-stdin",
                    "--secret",
                    "--key-env",
                    "SYNTHETIC_ENV",
                    "--local",
                    "--service",
                    "web",
                    "--env",
                    "qa",
                    "ITEM",
                ])
                .env("SYNTHETIC_ENV", &key)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(input).unwrap();
            let done = child.wait_with_output().unwrap();
            assert!(done.status.success() && done.stderr.is_empty());
            let result = fs::read_to_string(&file).unwrap();
            assert!(!result.contains(&key) && !result.contains("fixture-value"));
            result
        };
        assert!(from_rust(b"fixture-value\n") == text);
        let updated = from_rust(b"fixture-value-2\n");
        assert!(updated != text && from_rust(b"fixture-value-2\n") == updated);
        let reader = f
            .command_at(std::path::Path::new(producer.get_program()))
            .args([
                "env",
                "get",
                "ITEM",
                "--key-env",
                "SYNTHETIC_ENV",
                "--env",
                "qa",
                "--service",
                "web",
            ])
            .env("SYNTHETIC_ENV", &key)
            .output()
            .unwrap();
        assert!(
            reader.status.success()
                && reader.stderr.is_empty()
                && reader.stdout == b"fixture-value-2"
        );
        fs::write(file, text.replace("ITEM:", "MOVED:")).unwrap();
        let moved = query("MOVED");
        if version == 2 {
            assert_eq!(moved.status.code(), Some(1));
            assert!(
                moved.stdout.is_empty() && !String::from_utf8_lossy(&moved.stderr).contains(&key)
            )
        } else {
            assert!(moved.status.success() && moved.stdout == b"fixture-value")
        }
    }
}

fn prompt_workflow(reference: bool) {
    let (f, cmd) = setup(reference);
    if !reference {
        f.script("hack-cli-compat", "echo replay > replay;exit 81");
    }
    let start = |args: &[&str]| {
        Pty::spawn(
            f.command_at(std::path::Path::new(cmd.get_program()))
                .env("HACK_HOME", f.path.join("state"))
                .args(args),
        )
    };
    let layer = f.path.join(".hack/hack.env.default.yaml");
    let mut canceled = start(&["env", "add", "ITEM", "--secret"]);
    canceled.until(|p| p.sent("Value for secret \"ITEM\":"));
    canceled.send(b"synthetic-hidden");
    canceled.send(b"\x03");
    canceled.expect_exit(1);
    assert!(canceled.sent("Canceled") && !canceled.sent("synthetic-hidden"));
    assert!(!layer.exists() && !f.path.join(".hack.secret.key").exists());

    let mut wizard = start(&["env", "add"]);
    wizard.until(|p| p.sent("Value kind:"));
    wizard.send(b"\x1b[B\r");
    wizard.until(|p| p.sent("Target scope:"));
    wizard.send(b"\x1b[B\r");
    wizard.until(|p| p.sent("Env key:"));
    wizard.send(b"ITEM\r");
    wizard.until(|p| p.sent("Secret value:"));
    wizard.send(b"synthetic-hidden\r");
    wizard.expect_exit(0);
    assert!(!wizard.sent("synthetic-hidden"));
    let before = fs::read(&layer).unwrap();
    assert!(!String::from_utf8_lossy(&before).contains("synthetic-hidden"));
    let get = || {
        f.cmd()
            .args(["env", "get", "ITEM", "--service", "web"])
            .output()
            .unwrap()
    };
    let value = get();
    assert!(value.status.success() && value.stdout == b"synthetic-hidden");

    let mut update = start(&["env", "set", "web.ITEM", "--secret"]);
    update.until(|p| p.sent("Value for secret \"ITEM\":"));
    update.send(b"another-fixture\r");
    update.expect_exit(0);
    assert!(!update.sent("another-fixture") && get().stdout == b"another-fixture");
    for flag in ["--show-values", "--show-secrets"] {
        let mut reveal = start(&["env", "list", "--json", flag, "--service", "web"]);
        reveal.expect_exit(0);
        let listed: Value = serde_json::from_slice(&reveal.bytes).expect("terminal listing");
        assert!(listed["vars"][0]["value"] == "another-fixture");
        assert_eq!(listed["materialized"], json!({}));
        assert!(listed.get("materialized_keys").is_none());

        let mut global = start(&["env", "list", flag]);
        global.expect_exit(0);
        assert!(!global.sent("another-fixture"));
        let mut redacted = start(&["--no-interactive", "env", "list", flag, "--service", "web"]);
        redacted.expect_exit(1);
        assert!(!redacted.sent("another-fixture"));
    }
    let original = fs::read(&layer).unwrap();

    for (answer, code) in [(b'n', 0), (3, 1), (b'\r', 0)] {
        let mut unset = start(&["env", "unset", "ITEM", "--service", "web"]);
        unset.until(|p| p.sent("Unset \"ITEM\" from web in default?"));
        unset.send(&[answer]);
        unset.expect_exit(code);
        if answer == b'\r' {
            assert!(!get().status.success());
        } else {
            assert!(fs::read(&layer).unwrap() == original);
        }
    }
    assert!(!f.path.join("replay").exists());
}

#[test]
#[ignore = "requires the compiled TypeScript CLI"]
fn both_terminals_hide_values_cancel_restore_and_confirm_the_same_mutations() {
    prompt_workflow(true);
    prompt_workflow(false);
}

#[test]
#[ignore = "requires a compiled TypeScript reference, keychain disabled"]
fn keychain_prompts_and_noninteractive_confirmation_never_consume_a_pipe() {
    for reference in [false, true] {
        let (f, cmd) = setup(reference);
        let command = || f.command_at(std::path::Path::new(cmd.get_program()));
        for action in ["get", "set", "delete"] {
            let out = command()
                .args(["secrets", action])
                .stdin(Stdio::null())
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(1));
            assert!(out.stdout.is_empty());
            assert!(
                String::from_utf8(out.stderr)
                    .unwrap()
                    .contains("E_INTERACTIVE_REQUIRED")
            );
        }
        let mut secret =
            Pty::spawn(command().args(["secrets", "set", "entry", "--service", "sample"]));
        secret.until(|p| p.sent("Value for \"entry\" (sample):"));
        secret.send(b"nonprinting-fixture\r");
        secret.expect_exit(1);
        assert!(!secret.sent("nonprinting-fixture") && secret.sent("Keychain access is disabled"));
        let mut delete = Pty::spawn(command().args(["secrets", "delete", "entry"]));
        delete.until(|p| p.sent("Delete secret"));
        delete.send(b"\r");
        delete.expect_exit(0);
        assert!(!delete.sent("Keychain access"));
    }
}

#[test]
#[ignore = "requires the compiled TypeScript CLI and its matching compiler"]
fn init_writes_matching_project_files_and_follow_up_commands() {
    for form in ["--native", "--compose"] {
        for engine in ["native", "compose"] {
            let run = |reference| {
                let (f, mut cmd) = setup(reference);
                if !reference {
                    // A versioned init checks its sibling compiler before writing.
                    let reference = PathBuf::from(env::var_os("HACK_CLI_REFERENCE").unwrap());
                    let sibling = "hack-config-compiler";
                    fs::copy(reference.with_file_name(sibling), f.path.join(sibling)).unwrap();
                }
                let app = f.path.join("app");
                fs::create_dir(&app).unwrap();
                let result = cmd
                    .current_dir(&app)
                    .env("HACK_RUNTIME_BACKEND", engine)
                    .args([
                        "init",
                        "--auto",
                        "--manual",
                        form,
                        "--name",
                        "Sample API",
                        "--oauth",
                    ])
                    .output()
                    .unwrap();
                assert!(
                    result.status.success(),
                    "{form}/{engine}: {}",
                    String::from_utf8_lossy(&result.stderr)
                );
                let paths = [
                    ".gitignore",
                    "README.md",
                    "hack.env.default.yaml",
                    "hack.config.json",
                    "docker-compose.yml",
                ];
                let files = paths.map(|p| fs::read(app.join(".hack").join(p)).ok());
                (files, result.stdout, result.stderr)
            };
            assert_eq!(run(false), run(true), "{form} {engine}");
        }
    }
}

#[test]
#[ignore = "requires the compiled TypeScript CLI"]
fn agent_prompts_match_for_fresh_existing_nested_and_dep_pin_inventory() {
    for existing in [true, false] {
        let run = |reference| {
            let (f, mut cmd) = setup(reference);
            if !existing {
                fs::rename(f.path.join(".hack"), f.path.join(".other")).unwrap();
            }
            fs::create_dir_all(f.path.join("apps/api")).unwrap();
            for (name, value) in [
                (
                    "package.json",
                    r#"{"name":"root","engines":{"node":"fixture-private"},"scripts":{"dev":"start","db:seed":"prepare"}}"#,
                ),
                (
                    "apps/api/package.json",
                    r#"{"name":"api","scripts":{"dev":"vite","prepare":"prisma generate"}}"#,
                ),
                ("apps/api/yarn.lock", "fixture-private"),
                ("bun.lock", "fixture-private"),
                (".env.local", "fixture-private"),
                (".nvmrc", "fixture-private"),
                ("apps/api/Cargo.toml", "fixture-private"),
                ("Dockerfile", "fixture-private"),
                ("apps/api/schema.sql", "fixture-private"),
                ("compose.yaml", "services: {web: {}, api: {}}"),
            ] {
                fs::write(f.path.join(name), value).unwrap();
            }
            cmd.env("PATH", &f.path)
                .args(["agent", "init", "--client", "print"]);
            if existing {
                cmd.current_dir(f.path.join("apps/api"));
            }
            let result = cmd.output().unwrap();
            assert!(result.status.success());
            let text = String::from_utf8(result.stdout)
                .unwrap()
                .replace(f.path.to_str().unwrap(), "<root>");
            assert!(!text.contains("fixture-private"));
            assert!(text.contains("apps/api/yarn.lock"));
            assert!(text.contains("services: api, web"));
            assert!(text.contains("apps/api (api): prepare -> prisma generate"));
            assert_eq!(text.contains("(project: orchard)"), existing);
            (text, result.stderr)
        };
        assert_eq!(run(false), run(true));
    }
}

#[test]
#[ignore = "requires the compiled TypeScript CLI"]
fn compose_settings_and_invalid_selectors_match_on_both_streams() {
    let run = |reference| {
        let (f, cmd) = setup(reference);
        let config = f.path.join(".hack/hack.config.json");
        let mut records = vec![];
        for (doc, argv) in [
            ("{}", &["config", "validate", "--json"][..]),
            (
                r#"{"ownership":{"mode":"unknown"},"localDirectories":["sub","sub/logs"]}"#,
                &["config", "validate", "--json"],
            ),
            (r#"{"requires":{}}"#, &["config", "validate"]),
            ("{}", &["env", "get", "--project", "KEY=bad"]),
            ("{}", &["config", "validate", "--env", "KEY=bad"]),
        ] {
            fs::write(&config, doc).unwrap();
            let out = f
                .command_at(std::path::Path::new(cmd.get_program()))
                .args(argv)
                .output()
                .unwrap();
            assert!(!String::from_utf8_lossy(&out.stderr).contains("KEY=bad"));
            records.push((out.status.code(), out.stdout, out.stderr));
        }
        records
    };
    assert_eq!(run(false), run(true));
}

#[test]
#[ignore = "requires the compiled TypeScript CLI"]
fn both_clis_share_private_migration_receipts_and_upgrade_snapshots() {
    let reference = PathBuf::from(env::var_os("HACK_CLI_REFERENCE").unwrap());
    for (first, declared) in [(true, false), (false, false), (false, true), (true, true)] {
        let f = Fixture::new();
        let root = f.path.join("checkout");
        let dir = root.join(".hack");
        fs::create_dir_all(&dir).unwrap();
        let original = "services:\n  web:\n    image: scratch\n    env_file: [.env]\n";
        fs::write(dir.join("docker-compose.yml"), original).unwrap();
        fs::write(dir.join(".env"), "LABEL='two words'\n").unwrap();
        if declared {
            fs::write(
                dir.join("hack.config.json"),
                r#"{"name":"demo","dev_host":"demo.hack"}"#,
            )
            .unwrap();
            fs::write(
                dir.join("hack.env.json"),
                r#"{"version":1,"vars":[{"key":"LABEL","services":["web"]}]}"#,
            )
            .unwrap();
        }
        let run = |reference_first: bool, argv: &[&str]| {
            let binary = if reference_first {
                &reference
            } else {
                &f.binary
            };
            let output = f
                .command_at(binary)
                .current_dir(&root)
                .env("HACK_HOME", f.path.join("state"))
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args(["env", "migrate", "--json"])
                .args(argv)
                .output()
                .unwrap();
            assert!(output.status.success());
            assert!(output.stderr.is_empty());
            assert!(!String::from_utf8_lossy(&output.stdout).contains("two words"));
            let result: Value = serde_json::from_slice(&output.stdout).unwrap();
            result["data"].clone()
        };
        assert_eq!(run(first, &[]), run(!first, &[]));
        let applied = run(first, &["--apply"]);
        assert_eq!(applied["status"], "applied");
        assert_eq!(run(!first, &[])["status"], "complete");
        let again = run(!first, &["--apply"]);
        assert_eq!(again["status"], "already_complete");
        assert_eq!(applied["manifestPath"], again["manifestPath"]);
        let manifest = applied["manifestPath"].as_str().unwrap();
        assert_eq!(
            run(!first, &["--rollback-manifest", manifest])["status"],
            "restored"
        );
        assert_eq!(
            fs::read_to_string(dir.join("docker-compose.yml")).unwrap(),
            original
        );
        assert!(!dir.join("hack.env.local.yaml").exists());
    }
}

#[test]
#[ignore = "requires the compiled TypeScript CLI"]
fn editor_reports_share_revisions_positions_and_private_slots() {
    let f = Fixture::new();
    let dir = f.path.join(".hack");
    let reference = PathBuf::from(env::var_os("HACK_CLI_REFERENCE").unwrap());
    fs::write(dir.join("docker-compose.yml"),"services:\n  web:\n    image: app\n    depends_on: [api]\n    environment:\n      TOKEN: withheld-sample\n").unwrap();
    fs::write(dir.join("hack.env.local.yaml"),"version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    SIZE: 1\n    TOKEN: withheld-sample\n").unwrap();
    let read = |binary: &std::path::Path| {
        let out = f
            .command_at(binary)
            .env("HACK_HOME", f.path.join("state"))
            .args(["config", "show", "--json", "--branch", "preview"])
            .output()
            .unwrap();
        assert!(out.status.success());
        assert!(out.stderr.is_empty());
        assert!(!String::from_utf8_lossy(&out.stdout).contains("withheld-sample"));
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    for source in [
        r#"{"name":"café","startup":["withheld-sample"],"dev_host":"web.hack"}"#,
        "{\n\"name\":true,\n\"name\":false}",
    ] {
        fs::write(dir.join("hack.config.json"), source).unwrap();
        assert_eq!(read(&reference), read(&f.binary));
    }
}

#[test]
#[ignore = "requires the compiled TypeScript CLI"]
fn editor_requests_revisions_and_migration_journals_are_interoperable() {
    let reference = PathBuf::from(env::var_os("HACK_CLI_REFERENCE").unwrap());
    for rust_first in [true, false] {
        let f = Fixture::new();
        let root = f.path.join("work");
        let dir = root.join(".hack");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("docker-compose.yml"),
            "services:\n  web: {image: scratch}\n",
        )
        .unwrap();
        fs::write(
            dir.join("hack.config.json"),
            r#"{"name":"sample","defaultEnvConfig":"qa","dev_host":"sample.hack"}"#,
        )
        .unwrap();
        fs::write(
            dir.join("hack.env.json"),
            r#"{"version":1,"vars":[{"key":"THEME","services":["web"]}]}"#,
        )
        .unwrap();
        fs::write(dir.join(".env"), "THEME=day\n").unwrap();
        fs::write(dir.join(".env.qa"), "THEME=night\n").unwrap();
        let run = |rust: bool, verb: &str, input: Option<&Value>| {
            let mut cmd = f.command_at(if rust { &f.binary } else { &reference });
            cmd.current_dir(&root)
                .env("HACK_HOME", f.path.join("state"))
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args(["config", verb, "--json"]);
            if verb == "validate" {
                cmd.arg("--stdin");
            }
            let mut child = cmd
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            if let Some(patch) = input {
                serde_json::to_writer(child.stdin.take().unwrap(), patch).unwrap();
            }
            let result = child.wait_with_output().unwrap();
            assert!(
                result.stderr.is_empty()
                    && !String::from_utf8_lossy(&result.stdout).contains("withheld-sample")
            );
            let response: Value = serde_json::from_slice(&result.stdout).unwrap();
            assert_eq!(response["ok"], result.status.success());
            response
        };
        let before = run(!rust_first, "show", None);
        let base: serde_json::Map<String, Value> = before["data"]["layers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row["id"].as_str().unwrap().to_owned(),
                    row["revision"].clone(),
                )
            })
            .collect();
        let patch = json!({"base":base,"changes":[
           {"layer":"1","kind":"project","path":"name","value":"changed"},
           {"layer":"5","kind":"env","scope":"web","key":"ITEM","value":"withheld-sample","secret":true}
        ]});
        assert_eq!(
            run(rust_first, "validate", Some(&patch)),
            run(!rust_first, "validate", Some(&patch))
        );
        assert!(!dir.join("hack.env.local.yaml").exists());
        let applied = run(rust_first, "apply", Some(&patch));
        assert_eq!(
            applied["ok"], true,
            "Rust first {rust_first}, code {}, changed {}",
            applied["error"]["code"], applied["error"]["detail"]["changed"]
        );
        let other = run(!rust_first, "show", None);
        assert_eq!(other["data"]["project"]["name"], "changed");
        assert_eq!(run(rust_first, "show", None), other);
        assert_eq!(
            run(!rust_first, "apply", Some(&patch))["error"]["code"],
            "E_CONFLICT"
        );
    }
}

#[test]
#[ignore = "requires the compiled TypeScript CLI"]
fn first_use_keeps_the_contract_on_decline_and_never_replays_a_child() {
    for reference in [false, true] {
        for verb in ["env", "up", "run", "exec"] {
            for choice in ["migrate", "keep", "cancel"] {
                let (f, mut cmd) = setup(reference);
                let root = f.path.join("checkout");
                fs::create_dir(&root).unwrap();
                let dir = root.join(".hack");
                fs::rename(f.path.join(".hack"), &dir).unwrap();
                fs::write(
                    dir.join("hack.env.json"),
                    r#"{"version":1,"vars":[{"key":"LABEL"},{"key":"BANNER","services":["web"]}]}"#,
                )
                .unwrap();
                fs::write(dir.join(".env"), "LABEL=orchard\nBANNER=sample-marker\n").unwrap();
                f.script("hack-cli-compat", r#"echo replay > "$HOME/replay";exit 85"#);
                f.script("docker",r#"
case "$1" in
 info) echo fixture-daemon;;
 compose) case " $* " in
   *" up --no-start "*) echo prepared >> "$HOME/actions";;
   *" up "*|*" exec "*|*" run "*)
     echo once >> "$HOME/actions"
     if test "$LABEL" != orchard;then exit 90;fi;;
   *" ps "*) echo "{\"ID\":\"a1\",\"Service\":\"web\",\"Name\":\"orchard-web-1\",\"Project\":\"orchard\",\"State\":\"running\",\"Labels\":{\"com.docker.compose.project.working_dir\":\"$HOME/.hack\"}}";;
   *" version "*) echo 2.36.2;;
 esac;;
 ps) case " $* " in *" --all --no-trunc "*) echo "{\"ID\":\"a1\",\"Service\":\"web\",\"State\":\"running\",\"Labels\":{\"com.docker.compose.project.working_dir\":\"$HOME/.hack\"}}";; esac;;
 inspect) echo '{"Id":"a1","State":{"Status":"running","StartedAt":"2026-01-02T00:00:00Z"}}';;
esac
exit 0"#);
                cmd.current_dir(&root).env("HOME", &root);
                match verb{
                    "env"=>cmd.args(["env","exec","--service","web","--","/bin/sh","-c",r#"test "$LABEL" = orchard && test "$BANNER" = sample-marker && echo once >> "$HOME/actions""#]),
                    "up"=>cmd.args(["up","-d"]),
                    _=>cmd.args([verb,"web","--","/bin/true"]),
                };
                let mut p = Pty::spawn(&mut cmd);
                let prompt = "Legacy env format detected";
                // New binaries in each disposable checkout can incur a cold
                // launch on macOS. Wait for the actual prompt on each side.
                let timeout = if cfg!(target_os = "macos") { 30 } else { 10 };
                let side = if reference { "reference" } else { "Rust" };
                p.until_within(
                    std::time::Duration::from_secs(timeout),
                    &format!("{side} {verb} {choice} prompt"),
                    |p| p.sent(prompt),
                );
                let cancel = choice == "cancel";
                let migrate = choice == "migrate";
                p.send(if cancel {
                    b"\x03"
                } else if migrate {
                    b"\r"
                } else {
                    b"n"
                });
                if reference && choice == "keep" && matches!(verb, "exec" | "run") {
                    // The reference prompts at both preflight and delivery.
                    p.until(|p| String::from_utf8_lossy(&p.bytes).matches(prompt).count() >= 2);
                    p.send(b"n")
                }
                p.expect_exit(i32::from(cancel));
                assert!(!p.sent("sample-marker"));
                assert_eq!(
                    dir.join("hack.env.local.yaml").exists(),
                    migrate,
                    "{verb} {choice}"
                );
                assert_eq!(
                    fs::read_to_string(root.join("actions")).unwrap_or_default(),
                    if cancel {
                        ""
                    } else if verb == "up" {
                        "prepared\nonce\n"
                    } else {
                        "once\n"
                    },
                    "{verb} {choice}"
                );
                assert!(!root.join("replay").exists());
            }
        }
    }
}

#[test]
#[ignore = "requires the compiled TypeScript CLI"]
fn attached_up_groups_streams_and_forwards_one_terminal_input() {
    let mut previous = None;
    for reference in [true, false] {
        let (f, mut cmd) = setup(reference);
        f.script("hack-cli-compat", "exit 81");
        f.script("docker",r#"
case "$1" in
 info) echo fixture-daemon;;
 compose) case " $* " in
  *" version "*) echo 2.36.2;;
  *" up "*)
    test -t 0 && ! test -t 1 && ! test -t 2 || exit 90
    printf '%s\000' "$@" >> "$HOME/actions"
    echo 'web  | {'
    echo 'db   | ready'
    read -r input
    test "$input" = proceed || exit 91
    echo 'web  |   "started":true'
    echo 'web  | }'
    printf 'last line'
    echo progress >&2
    exit 19;;
  *" ps "*) echo "{\"ID\":\"a1\",\"Service\":\"web\",\"State\":\"running\",\"Labels\":{\"com.docker.compose.project.working_dir\":\"$HOME/.hack\"}}" ;;
 esac ;;
esac
exit 0"#);
        let mut term = Pty::spawn(cmd.args(["up"]));
        term.until(|p| p.sent("db   | ready"));
        assert!(!term.sent("web  | {"));
        term.send(b"proceed\n");
        term.expect_exit(19);
        for message in [
            "web  | {",
            "last line",
            "progress",
            "docker compose up failed (exit 19)",
        ] {
            assert!(term.sent(message), "{message}")
        }
        let argv = actions(&f);
        assert!(argv.ends_with("up\0"));
        if let Some(expected) = previous.replace(argv.clone()) {
            assert_eq!(expected, argv);
        }
    }
}

#[test]
#[ignore = "requires the compiled TypeScript CLI"]
fn workspace_picker_confirms_detaching_and_restores_the_terminal() {
    for reference in [true, false] {
        let (f, cmd) = setup(reference);
        if !reference {
            f.script("hack-cli-compat", "echo replay > replay; exit 81");
        }
        f.script("tmux",r#"
case " $* " in
  *" list-sessions "*) printf 'other\t0\t/tmp\t1\t10\nrunning\t1\t/tmp\t1\t11\n';;
  *" attach "*) for target in "$@"; do :; done; echo "$target" | /usr/bin/tr -d '=' >> attached; exit 9;;
  *) echo unexpected >> attached; exit 8;;
esac
"#);
        let start = || {
            Pty::spawn(
                f.command_at(std::path::Path::new(cmd.get_program()))
                    .env("HACK_HOME", f.path.join("state"))
                    .arg("session"),
            )
        };
        let mut cancel = start();
        cancel.until(|p| p.sent("Select workspace or project"));
        cancel.send(b"\r");
        cancel.until(|p| p.sent("attached elsewhere"));
        cancel.send(b"\x03");
        cancel.expect_exit(0);
        assert!(cancel.sent("Cancelled"));
        assert!(!f.path.join("attached").exists());

        for (keys, expected) in [
            (b"\r".as_slice(), "running\n"),
            (b"\x1b[B\r".as_slice(), "running\nother\n"),
        ] {
            let mut choose = start();
            choose.until(|p| p.sent("Select workspace or project"));
            choose.send(keys);
            if expected == "running\n" {
                choose.until(|p| p.sent("attached elsewhere"));
                choose.send(b"\r");
            }
            choose.expect_exit(9);
            assert_eq!(
                fs::read_to_string(f.path.join("attached")).unwrap(),
                expected
            );
        }
        assert!(!f.path.join("replay").exists());
    }
}

#[test]
#[ignore = "requires the compiled TypeScript CLI"]
fn scoped_tmux_commands_consume_an_input_once_and_keep_the_pane_foreground() {
    for reference in [true, false] {
        let (f, cmd) = setup(reference);
        if !reference {
            f.script("hack-cli-compat", "echo replay > replay; exit 81");
        }
        f.script(
            "tmux",
            r#"
case " $* " in
 *" list-sessions "*) printf 'orchard\t0\t%s\t1\t101\n' "$HOME";;
 *" source-file "*) /bin/cat > wire;;
esac
"#,
        );
        fs::write(f.path.join(".hack/hack.env.default.yaml"),"version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    CHECK: first\n  web:\n    CHECK: plum\n").unwrap();
        let make = || {
            let mut c = f.command_at(std::path::Path::new(cmd.get_program()));
            c.env("HACK_HOME", f.path.join("state"))
                .env("HACK_DISABLE_KEYCHAIN", "1");
            c
        };
        for interrupt in [false, true] {
            let out = make()
                .args([
                    "session",
                    "exec",
                    "orchard",
                    "--service",
                    "web",
                    "ORDER=second /bin/sh",
                ])
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            let wire = fs::read_to_string(f.path.join("wire")).unwrap();
            let root = fs::read_dir(&f.path)
                .unwrap()
                .flatten()
                .find(|e| e.file_name().to_string_lossy().starts_with("hack-mux-env-"))
                .unwrap()
                .path();
            let path = fs::read_dir(&root).unwrap().next().unwrap().unwrap().path();
            assert!(wire.contains(path.to_str().unwrap()) && !wire.contains("plum"));
            let mut launch = make();
            launch.arg("--internal-mux-environment").arg(&path).args(["--","ORDER=second","/bin/sh","-c",
                r#"test -t 0 && test -t 1 && test "$ORDER" = second && test "$CHECK" = plum && test ! -e "$1" || exit 87
trap 'exit 47' INT
echo listening
read -r word
test "$word" = finish && exit 23
exit 88"#,"pane"]).arg(&path);
            let mut terminal = Pty::spawn(&mut launch);
            terminal.until(|p| p.sent("listening"));
            assert!(!root.exists());
            let replay = make()
                .arg("--internal-mux-environment")
                .arg(&path)
                .args(["--", "/bin/sh", "-c", "echo replay > replay"])
                .output()
                .unwrap();
            assert!(!replay.status.success());
            if interrupt {
                terminal.send(b"\x03");
                terminal.expect_exit(47);
            } else {
                terminal.send(b"finish\r");
                terminal.expect_exit(23);
            }
            assert!(!terminal.sent("plum") && !f.path.join("replay").exists());
        }
    }
}

#[test]
#[ignore = "requires the compiled TypeScript CLI"]
fn terminal_start_confirms_missing_dns_and_honors_cancellation() {
    for reference in [true, false] {
        for choice in ["cancel", "decline", "configured"] {
            let (f, mut cmd) = setup(reference);
            fs::write(
                f.path.join(".hack/hack.config.json"),
                r#"{"name":"orchard","dev_host":"orchard.hack","internal":{"tls":false}}"#,
            )
            .unwrap();
            f.script("hack-cli-compat", "exit 81");
            if choice == "configured" {
                cmd.env("HACK_COREDNS_IP", "192.0.2.45")
                    .env("HACK_CADDY_IP", "192.0.2.46");
            }
            let mut term = Pty::spawn(cmd.args(["up", "-d", "web"]));
            if choice != "configured" {
                term.until(|p| p.sent("Global DNS/TLS is not running."));
                term.send(if choice == "cancel" { b"\x03" } else { b"n" });
            }
            if choice == "cancel" {
                term.expect_exit(1);
                assert!(!f.path.join("actions").exists());
            } else {
                term.expect_exit(0);
                assert_eq!(actions(&f).matches("up\0").count(), 2);
                assert_eq!(
                    term.sent("Global DNS/TLS is not running."),
                    choice == "decline"
                );
            }
        }
    }
}

#[test]
#[ignore = "requires the compiled TypeScript CLI"]
fn multiple_service_targets_are_unique_and_observed_together() {
    for action in ["up", "restart"] {
        let mut previous = None;
        for reference in [true, false] {
            let (f, mut cmd) = setup(reference);
            fs::write(f.path.join(".hack/docker-compose.yml"),"name: orchard\nservices:\n  web:\n    image: scratch\n  seed:\n    image: scratch\n    restart: 'no'\n").unwrap();
            f.script("hack-cli-compat", "exit 81");
            f.script("docker",r#"
case "$1" in
 info) echo fixture-daemon;;
 compose) case " $* " in
   *" up "*) printf '%s\000' "$@" >> "$HOME/actions";;
   *" version "*) echo 2.36.2;;
   *" ps "*)
    echo "{\"ID\":\"a1\",\"Service\":\"web\",\"State\":\"running\",\"Labels\":{\"com.docker.compose.project.working_dir\":\"$HOME/.hack\"}}"
    echo "{\"ID\":\"b2\",\"Service\":\"seed\",\"State\":\"exited\",\"ExitCode\":0,\"Labels\":{\"com.docker.compose.project.working_dir\":\"$HOME/.hack\"}}" ;;
 esac;;
esac
exit 0"#);
            cmd.arg("--no-interactive").arg(action);
            if action == "up" {
                cmd.arg("-d");
            }
            let out = cmd
                .args([
                    "seed",
                    "web",
                    "seed",
                    "--json",
                    "--target",
                    "local",
                    "--expect-compose-project",
                    "orchard",
                ])
                .output()
                .unwrap();
            assert!(out.status.success(), "{reference} {action} {out:?}");
            let mut response: Value = serde_json::from_slice(&out.stdout).unwrap();
            response["data"]
                .as_object_mut()
                .unwrap()
                .remove("durationMs");
            assert_eq!(response["data"]["services"]["started"], json!(["web"]));
            assert_eq!(response["data"]["services"]["completed"], json!(["seed"]));
            let args = actions(&f);
            assert_eq!(
                args.matches("--no-deps\0seed\0web\0").count(),
                2,
                "{args:?}"
            );
            let current = (response, args, out.stderr);
            if let Some(typescript) = previous.replace(current.clone()) {
                assert_eq!(typescript, current)
            }
        }
    }
}

#[test]
#[ignore = "requires the compiled TypeScript CLI"]
fn one_shot_interruption_requires_confirmation_at_a_terminal() {
    for reference in [true, false] {
        for action in ["down", "restart"] {
            let (f, mut cmd) = setup(reference);
            f.script("hack-cli-compat", "exit 81");
            fs::write(f.path.join(".hack/docker-compose.yml"),"name: orchard\nservices:\n  web:\n    image: scratch\n  worker:\n    image: scratch\n    depends_on:\n      web:\n        condition: service_completed_successfully\n").unwrap();
            let mut term = Pty::spawn(cmd.arg(action));
            term.until(|p| p.sent("The one-shot service web is still running"));
            term.send(b"\r");
            term.expect_exit(1);
            assert!(term.sent("web keeps running"));
            assert!(!f.path.join("actions").exists());
        }
    }
}

#[path = "common/usage.rs"]
mod usage;
#[test]
#[ignore = "requires the compiled TypeScript CLI"]
fn grouped_usage_and_detail_reports_match_the_reference() {
    for flags in [
        &["--by-service", "--json"][..],
        &["--by-service", "--project", "absent", "--json"],
        &["--by-service", "--details", "--json"],
        &["--project", "orchard", "--details", "--no-host", "--json"],
        &["--project", "orchard", "--details", "--no-host"],
        &["--project", "missing", "--no-host", "--json"],
    ] {
        let sample = |reference| {
            let (f, mut cmd) = setup(reference);
            usage::install(&f);
            let out = cmd.arg("usage").args(flags).output().unwrap();
            let value = if flags.contains(&"--json") {
                let mut json: Value = serde_json::from_slice(&out.stdout).unwrap();
                if let Some(t) = json.get_mut("sampledAtUnixMs") {
                    assert!(t.as_u64().is_some());
                    *t = Value::Null;
                }
                json
            } else {
                Value::String(String::from_utf8(out.stdout).unwrap())
            };
            (out.status.code(), value, out.stderr)
        };
        assert_eq!(sample(false), sample(true), "{flags:?}");
    }
}

#[test]
#[ignore = "requires the compiled TypeScript CLI"]
fn usage_watch_pty_exits_cleanly_and_matches_first_frame() {
    let sample = |reference| {
        let (f, mut cmd) = setup(reference);
        usage::install(&f);
        let mut p = Pty::spawn(cmd.args([
            "usage",
            "--project",
            "orchard",
            "--details",
            "--no-host",
            "--watch",
            "--interval",
            "500",
        ]));
        p.until(|p| p.sent("MEM: "));
        p.send(b"\x03");
        p.expect_exit(0);
        let text = String::from_utf8(p.bytes.clone()).unwrap();
        let (header, rest) = text.split_once('\n').unwrap();
        assert!(header.contains("hack usage --watch (interval 500ms)"));
        assert!(rest.contains("orchard--qa"));
        rest.lines()
            .take_while(|s| !s.starts_with("MEM:"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert_eq!(sample(false), sample(true));
}
