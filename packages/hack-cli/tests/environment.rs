#[path = "common/checkout.rs"]
mod checkout;
mod common;
#[path = "environment/hydrate_pipe.rs"]
mod hydrate_pipe;
#[path = "environment/linked_dotenv.rs"]
mod linked_dotenv;
#[path = "environment/materialize_legacy.rs"]
mod materialize_legacy;

use common::Fixture;
use serde_json::Value;
use std::{
    fs,
    io::Write,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    process::{Command, Output, Stdio},
};

fn compose() -> Fixture {
    let f = Fixture::new();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "services: {web: {image: app}}\n",
    )
    .unwrap();
    f
}

fn add(f: &Fixture, name: &str) -> Output {
    f.cmd()
        .args(["env", "overlay", "add", name, "--json"])
        .output()
        .unwrap()
}

fn report(output: Output, code: i32) -> Value {
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn menus_and_reserved_names_never_read_a_project() {
    let f = Fixture::new();
    f.script("hack-cli-compat", "exit 81");
    for (cmd, title) in [
        ("overlay", "Env overlay commands"),
        ("backend", "Env backend commands"),
    ] {
        let out = f.cmd().args(["env", cmd]).output().unwrap();
        assert!(out.status.success());
        assert!(
            String::from_utf8(out.stdout)
                .unwrap()
                .starts_with(&format!("\n{title}\n  hack env {cmd} "))
        );
    }
    for name in [
        "local",
        "default",
        "base",
        "none",
        "a-",
        "../outside",
        "BAD",
        "a/b",
        "qa.local",
    ] {
        let v = report(add(&f, name), 1);
        assert_eq!(v["error"]["code"], "E_USAGE");
    }
    assert!(!f.path.join(".hack/.internal").exists());
}

#[test]
fn creates_once_and_preserves_surrounding_ignore_rules() {
    let f = compose();
    let dir = f.path.join(".hack");
    let ignore = dir.join(".gitignore");
    fs::write(&ignore, "mine\n").unwrap();
    let value = report(add(&f, "44"), 0);
    assert_eq!(value["data"]["project"], "dashboard");
    assert_eq!(value["data"]["created"]["exists"], true);
    assert_eq!(value["data"]["schema"], "hack.env-overlays.v1");
    assert_eq!(value["data"]["committed_path_ignored"], Value::Null);
    let file = dir.join("hack.env.44.yaml");
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "version: 1\nenvironment: \"44\"\nsecretsprovider: project_key\nvalues:\n  global: {}\n"
    );
    assert_eq!(fs::metadata(&file).unwrap().mode() & 0o133, 0);
    let text = fs::read_to_string(&ignore).unwrap();
    assert!(text.starts_with("mine\n\n# managed by hack"));
    assert!(text.contains("\nhack.env.*.local.yaml\n"));
    fs::write(&ignore, format!("{text}tail\n")).unwrap();
    fs::write(&file, b"already here").unwrap();
    assert_eq!(report(add(&f, "44"), 1)["error"]["code"], "E_PATH_CONFLICT");
    assert_eq!(fs::read(&file).unwrap(), b"already here");
    let plain = f
        .cmd()
        .args(["env", "overlay", "add", "qa"])
        .output()
        .unwrap();
    assert_eq!(plain.stdout, b"Created .hack/hack.env.qa.yaml\n");
    assert_eq!(fs::read_to_string(ignore).unwrap(), format!("{text}tail\n"));
    assert_eq!(fs::read_dir(dir.join(".internal")).unwrap().count(), 0);
}

#[test]
fn transfers_unsafe_or_busy_inputs_before_writing() {
    let f = compose();
    f.script("hack-cli-compat", "exit 81");
    let dir = f.path.join(".hack");
    fs::create_dir(dir.join(".internal")).unwrap();
    for name in [
        "hack.env.json",
        ".internal/hack.env.qa.yaml.lock",
        ".internal/hack.env.qa.yaml.lock.recovery",
        ".gitignore",
        "hack.env.qa.yaml",
    ] {
        let path = dir.join(name);
        symlink("elsewhere", &path).unwrap();
        assert_eq!(add(&f, "qa").status.code(), Some(81), "{name}");
        assert_eq!(
            fs::read_link(&path).unwrap(),
            std::path::Path::new("elsewhere")
        );
        fs::remove_file(path).unwrap();
        assert!(!dir.join("hack.env.qa.yaml").exists());
        assert!(!dir.join(".gitignore").exists());
        assert!(!dir.join("elsewhere").exists());
    }
}

fn pipe(f: &Fixture, args: &[&str], input: &[u8]) -> Output {
    let mut child = f
        .cmd()
        .arg("env")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn debug_keeps_the_selected_overlay_and_piped_input_private() {
    let f = compose();
    f.script("hack-cli-compat", "touch replayed; exit 81");
    let mut add = f
        .cmd()
        .env("HACK_DEBUG", "yes")
        .args([
            "env",
            "add",
            "--value-stdin",
            "--local",
            "--env",
            "qa",
            "web.api.SAMPLE",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    add.stdin
        .take()
        .unwrap()
        .write_all(b"hidden-example\n")
        .unwrap();
    let out = add.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    assert!(!String::from_utf8_lossy(&out.stdout).contains("hidden-example"));
    let path = f.path.join(".hack/hack.env.qa.local.yaml");
    assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
    assert!(fs::read_to_string(path).unwrap().contains("hidden-example"));
    assert!(!f.path.join("replayed").exists());
}

#[test]
fn private_local_values_stage_outside_git_and_remove_empty_scopes() {
    let f = compose();
    f.script("hack-cli-compat", "exit 81");
    let git = |args: &[&str]| {
        Command::new("git")
            .current_dir(&f.path)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &f.path)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(args)
            .output()
            .unwrap()
    };
    assert!(git(&["init", "-q", "-b", "main"]).status.success());
    let dir = f.path.join(".hack");
    let path = dir.join("hack.env.qa.local.yaml");
    let first = pipe(
        &f,
        &[
            "add",
            "--value-stdin",
            "--local",
            "--env",
            "qa",
            "web.api.TOKEN",
        ],
        b"  fixture marker \r\n",
    );
    assert!(first.status.success() && first.stderr.is_empty());
    assert!(
        !String::from_utf8(first.stdout)
            .unwrap()
            .contains("fixture marker")
    );
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    assert_eq!(
        fs::metadata(dir.join(".gitignore")).unwrap().mode() & 0o777,
        0o644
    );
    let stage = dir.join(".hack-staging/.gitignore");
    assert_eq!(fs::read(&stage).unwrap(), b"*\n");
    assert_eq!(fs::metadata(stage).unwrap().mode() & 0o777, 0o600);
    assert!(
        git(&["check-ignore", "--quiet", ".hack/hack.env.qa.local.yaml"])
            .status
            .success()
    );
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .ends_with("  web.api:\n    TOKEN: \"  fixture marker \"\n")
    );
    let cmd = |verb: &str| {
        let mut c = f.cmd();
        c.args([
            "env",
            verb,
            "--env",
            "qa",
            "--local",
            "--service",
            "web.api",
            "TOKEN",
        ]);
        c
    };
    let set = cmd("set").arg("001").output().unwrap();
    assert!(set.status.success());
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .ends_with("    TOKEN: \"001\"\n")
    );
    let identity = path.metadata().unwrap().ino();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(dir.join(".gitignore"), "keep-me\n").unwrap();
    let again = cmd("set").arg("001").output().unwrap();
    assert!(again.status.success());
    assert!(again.stdout.starts_with(b"No changes needed"));
    assert_eq!(path.metadata().unwrap().ino(), identity);
    assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
    assert!(
        git(&["check-ignore", "-q", ".hack/hack.env.qa.local.yaml"])
            .status
            .success()
    );
    assert!(cmd("unset").output().unwrap().status.success());
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .ends_with("values:\n  global: {}\n")
    );
    assert!(
        cmd("unset")
            .output()
            .unwrap()
            .stdout
            .starts_with(b"No web.api.TOKEN entry")
    );
    assert!(
        git(&["add", "-f", ".hack/hack.env.qa.local.yaml"])
            .status
            .success()
    );
    let before = fs::read(&path).unwrap();
    assert_eq!(
        cmd("set").arg("changed").output().unwrap().status.code(),
        Some(81)
    );
    assert_eq!(fs::read(&path).unwrap(), before);
    // Keep only a case-variant index entry. This reproduces the collision
    // on both case-sensitive Linux and a default Apple filesystem.
    assert!(
        git(&[
            "mv",
            "-f",
            ".hack/hack.env.qa.local.yaml",
            ".hack/Hack.env.qa.local.yaml"
        ])
        .status
        .success()
    );
    assert_eq!(
        cmd("set")
            .arg("replacement")
            .output()
            .unwrap()
            .status
            .code(),
        Some(81)
    );
    assert_eq!(
        fs::read(dir.join("Hack.env.qa.local.yaml")).unwrap(),
        before
    );
}

#[test]
fn implicit_layer_normalizes_only_on_write_and_uses_the_selected_checkout() {
    let f = compose();
    let dir = f.path.join(".hack");
    let layer = dir.join("hack.env.qa.yaml");
    let prior = "version: 1\nsecretsprovider: project_key\nvalues:\n  web:\n    SHADE: blue\n";
    fs::write(&layer, prior).unwrap();
    let edit = |args: &[&str]| {
        f.cmd()
            .arg("env")
            .args(args)
            .args(["--env", "qa", "--path", "future/app", "--service", "web"])
            .output()
            .unwrap()
    };
    let missing = edit(&["unset", "MISSING"]);
    assert!(missing.status.success(), "{missing:?}");
    assert_eq!(fs::read_to_string(&layer).unwrap(), prior);
    let same = edit(&["set", "SHADE", "blue"]);
    assert!(same.status.success(), "{same:?}");
    assert!(same.stdout.starts_with(b"Updated "));
    assert_eq!(
        fs::read_to_string(&layer).unwrap(),
        "version: 1\nenvironment: qa\nsecretsprovider: project_key\nvalues:\n  web:\n    SHADE: blue\n  global: {}\n"
    );
    let read = edit(&["get", "SHADE"]);
    assert!(read.status.success(), "{read:?}");
    assert_eq!(read.stdout, b"blue");
    assert!(!f.path.join("future").exists());
}

const ALTERNATE_LAYOUTS: &[&str] = &[
    "version: 1\nsecretsprovider: project_key\nvalues:\n    global:\n        COLOR: 'blue'\n        EMPTY: null\n",
    "{version: 1, environment: default, secretsprovider: project_key, values: {web: {SHADE: 'true'}, global: {COLOR: 'blue'}}}\n",
    "values:\r\n  global: {COLOR: \"blue\", COUNT: '01'}\r\nsecretsprovider: project_key\r\nversion: 1\r\n",
    "version: 1\nsecretsprovider: project_key\nvalues: { web: { SHADE: 'blue' } }",
];

#[test]
fn equivalent_plain_layouts_keep_their_types_and_only_normalize_on_write() {
    let f = compose();
    f.script("hack-cli-compat", "exit 81");
    let path = f.path.join(".hack/hack.env.default.yaml");
    for original in ALTERNATE_LAYOUTS {
        fs::write(&path, original).unwrap();
        let absent = f.cmd().args(["env", "unset", "ABSENT"]).output().unwrap();
        assert!(absent.status.success(), "{absent:?}");
        assert_eq!(fs::read_to_string(&path).unwrap(), *original);
        let result = pipe(&f, &["set", "COLOR", "--value-stdin"], b"blue\n");
        assert!(result.status.success(), "{result:?}");
        let text = fs::read_to_string(&path).unwrap();
        assert!(
            text.starts_with("version: 1\nenvironment: default\nsecretsprovider: project_key\n")
        );
        let before: Value = serde_yaml_ng::from_str(original).unwrap();
        let after: Value = serde_yaml_ng::from_str(&text).unwrap();
        assert_eq!(after["values"]["global"]["COLOR"], "blue");
        for key in ["EMPTY", "COUNT"] {
            assert_eq!(
                after["values"]["global"].get(key),
                before["values"]["global"].get(key)
            );
        }
        assert_eq!(after["values"].get("web"), before["values"].get("web"));
    }
}

#[test]
fn ambiguous_layouts_transfer_with_stdin_and_original_bytes_intact() {
    let f = compose();
    f.script("hack-cli-compat", "cat; exit 81");
    let path = f.path.join(".hack/hack.env.default.yaml");
    for entry in ["true", "42", "001", "'blue' # notes"] {
        let text = format!(
            "version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    KEEP: {entry}\n"
        );
        fs::write(&path, &text).unwrap();
        let out = pipe(&f, &["set", "COLOR", "--value-stdin"], b"blue");
        assert_eq!(out.status.code(), Some(81), "{entry}");
        assert_eq!(out.stdout, b"blue");
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }
}

#[test]
#[ignore = "requires the compiled TypeScript CLI"]
fn compare_plain_layouts_and_no_ops_with_reference() {
    let f = compose();
    let path = f.path.join(".hack/hack.env.default.yaml");
    let reference = std::path::PathBuf::from(std::env::var_os("HACK_CLI_REFERENCE").unwrap());
    for original in ALTERNATE_LAYOUTS {
        for args in [
            &["env", "set", "COLOR", "blue"][..],
            &["env", "unset", "COLOR"][..],
            &["env", "unset", "ABSENT"][..],
            &["env", "set", "SHADE", "gray", "--service", "web"][..],
        ] {
            let run = |binary: &std::path::Path| {
                fs::write(&path, original).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
                let out = f.command_at(binary).args(args).output().unwrap();
                assert!(out.status.success(), "{out:?}");
                (
                    out.stdout,
                    out.stderr,
                    fs::read(&path).unwrap(),
                    fs::metadata(&path).unwrap().mode(),
                )
            };
            assert_eq!(run(&f.binary), run(&reference), "{args:?}");
        }
    }
}

#[test]
fn a_legacy_layer_must_round_trip_before_stdin_is_consumed() {
    let f = compose();
    f.script("hack-cli-compat", "cat; exit 81");
    let layer = f.path.join(".hack/hack.env.default.yaml");
    for extra in [
        "# keep\n",
        "environment: other\n",
        "custom: true\n",
        "id: unknown\n",
    ] {
        let prior = format!(
            "version: 1\n{extra}secretsprovider: project_key\nvalues:\n  global:\n    SHADE: blue\n"
        );
        fs::write(&layer, &prior).unwrap();
        let result = pipe(&f, &["set", "SHADE", "--value-stdin"], b"orange");
        assert_eq!(result.status.code(), Some(81), "{extra:?}");
        assert_eq!(result.stdout, b"orange");
        assert_eq!(fs::read_to_string(&layer).unwrap(), prior);
    }
    for (prior, error) in [
        ("values: {}\n", "version must be 1 or 2"),
        ("version: 1\nvalues: {}\n", "secretsprovider must be"),
    ] {
        fs::write(&layer, prior).unwrap();
        let result = f
            .cmd()
            .args(["env", "set", "SHADE", "orange"])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1));
        assert!(String::from_utf8(result.stderr).unwrap().contains(error));
        assert_eq!(fs::read_to_string(&layer).unwrap(), prior);
    }
}

#[test]
fn malformed_inputs_report_positions_without_quoting_private_content() {
    let f = compose();
    f.script("hack-cli-compat", "exit 81");
    let dir = f.path.join(".hack");
    let layer = dir.join("hack.env.default.yaml");
    for (input, cause) in [
        (
            "secretsprovider: project_key\nvalues: {}\n",
            "version must be",
        ),
        (
            "version: 2\nsecretsprovider: project_key\nvalues: {}\n",
            "valid \"id\"",
        ),
        (
            "version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    bad: private-fixture\n",
            "Invalid env key",
        ),
        (
            "version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    SHADE: 'private-fixture\n",
            "Invalid YAML syntax at line",
        ),
    ] {
        fs::write(&layer, input).unwrap();
        let list = report(
            f.cmd()
                .args(["env", "list", "--json", "--path", "future"])
                .output()
                .unwrap(),
            1,
        );
        assert_eq!(list["error"]["code"], "E_UNEXPECTED");
        assert!(list["error"]["message"].as_str().unwrap().contains(cause));
        assert!(!list.to_string().contains("private-fixture"));
        let get = f.cmd().args(["env", "get", "SHADE"]).output().unwrap();
        assert_eq!(get.status.code(), Some(1));
        assert!(get.stdout.is_empty());
        assert!(get.stderr.starts_with(b"Unable to read env value."));
        assert!(
            !String::from_utf8(get.stderr)
                .unwrap()
                .contains("private-fixture")
        );
        let write = f
            .cmd()
            .args(["env", "materialize", "--path", "future/app"])
            .output()
            .unwrap();
        assert_eq!(write.status.code(), Some(1));
        assert!(String::from_utf8(write.stderr).unwrap().contains(cause));
        assert_eq!(fs::read_to_string(&layer).unwrap(), input);
        assert!(!dir.join(".env").exists());
        assert!(!dir.join(".env.state.json").exists());
    }
}

#[test]
fn projected_scopes_and_local_imports_share_the_planned_directory() {
    let f = compose();
    let args = [
        "hydrate",
        "--path",
        "future/app",
        "--service",
        "web",
        "--json",
    ];
    let hydration = report(pipe(&f, &args, b"SHADE=orange\n"), 0);
    assert!(!hydration.to_string().contains("orange"));
    let result = report(
        f.cmd()
            .args([
                "env",
                "list",
                "--path",
                "future",
                "--service",
                "unknown",
                "--json",
            ])
            .output()
            .unwrap(),
        1,
    );
    assert!(
        result["error"]["message"]
            .as_str()
            .unwrap()
            .ends_with("Configured scopes: global, web.")
    );
    let unavailable = f
        .cmd()
        .args(["env", "get", "SHADE", "--service", "unknown"])
        .output()
        .unwrap();
    assert_eq!(unavailable.status.code(), Some(1));
    assert!(unavailable.stdout.is_empty());
    assert!(unavailable.stderr.starts_with(b"Unable to read env value."));
    assert!(
        !String::from_utf8(unavailable.stderr)
            .unwrap()
            .contains("web")
    );
    let result = f
        .cmd()
        .args(["env", "get", "SHADE", "--service", "web"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"orange");
    assert!(!f.path.join("future").exists());
}

#[test]
fn a_future_directory_cannot_redirect_a_pending_layer_edit() {
    let f = compose();
    f.script("hack-cli-compat", "touch replay; exit 81");
    let prior = "{version: 1,secretsprovider: project_key,values: {global: {SHADE: blue}}}";
    let file = "hack.env.default.yaml";
    let layer = f.path.join(".hack").join(file);
    fs::write(&layer, prior).unwrap();
    let (reader, mut writer) = std::io::pipe().unwrap();
    writer.write_all(b"orange").unwrap();
    let mut child = f
        .cmd()
        .args([
            "env",
            "set",
            "SHADE",
            "--value-stdin",
            "--path",
            "future/app",
        ])
        .stdin(reader.try_clone().unwrap())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_read(reader, &mut child);
    let nested = f.path.join("future/.hack");
    fs::create_dir_all(&nested).unwrap();
    fs::write(
        nested.join("docker-compose.yml"),
        "services: {web: {image: app}}\n",
    )
    .unwrap();
    drop(writer);
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(out.stdout.is_empty());
    assert_eq!(fs::read_to_string(&layer).unwrap(), prior);
    assert!(!nested.join(file).exists());
    assert!(!f.path.join("replay").exists());
}

#[test]
fn bad_candidates_keep_lookup_errors_generic_and_legacy_service_writes_are_refused() {
    let f = compose();
    f.script("hack-cli-compat", "touch replay; exit 81");
    for native_binary in [None, Some(f.path.join("hack-native"))] {
        let mut cmd = f.cmd();
        cmd.env("HACK_CANDIDATE_DEFAULT", "native")
            .env("HACK_CANDIDATE_ENTRYPOINT", f.path.join("entry"))
            .env("HACK_CANDIDATE_CLI_HOME", f.path.join("candidate"))
            .env("HACK_CANDIDATE_NATIVE_HOME", f.path.join("runtime"))
            .env("HACK_NATIVE_HOME", f.path.join("other"));
        if let Some(path) = native_binary {
            cmd.env("HACK_NATIVE_BINARY", path);
        }
        let result = cmd.args(["env", "get", "SHADE"]).output().unwrap();
        assert_eq!(result.status.code(), Some(1));
        assert!(result.stdout.is_empty());
        assert_eq!(result.stderr, b"Unable to read env value. Check the key, arguments, project env configuration, and key/backend access. Use hack env get --help for usage.\n");
    }
    for action in ["set", "unset"] {
        let result = f
            .cmd()
            .args(["env", action, "SHADE", "--service", "web"])
            .args((action == "set").then_some("--value-stdin"))
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1));
        assert!(
            result
                .stderr
                .starts_with(b"ERROR: --service needs env layers")
        );
        assert!(!f.path.join(".hack/.env").exists());
    }
    assert!(!f.path.join("replay").exists());
}

#[test]
fn unsupported_git_exclusions_defer_legacy_edits_before_reading_stdin() {
    checkout::check_handoff(compose, |f| {
        f.script(
            "hack-cli-compat",
            "echo transfer >> transfers; cat > input; exit 81",
        );
        let bytes = b"light green\n";
        let out = pipe(f, &["set", "--env", "qa", "--value-stdin", "COLOUR"], bytes);
        assert_eq!(out.status.code(), Some(81), "{out:?}");
        assert!(out.stdout.is_empty() && out.stderr.is_empty());
        assert_eq!(fs::read(f.path.join("input")).unwrap(), bytes);
        assert!(!f.path.join(".hack/.env.qa").exists());
    });
}

#[test]
fn selecting_another_repository_still_defers_private_environment_writes() {
    for materialize in [false, true] {
        let f = compose();
        let exclude = checkout::init_with_exclude(&f.path, "# local\n", 0o644);
        f.script(
            "hack-cli-compat",
            r#"
test "$GIT_COMMON_DIR" = "$HOME/other/.git"
echo transfer >> transfers
cat > input
exit 81
"#,
        );
        let args: &[&str] = if materialize {
            fs::write(
                f.path.join(".hack/hack.env.default.yaml"),
                "version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  global: {}\n",
            ).unwrap();
            &["env", "materialize"]
        } else {
            &["env", "set", "--env", "qa", "--value-stdin", "COLOUR"]
        };
        let mut child = f
            .cmd()
            .env("GIT_COMMON_DIR", f.path.join("other/.git"))
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let input = b"green\n";
        child.stdin.take().unwrap().write_all(input).unwrap();
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(81), "{out:?}");
        assert_eq!(fs::read(f.path.join("input")).unwrap(), input);
        assert_eq!(
            fs::read_to_string(f.path.join("transfers")).unwrap(),
            "transfer\n"
        );
        assert_eq!(fs::read_to_string(exclude).unwrap(), "# local\n");
        for file in [".env", ".env.qa", ".env.state.json"] {
            assert!(!f.path.join(".hack").join(file).exists());
        }
    }
}

#[test]
fn empty_git_template_ignores_the_legacy_overlay_before_writing() {
    let f = compose();
    checkout::git(&f.path, &["init", "-q", "--template="]);
    f.script("hack-cli-compat", "touch replay; exit 81");
    let out = pipe(
        &f,
        &["set", "--env", "qa", "--value-stdin", "SHADE"],
        b"blue\n",
    );
    assert!(out.status.success(), "{out:?}");
    checkout::git(&f.path, &["check-ignore", "-q", ".hack/.env.qa"]);
    let path = f.path.join(".hack/.env.qa");
    assert_eq!(fs::read_to_string(&path).unwrap(), "SHADE=blue\n");
    assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
    assert!(!f.path.join("replay").exists());
}

#[test]
fn empty_git_template_leaves_a_late_directory_alone_and_refuses_a_link_without_replay() {
    for link in [false, true] {
        let f = compose();
        checkout::git(&f.path, &["init", "-q", "--template="]);
        f.script("hack-cli-compat", "touch replay; exit 81");
        let (reader, mut writer) = std::io::pipe().unwrap();
        writer.write_all(b"blue").unwrap();
        let mut child = f
            .cmd()
            .args(["env", "set", "--value-stdin", "SHADE"])
            .stdin(reader.try_clone().unwrap())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        wait_for_read(reader, &mut child);
        let info = f.path.join(".git/info");
        assert!(!info.exists());
        if link {
            let other = f.path.join("other");
            fs::create_dir(&other).unwrap();
            symlink(other, &info).unwrap();
        } else {
            fs::create_dir(&info).unwrap();
        }
        fs::write(info.join("exclude"), "/.hack/.env\n").unwrap();
        drop(writer);
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.success(), !link, "{out:?}");
        assert!(!String::from_utf8(out.stdout).unwrap().contains("blue"));
        assert!(!String::from_utf8(out.stderr).unwrap().contains("blue"));
        assert_eq!(
            fs::read_to_string(info.join("exclude")).unwrap(),
            "/.hack/.env\n"
        );
        assert_eq!(f.path.join(".hack/.env").exists(), !link);
        assert!(!f.path.join("replay").exists());
    }
}

#[test]
fn broken_exclusions_keep_user_rules_and_never_allow_an_unignored_dotenv_write() {
    let damaged = "# managed by hack — machine-local generated files under /.hack/ (do not edit between markers)\n# user\nkeep\n";
    for mode in [0o640, 0o444] {
        let f = compose();
        let file = checkout::init_with_exclude(&f.path, damaged, mode);
        f.script("hack-cli-compat", "touch replay; exit 81");
        let out = pipe(
            &f,
            &["set", "--env", "qa", "--value-stdin", "SHADE"],
            b"blue\n",
        );
        let ignored = fs::read_to_string(&file).unwrap();
        assert!(ignored.starts_with(damaged));
        let path = f.path.join(".hack/.env.qa");
        if mode == 0o444 {
            assert_eq!(out.status.code(), Some(1), "{out:?}");
            assert_eq!(ignored, damaged);
            assert!(!path.exists());
        } else {
            assert!(out.status.success(), "{out:?}");
            checkout::git(&f.path, &["check-ignore", "-q", ".hack/.env.qa"]);
            assert_eq!(fs::read_to_string(&path).unwrap(), "SHADE=blue\n");
            assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
        }
        assert!(!f.path.join("replay").exists());
        assert!(!f.path.join(".hack/.gitignore").exists());
    }
}

#[test]
fn empty_git_template_keeps_a_read_only_unignored_dotenv_private() {
    // SAFETY: geteuid has no preconditions. Root can write despite mode 0555.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let f = compose();
    checkout::git(&f.path, &["init", "-q", "--template="]);
    f.script("hack-cli-compat", "touch replay; exit 81");
    let git = f.path.join(".git");
    let prior = git.metadata().unwrap().permissions();
    fs::set_permissions(&git, fs::Permissions::from_mode(0o555)).unwrap();
    let out = pipe(
        &f,
        &["set", "--env", "qa", "--value-stdin", "SHADE"],
        b"blue\n",
    );
    fs::set_permissions(&git, prior).unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(!git.join("info").exists());
    assert!(!f.path.join(".hack/.env.qa").exists());
    assert!(!f.path.join("replay").exists());
}

#[test]
fn plain_legacy_edits_keep_overlay_files_private_and_ignored() {
    let f = compose();
    f.script("hack-cli-compat", "exit 81");
    checkout::init_with_exclude(&f.path, "# fixture\n", 0o644);
    let dir = f.path.join(".hack");
    let file = dir.join(".env.qa");
    let set = f
        .cmd()
        .args(["env", "set", "SHADE=blue", "--env", "qa"])
        .output()
        .unwrap();
    assert!(set.status.success(), "{set:?}");
    assert!(set.stderr.starts_with(b"WARN: Hack will not read SHADE"));
    assert_eq!(fs::read_to_string(&file).unwrap(), "SHADE=blue\n");
    assert_eq!(file.metadata().unwrap().mode() & 0o777, 0o600);
    checkout::git(&f.path, &["check-ignore", "-q", ".hack/.env.qa"]);
    assert!(!dir.join(".gitignore").exists());
    assert!(!dir.join(".env").exists());
    let other = pipe(
        &f,
        &["set", "--env", "qa", "--value-stdin", "COLOUR"],
        b"light green\n",
    );
    assert!(other.status.success(), "{other:?}");
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "COLOUR=\"light green\"\nSHADE=blue\n"
    );
    let unset = f
        .cmd()
        .args(["env", "unset", "--env", "qa", "SHADE"])
        .output()
        .unwrap();
    assert!(unset.status.success(), "{unset:?}");
    assert!(
        String::from_utf8(unset.stdout)
            .unwrap()
            .contains("Secret store not checked")
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "COLOUR=\"light green\"\n"
    );
    checkout::git(&f.path, &["add", "-f", ".hack/.env.qa"]);
    let tracked = f
        .cmd()
        .args(["env", "set", "--env", "qa", "COLOUR", "white"])
        .output()
        .unwrap();
    assert_eq!(tracked.status.code(), Some(81));
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "COLOUR=\"light green\"\n"
    );
}

#[test]
fn a_first_legacy_edit_does_not_install_an_empty_candidate_home() {
    let f = compose();
    let cli = f.path.join("candidate");
    let result = f
        .cmd()
        .env("HACK_CANDIDATE_DEFAULT", "native")
        .env("HACK_CANDIDATE_ENTRYPOINT", f.path.join("entry"))
        .env("HACK_CANDIDATE_CLI_HOME", &cli)
        .env("HACK_CANDIDATE_NATIVE_HOME", f.path.join("runtime"))
        .env("HACK_NATIVE_BINARY", f.path.join("stub-native"))
        .args(["env", "set", "SHADE", "green", "--env", "qa"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert!(result.stderr.starts_with(b"WARN: Hack will not read SHADE"));
    assert_eq!(
        fs::read(f.path.join(".hack/.env.qa")).unwrap(),
        b"SHADE=green\n"
    );
    assert!(!cli.exists());
    assert!(!f.path.join("runtime").exists());
}

#[test]
fn legacy_source_or_layer_changes_cannot_redirect_stdin() {
    for change in [
        "hack.config.json",
        "hack.env.json",
        "hack.env.default.yaml",
        ".env",
    ] {
        let f = compose();
        f.script("hack-cli-compat", "touch replay; exit 81");
        let dir = f.path.join(".hack");
        let (reader, mut writer) = std::io::pipe().unwrap();
        writer.write_all(b"blue").unwrap();
        let mut child = f
            .cmd()
            .args(["env", "set", "--value-stdin", "SHADE"])
            .stdin(reader.try_clone().unwrap())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        wait_for_read(reader, &mut child);
        let text = match change {
            "hack.config.json" => {
                r#"{"name":"dashboard","controlPlane":{"secrets":{"storePlaintextInBackend":true}}}"#
            }
            "hack.env.json" => r#"{"version":1,"vars":[{"key":"SHADE","source":"keychain"}]}"#,
            "hack.env.default.yaml" => "version: 1\nsecretsprovider: project_key\nvalues: {}\n",
            _ => "OTHER=competing\n",
        };
        fs::write(dir.join(change), text).unwrap();
        drop(writer);
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{change}: {output:?}");
        assert!(output.stdout.is_empty());
        assert!(!String::from_utf8(output.stderr).unwrap().contains("blue"));
        assert!(!f.path.join("replay").exists());
        assert_eq!(fs::read_to_string(dir.join(change)).unwrap(), text);
        assert_eq!(dir.join(".env").exists(), change == ".env");
    }
}

#[test]
fn mirrored_plaintext_or_other_layer_links_transfer_with_unread_stdin() {
    let f = compose();
    f.script("hack-cli-compat", "cat; exit 81");
    let dir = f.path.join(".hack");
    let config = dir.join("hack.config.json");
    let prior = fs::read(&config).unwrap();
    fs::write(
        &config,
        br#"{"name":"dashboard","controlPlane":{"secrets":{"storePlaintextInBackend":true}}}"#,
    )
    .unwrap();
    let legacy = pipe(&f, &["set", "--value-stdin", "ALPHA"], b"reader");
    assert_eq!(legacy.status.code(), Some(81));
    assert_eq!(legacy.stdout, b"reader");
    assert!(!dir.join(".env").exists());
    fs::write(config, prior).unwrap();
    assert!(add(&f, "qa").status.success());
    symlink("../../elsewhere", dir.join("Hack.env.other.YAML")).unwrap();
    let output = pipe(&f, &["add", "--value-stdin", "INPUT"], b"reader");
    assert_eq!(output.status.code(), Some(81));
    assert_eq!(output.stdout, b"reader");
    assert!(!dir.join("hack.env.default.yaml").exists());
}

#[test]
fn scalar_input_is_bounded_and_bad_keys_and_piped_values_are_never_echoed() {
    let f = compose();
    f.script("hack-cli-compat", "exit 81");
    let path = f.path.join(".hack/hack.env.default.yaml");
    let put = |bytes: &[u8]| pipe(&f, &["add", "--value-stdin", "INPUT"], bytes);
    for bad in [
        b"".to_vec(),
        vec![255],
        b"private-fixture\0".to_vec(),
        vec![b'x'; 65537],
    ] {
        let refused = put(&bad);
        assert_eq!(refused.status.code(), Some(1));
        assert!(refused.stdout.is_empty());
        assert!(
            !String::from_utf8(refused.stderr)
                .unwrap()
                .contains("private-fixture")
        );
        assert!(!path.exists());
    }
    for key in [
        "INPUT=private-fixture",
        "private-fixture",
        "private-fixture=.INPUT",
    ] {
        let refused = f.cmd().args(["env", "add", key]).output().unwrap();
        assert_eq!(refused.status.code(), Some(1));
        assert!(
            !String::from_utf8(refused.stderr)
                .unwrap()
                .contains("private-fixture")
        );
    }
    for (input, suffix) in [
        ("+.inf", "\"+.inf\""),
        ("0b11", "0b11"),
        ("+0x10", "\"+0x10\""),
        ("+0o10", "\"+0o10\""),
        ("a\u{feff}b", "a\u{feff}b"),
        ("url?a=1&b=2", "url?a=1&b=2"),
        ("NaN", "NaN"),
        ("...abc", "...abc"),
        ("0X11", "\"0X11\""),
        ("text\n\n", "\"text\\n\""),
        ("a\u{a0}b", "\"a\\_b\""),
        ("a\u{7}b", "\"a\\ab\""),
        ("a\u{7f}", "\"a\\x7f\""),
        ("YES", "\"YES\""),
        ("123", "\"123\""),
    ] {
        assert!(put(input.as_bytes()).status.success(), "{input:?}");
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .ends_with(&format!("    INPUT: {suffix}\n"))
        );
    }
    assert!(put(&vec![b'a'; 65536]).status.success());
}

// The deadline covers process launch (including macOS's first executable check).
// Still require proof that the reader consumed the sentinel before mutating anything.
fn wait_for_read(reader: std::io::PipeReader, child: &mut std::process::Child) {
    use std::{
        os::fd::AsRawFd,
        time::{Duration, Instant},
    };
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        let mut available: libc::c_int = -1;
        // SAFETY: the pipe is live and the result is one writable integer.
        assert_eq!(
            unsafe { libc::ioctl(reader.as_raw_fd(), libc::FIONREAD, &mut available) },
            0
        );
        if available == 0 {
            break;
        }
        if let Some(status) = child.try_wait().unwrap() {
            panic!("fixture exited before consuming stdin ({status})");
        }
        if Instant::now() >= end {
            // Don't allow a blocked writer to complete a mutation during unwinding.
            let _ = child.kill();
            let status = child.wait().unwrap();
            panic!("fixture stalled with {available} bytes pending ({status})");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn once_stdin_is_consumed_cancellation_or_a_late_write_cannot_transfer() {
    for batch in [false, true] {
        let f = compose();
        f.script("hack-cli-compat", "echo replay > replay; exit 81");
        let path = f.path.join(if batch {
            ".hack/hack.env.local.yaml"
        } else {
            ".hack/hack.env.default.yaml"
        });
        assert!(
            f.cmd()
                .args(["env", "add", "OLD", "prior"])
                .args(batch.then_some("--local"))
                .output()
                .unwrap()
                .status
                .success()
        );
        let key_file = f.path.join(".hack.secret.key");
        let rotate_fixture = || {
            use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
            let mut bytes = [0u8; 32];
            getrandom::fill(&mut bytes).unwrap();
            fs::write(&key_file, URL_SAFE_NO_PAD.encode(bytes)).unwrap();
            fs::set_permissions(&key_file, fs::Permissions::from_mode(0o600)).unwrap();
        };
        rotate_fixture();
        for (cancel, change_key) in [(true, false), (false, true), (false, false)] {
            let (reader, mut writer) = std::io::pipe().unwrap();
            writer.write_all(b"OLD=private-fixture").unwrap();
            let mut child = f
                .cmd()
                .args(if batch {
                    &["env", "hydrate"][..]
                } else {
                    &["env", "set", "--value-stdin", "OLD"][..]
                })
                .args(change_key.then_some("--secret"))
                .stdin(reader.try_clone().unwrap())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            wait_for_read(reader, &mut child);
            if cancel {
                // SAFETY: an unreaped child started by this test, still awaiting EOF.
                assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGINT) }, 0);
            } else if change_key {
                rotate_fixture();
            } else {
                fs::write(&path, b"other writer\n").unwrap();
            }
            drop(writer);
            let result = child.wait_with_output().unwrap();
            assert_eq!(result.status.code(), Some(if cancel { 130 } else { 1 }));
            assert!(result.stdout.is_empty());
            assert!(
                !String::from_utf8(result.stderr)
                    .unwrap()
                    .contains("private-fixture")
            );
            assert!(!f.path.join("replay").exists());
            assert!(
                fs::read_to_string(&path)
                    .unwrap()
                    .ends_with(if cancel || change_key {
                        "    OLD: prior\n"
                    } else {
                        "other writer\n"
                    })
            );
        }
    }
}

#[test]
fn permissions_only_tighten_local_layers_and_unpinned_generated_files() {
    use sha2::{Digest, Sha256};
    let f = compose();
    f.script("hack-cli-compat", "exit 81");
    let dir = f.path.join(".hack");
    for name in [
        ".internal",
        ".branch",
        "state",
        "state/env-layer-mode-warnings",
    ] {
        fs::create_dir(dir.join(name)).unwrap();
    }
    let key = format!(
        "{:x}",
        hack_runtime_core::Hex(Sha256::digest(dir.to_str().unwrap()))
    );
    let stamp = dir.join(format!(
        "state/env-layer-mode-warnings/{}.stamp",
        &key[..32]
    ));
    fs::write(&stamp, "expired test marker").unwrap();
    let loose = [
        "hack.env.local.yaml",
        "hack.env.test.local.yaml",
        ".env",
        ".env.old",
        ".env.state.json",
        ".internal/compose.env.override.yml",
        ".branch/compose.topic.runtime.override.yml",
        ".internal/compose.remote.override.job.yml",
    ];
    let preserved = [
        "hack.env.default.yaml",
        ".env.example",
        ".env.template",
        ".env.dist",
        ".env.sample",
        ".env.not.target",
        ".gitignore",
        ".internal/report.yml",
    ];
    for name in loose.into_iter().chain(preserved) {
        fs::write(dir.join(name), "fixture content").unwrap();
        fs::set_permissions(dir.join(name), fs::Permissions::from_mode(0o644)).unwrap();
    }
    let private = dir.join(".env.private");
    fs::write(&private, "private fixture").unwrap();
    fs::set_permissions(&private, fs::Permissions::from_mode(0o400)).unwrap();
    symlink(dir.join(".env.example"), dir.join(".env.link")).unwrap();
    let run = || {
        report(
            f.cmd()
                .args(["env", "fix-perms", "--json"])
                .output()
                .unwrap(),
            0,
        )
    };
    let got = run();
    assert_eq!(got["fixed"].as_array().unwrap().len(), loose.len());
    assert_eq!(got["fixed"][0]["previous_mode"], "0644");
    assert_eq!(got["fixed"][0]["mode"], "0600");
    assert_eq!(got["already_private"][0]["mode"], "0400");
    assert_eq!(got["skipped"][0]["reason"], "not a regular file");
    assert_eq!(got["skipped"][0]["path"], ".hack/.env.link");
    assert!(!stamp.exists());
    assert!(!got.to_string().contains("fixture content"));
    for name in loose.into_iter().chain(preserved) {
        let path = dir.join(name);
        assert_eq!(fs::read_to_string(&path).unwrap(), "fixture content");
        assert_eq!(
            path.metadata().unwrap().mode() & 0o777,
            if loose.contains(&name) { 0o600 } else { 0o644 }
        );
    }
    assert_eq!(run()["fixed"].as_array().unwrap().len(), 0);
}

#[test]
fn permission_repair_escapes_names_and_does_not_follow_generated_directory_links() {
    let f = compose();
    let dir = f.path.join(".hack");
    let path = dir.join("hack.env.line\n\u{202e}.local.yaml");
    let outside = f.path.join("compose.env.override.yml");
    for target in [&path, &outside] {
        fs::write(target, "fixture").unwrap();
        fs::set_permissions(target, fs::Permissions::from_mode(0o640)).unwrap();
    }
    symlink(&f.path, dir.join(".branch")).unwrap();
    let got = f.cmd().args(["env", "fix-perms"]).output().unwrap();
    assert!(got.status.success(), "{got:?}");
    assert_eq!(
        String::from_utf8(got.stdout).unwrap(),
        "Fixed .hack/hack.env.line\\u{a}\\u{202e}.local.yaml (0640 -> 0600)\n"
    );
    assert_eq!(outside.metadata().unwrap().mode() & 0o777, 0o640);
}

#[test]
fn storage_status_merges_fields_without_touching_a_provider_or_opening_a_store() {
    let f = compose();
    for name in ["hack-cli-compat", "security", "secret-tool", "op"] {
        f.script(name, "echo contacted > \"$HOME/unexpected\"; exit 81");
    }
    let global = f.path.join("global.json");
    fs::write(&global,r#"{"controlPlane":{"secrets":{"backend":"encrypted_file","allowEnvAuthRefs":false,"cloud":{"provider":"gcp","project":"demo"},"encryptedFile":{"path":"example.enc","keyPath":"unused"}}}}"#).unwrap();
    let local = f.path.join(".hack/hack.config.json");
    fs::write(&local,r#"{"controlPlane":{"secrets":{"backend":"cloud","storePlaintextInBackend":true,"cloud":{"provider":"vault","secretPrefix":"dev"},"encryptedFile":{"keyPath":"example.key"}}}}"#).unwrap();
    let read = || {
        report(
            f.cmd()
                .env("HACK_GLOBAL_CONFIG_PATH", &global)
                .args(["env", "backend", "status", "--json"])
                .output()
                .unwrap(),
            0,
        )
    };
    let got = read();
    assert_eq!(got["backend"], "cloud");
    assert_eq!(got["allow_env_auth_refs"], false);
    assert_eq!(got["cloud"]["provider"], "vault");
    assert_eq!(got["cloud"]["project"], "demo");
    assert_eq!(got["encrypted_file"]["path"], "example.enc");
    assert_eq!(got["encrypted_file"]["keyPath"], "example.key");
    assert_eq!(
        got["status"]["classification"]["shared_state"],
        "portable_bundle"
    );
    fs::write(
        local,
        r#"{"controlPlane":{"secrets":{"backend":"bogus","storePlaintextInBackend":true}}}"#,
    )
    .unwrap();
    let got = read();
    assert_eq!(got["backend"], "encrypted_file");
    assert_eq!(got["store_plaintext_in_backend"], false);
    assert!(!f.path.join("unexpected").exists());
    assert!(!f.path.join("example.key").exists());
}

#[test]
fn backend_status_rejects_native_and_legacy_inputs_in_one_checkout() {
    let f = compose();
    fs::write(
        f.path.join(".hack/hack.project.json"),
        br#"{"schema_version":1,"name":"app"}"#,
    )
    .unwrap();
    let out = report(
        f.cmd()
            .args(["env", "backend", "status", "--json"])
            .output()
            .unwrap(),
        1,
    );
    assert_eq!(out["error"]["code"], "E_NATIVE_PROJECT_CONFLICT");
}

#[test]
fn apply_validates_before_selecting_or_restarting_any_project() {
    let f = Fixture::new();
    f.script("hack-cli-compat", "exit 81");
    for (key, value) in [
        ("--service", "global"),
        ("--service", ""),
        ("--service", "X=hidden"),
        ("--env", "X=hidden"),
    ] {
        let out = report(
            f.cmd()
                .args(["env", "apply", key, value, "--json"])
                .output()
                .unwrap(),
            1,
        );
        assert_eq!(out["error"]["code"], "E_USAGE");
        assert!(!out.to_string().contains("hidden"));
    }
}

#[test]
fn hydrate_preserves_equivalent_plain_layouts_until_a_value_changes() {
    let f = compose();
    f.script("hack-cli-compat", "exit 81");
    let path = f.path.join(".hack/hack.env.local.yaml");
    for original in ALTERNATE_LAYOUTS {
        fs::write(&path, original).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        let before = fs::metadata(&path).unwrap();
        let same = if original.contains("COLOR") {
            pipe(&f, &["hydrate", "--json"], b"COLOR=blue\n")
        } else {
            pipe(
                &f,
                &["hydrate", "--service", "web", "--json"],
                b"SHADE=blue\n",
            )
        };
        let unchanged = report(same, 0);
        assert_eq!(unchanged["changed"], false);
        assert_eq!(fs::read_to_string(&path).unwrap(), *original);
        let after = fs::metadata(&path).unwrap();
        assert_eq!((after.ino(), after.mode()), (before.ino(), before.mode()));

        let changed = report(pipe(&f, &["hydrate", "--json"], b"ADDED=green\n"), 0);
        assert_eq!(changed["added"], serde_json::json!(["ADDED"]));
        assert!(fs::read_to_string(&path).unwrap().contains("ADDED: green"));
        assert!(!f.path.join(".hack/.internal/env-hydrate.lock").exists());
    }
}

#[test]
fn hydrate_rejects_ambiguous_layouts_before_reading_any_input() {
    let f = compose();
    f.script("hack-cli-compat", "cat; exit 81");
    let path = f.path.join(".hack/hack.env.local.yaml");
    for value in ["false", "1.2", "'blue' # keep", "&color blue"] {
        let text = format!(
            "version: 1\nsecretsprovider: project_key\nvalues: {{global: {{KEEP: {value}}}}}\n"
        );
        fs::write(&path, &text).unwrap();
        let out = pipe(&f, &["hydrate"], b"COLOR=blue\n");
        assert_eq!(out.status.code(), Some(81), "{value}");
        assert_eq!(out.stdout, b"COLOR=blue\n");
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }
}

#[test]
#[ignore = "requires the compiled TypeScript CLI"]
fn compare_plain_layouts_for_hydrate_with_reference() {
    let f = compose();
    let path = f.path.join(".hack/hack.env.local.yaml");
    let reference = std::path::PathBuf::from(std::env::var_os("HACK_CLI_REFERENCE").unwrap());
    for original in ALTERNATE_LAYOUTS {
        for input in ["COLOR=blue\n", "COLOR=purple\nADDED=green\n"] {
            fs::write(f.path.join("input"), input).unwrap();
            let run = |binary: &std::path::Path| {
                fs::write(&path, original).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
                let before = fs::metadata(&path).unwrap();
                let out = f
                    .command_at(binary)
                    .args(["env", "hydrate", "--file", "input", "--json"])
                    .output()
                    .unwrap();
                let data = report(out, 0);
                let after = fs::metadata(&path).unwrap();
                (
                    data,
                    fs::read(&path).unwrap(),
                    after.mode(),
                    after.ino() == before.ino(),
                )
            };
            assert_eq!(run(&f.binary), run(&reference));
        }
    }
}

#[test]
fn hydrate_merges_one_local_scope_and_does_not_rewrite_identical_input() {
    let f = compose();
    f.script("hack-cli-compat", "exit 81");
    let input = f.path.join("input");
    let path = f.path.join(".hack/hack.env.qa.local.yaml");
    let run = |format: &str, text: &str| {
        fs::write(&input, text).unwrap();
        let out = report(
            f.cmd()
                .args([
                    "env",
                    "hydrate",
                    "--file",
                    "input",
                    "--service",
                    "web",
                    "--env",
                    "qa",
                    "--format",
                    format,
                    "--json",
                ])
                .output()
                .unwrap(),
            0,
        );
        assert!(!out.to_string().contains("fixture"));
        assert_eq!(out["file"], path.to_str().unwrap());
        assert_eq!(out["scope"], "web");
        out
    };
    let out = run(
        "env",
        "\u{feff}# test\r\nexport B='first fixture'\n A = \"fixture\\nnext\" # note\r\n",
    );
    assert_eq!(out["added"], serde_json::json!(["A", "B"]));
    let out = run(
        "json",
        r#"{"C":"third fixture","B":"second fixture","A":"fixture\nnext"}"#,
    );
    assert_eq!(out["added"], serde_json::json!(["C"]));
    assert_eq!(out["updated"], serde_json::json!(["B"]));
    assert_eq!(out["unchanged"], serde_json::json!(["A"]));
    let meta = fs::metadata(&path).unwrap();
    assert_eq!(meta.mode() & 0o777, 0o600);
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .contains("B: second fixture")
    );
    let out = run("env", "B=second fixture\n");
    assert_eq!(out["changed"], false);
    assert_eq!(fs::metadata(&path).unwrap().ino(), meta.ino());
    assert!(!f.path.join(".hack/.internal/env-hydrate.lock").exists());
    assert!(!f.path.join(".hack/hack.env.local.yaml").exists());
}

#[test]
fn hydrate_refuses_the_whole_batch_without_echoing_any_input() {
    let f = compose();
    f.script("hack-cli-compat", "exit 81");
    for (format, text, reason) in [
        ("env", b"A=fixture\nbad=other".as_slice(), "line 2"),
        ("env", b"A=fixture\nA=other", "repeats"),
        ("env", b"A=fixture\nB=\"bad\\a\"", "unsupported escape"),
        ("env", b"A=fixture\nB=''", "empty"),
        ("env", b"A=fixture\0", "NUL"),
        ("env", b"A=fixture\xff", "UTF-8"),
        ("json", br#"{"A":"fixture","\u0041":"other"}"#, "repeats"),
        ("json", br#"{"A":"fixture","B":false}"#, "must be strings"),
        ("json", br#"{"A":"fixture"}[]"#, "not valid JSON"),
        ("env", &vec![b'X'; 1024 * 1024 + 1], "1048576-byte"),
    ] {
        fs::write(f.path.join("private-fixture"), text).unwrap();
        let out = report(
            f.cmd()
                .args([
                    "env",
                    "hydrate",
                    "--format",
                    format,
                    "--file",
                    "private-fixture",
                    "--json",
                ])
                .output()
                .unwrap(),
            1,
        );
        assert!(out.to_string().contains(reason));
        assert!(!out.to_string().contains("fixture"));
        assert!(!f.path.join(".hack/hack.env.local.yaml").exists());
        assert!(!f.path.join(".hack/.gitignore").exists());
    }
}

#[test]
fn batch_scalar_uses_original_bytes_when_yaml_readers_disagree_on_printability() {
    let f = compose();
    f.script("hack-cli-compat", "exit 81");
    let text = "one\u{80}\u{90}\u{9f}\u{feff}\u{e101}\u{e000}end";
    fs::write(
        f.path.join("batch.json"),
        serde_json::to_vec(&serde_json::json!({"ITEM":text,"ZERO":"a\0b"})).unwrap(),
    )
    .unwrap();
    let result = report(
        f.cmd()
            .args([
                "env",
                "hydrate",
                "--format",
                "json",
                "--file",
                "batch.json",
                "--json",
            ])
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(result["added"], serde_json::json!(["ITEM", "ZERO"]));
    let yaml = fs::read_to_string(f.path.join(".hack/hack.env.local.yaml")).unwrap();
    assert!(yaml.contains("ZERO: \"a\\0b\""));
    assert!(yaml.contains(text));
    let out = f.cmd().args(["env", "get", "ITEM"]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, text.as_bytes());
}

#[test]
fn protect_checks_all_names_and_reads_back_the_original_context() {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    for modern in [false, true] {
        let f = compose();
        f.script("hack-cli-compat", "echo replay > replay; exit 81");
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).unwrap();
        let prefix = if modern { "hack-env-key-v2:" } else { "" };
        let key = format!("{prefix}{}", URL_SAFE_NO_PAD.encode(bytes));
        let cmd = |args: &[&str]| {
            f.cmd()
                .env("HACK_ENV_SECRET_KEY", &key)
                .args(args)
                .output()
                .unwrap()
        };
        for args in [
            &["env", "add", "FIELD", "fixture-value"][..],
            &["env", "add", "web.FIELD", "fixture-service", "--local"][..],
            &["env", "set", "--ref", "REF=op://fixture/item/field"][..],
        ] {
            assert!(cmd(args).status.success());
        }
        let shared = f.path.join(".hack/hack.env.default.yaml");
        let local = f.path.join(".hack/hack.env.local.yaml");
        let before = fs::read(&shared).unwrap();
        let listing = report(cmd(&["env", "protect", "--json"]), 0);
        assert_eq!(listing["entries"].as_array().unwrap().len(), 2);
        assert!(!listing.to_string().contains("fixture-value"));
        let missing = cmd(&["env", "protect", "FIELD", "MISSING"]);
        assert_eq!(missing.status.code(), Some(1));
        assert!(fs::read(&shared).unwrap() == before);
        let done = report(cmd(&["env", "protect", "--json", "FIELD"]), 0);
        assert_eq!(done["entries"], listing["entries"]);
        assert_eq!(done["operation"], "protect");
        assert!(
            fs::read_to_string(&shared)
                .unwrap()
                .contains("ref: op://fixture/item/field")
        );
        for path in [&shared, &local] {
            let body = fs::read_to_string(path).unwrap();
            assert!(body.contains(if modern { "secure: v2:" } else { "secure: v1:" }));
            assert!(
                !body.contains(&key)
                    && !body.contains("fixture-value")
                    && !body.contains("fixture-service")
            );
        }
        assert_eq!(
            fs::metadata(&local).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(cmd(&["env", "get", "--service", "web", "FIELD"]).stdout == b"fixture-service");
        let saved = fs::read(&local).unwrap();
        assert!(
            report(cmd(&["env", "protect", "--json", "FIELD"]), 0)["entries"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert!(fs::read(&local).unwrap() == saved);
        assert!(!f.path.join("replay").exists());
    }
}

#[test]
fn hydrate_checks_even_replaced_ciphertext_and_refuses_plain_downgrade() {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let f = compose();
    f.script("hack-cli-compat", "echo replay > replay; exit 81");
    let key = f.path.join(".hack.secret.key");
    let generate = || {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).unwrap();
        let synthetic = format!("hack-env-key-v2:{}", URL_SAFE_NO_PAD.encode(bytes));
        fs::write(&key, synthetic).unwrap();
        fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    };
    generate();
    let args = ["hydrate", "--json", "--secret"];
    let input = b"VALUE=fixture-private\n";
    assert_eq!(report(pipe(&f, &args, input), 0)["added"][0], "VALUE");
    let file = f.path.join(".hack/hack.env.local.yaml");
    let bytes = fs::read(&file).unwrap();
    let inode = fs::metadata(&file).unwrap().ino();
    assert_eq!(report(pipe(&f, &args, input), 0)["unchanged"][0], "VALUE");
    assert_eq!(fs::metadata(&file).unwrap().ino(), inode);
    let rejected = report(
        pipe(&f, &args[..2], b"NEW=test\nVALUE=fixture-private\n"),
        1,
    );
    assert!(
        rejected["error"]["message"]
            .as_str()
            .unwrap()
            .contains("without --secret")
    );
    generate();
    let wrong = report(pipe(&f, &args, input), 1);
    assert!(
        wrong["error"]["message"]
            .as_str()
            .unwrap()
            .contains("does not decrypt")
    );
    assert!(!wrong.to_string().contains("fixture-private"));
    assert!(fs::read(&file).unwrap() == bytes);
    assert!(!f.path.join("replay").exists());
}

#[test]
fn nested_compose_reads_and_materializes_the_same_local_role() {
    let f = compose();
    let nested = f.path.join("apps/site");
    fs::create_dir_all(&nested).unwrap();
    let dir = nested.join(".hack");
    fs::rename(f.path.join(".hack"), &dir).unwrap();
    checkout::init_with_exclude(&f.path, "", 0o600);
    f.script("hack-cli-compat", r#"touch "$HOME/transferred"; exit 81"#);
    let write = |name, shade| {
        let path = dir.join(name);
        fs::write(
            &path,
            format!(
                "version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    SHADE: {shade}\n"
            ),
        )
        .unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    };
    write("hack.env.default.yaml", "ordinary");
    write("hack.env.local.yaml", "different");
    let run = |args: &[&str]| {
        let result = f
            .cmd()
            .current_dir(&nested)
            .arg("env")
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "env {} exited with {}",
            args[0],
            result.status
        );
        result.stdout
    };
    assert_eq!(run(&["get", "SHADE"]), b"different");
    checkout::git(
        &nested,
        &["add", "--force", "--", ".hack/hack.env.local.yaml"],
    );
    assert_eq!(run(&["get", "SHADE"]), b"ordinary");
    assert_eq!(run(&["get", "SHADE", "--env", "local"]), b"different");
    let listed = run(&["list", "--json", "--plaintext-values"]);
    let listed = std::str::from_utf8(&listed).unwrap();
    assert!(listed.contains("ordinary") && !listed.contains("different"));
    let overlays = run(&["overlay", "list", "--json"]);
    assert!(
        std::str::from_utf8(&overlays)
            .unwrap()
            .contains("\"local\"")
    );
    run(&["materialize"]);
    let output = fs::read_to_string(dir.join(".env")).unwrap();
    assert!(output.lines().any(|line| line == "SHADE=ordinary"));
    assert!(!output.contains("different"));
    assert!(!f.path.join("transferred").exists());

    // A private edit must never write into the tracked named overlay.
    let overlay = dir.join("hack.env.local.yaml");
    let before = fs::read(&overlay).unwrap();
    let edit = f
        .cmd()
        .current_dir(&nested)
        .args(["env", "set", "--local", "SHADE", "new"])
        .output()
        .unwrap();
    assert_eq!(edit.status.code(), Some(81));
    assert!(f.path.join("transferred").exists());
    assert_eq!(fs::read(&overlay).unwrap(), before);
    assert!(!dir.join("hack.env.default.local.yaml").exists());
}

#[test]
fn explicit_materialization_preserves_order_scope_modes_and_layer_hashes() {
    use hack_runtime_core::Hex;
    use sha2::{Digest, Sha256};
    let f = compose();
    f.script("hack-cli-compat", "echo replay > replay;exit 81");
    let dir = f.path.join(".hack");
    let shared = dir.join("hack.env.default.yaml");
    let overlay = dir.join("hack.env.qa.local.yaml");
    let output = dir.join(".env");
    let receipt = dir.join(".env.state.json");
    fs::write(&shared,"version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  global:\n    ZED: 'two words'\n    DROPPED: no\n  web:\n    TEST: \"test\"\n").unwrap();
    fs::write(&overlay,"version: 1\nenvironment: qa\nsecretsprovider: project_key\nvalues:\n  global:\n    DROPPED: null\n    AAA: '\"value\"'\n").unwrap();
    fs::set_permissions(&overlay, fs::Permissions::from_mode(0o600)).unwrap();
    let run = || {
        f.cmd()
            .args(["env", "materialize", "--env", "qa", "--service", "web"])
            .output()
            .unwrap()
    };
    let done = run();
    assert!(done.status.success() && done.stderr.is_empty());
    assert!(
        !String::from_utf8(done.stdout)
            .unwrap()
            .contains("two words")
    );
    let contents = fs::read_to_string(&output).unwrap();
    assert_eq!(
        contents,
        "# Generated by hack — do not read; use `hack env explain`.\nZED=\"two words\"\nTEST=test\nAAA=\"\\\"value\\\"\"\n"
    );
    for path in [&output, &receipt] {
        assert_eq!(fs::metadata(path).unwrap().mode() & 0o777, 0o600);
    }
    let state: Value = serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
    assert_eq!(state["selectedOverlay"], "qa");
    assert_eq!(state["selectedService"], "web");
    for path in [&shared, &overlay] {
        let hash = Hex(Sha256::digest(fs::read(path).unwrap()));
        assert_eq!(state["inputs"][path.to_str().unwrap()], format!("{hash:x}"));
    }
    assert!(!state.to_string().contains("two words"));
    let inode = fs::metadata(&output).unwrap().ino();
    let second = run();
    assert!(second.status.success() && second.stdout.starts_with(b"No changes needed in"));
    assert_eq!(fs::metadata(&output).unwrap().ino(), inode);
    assert_eq!(
        fs::read(dir.join(".hack-staging/.gitignore")).unwrap(),
        b"*\n"
    );
    assert!(!f.path.join("replay").exists());
}

#[test]
fn materialize_preserves_unmigrated_and_redirected_files_without_touching_them() {
    for linked in [true, false] {
        let f = compose();
        f.script("hack-cli-compat", "exit 81");
        let dir = f.path.join(".hack");
        fs::write(dir.join("hack.env.default.yaml"),"version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  global: {}\n").unwrap();
        let target = if linked {
            f.path.join("external")
        } else {
            dir.join(".env")
        };
        fs::write(&target, "OTHER=preserve\n").unwrap();
        if linked {
            symlink(&target, dir.join(".env")).unwrap();
        }
        let result = f.cmd().args(["env", "materialize"]).output().unwrap();
        assert_eq!(result.status.code(), Some(if linked { 81 } else { 1 }));
        assert_eq!(fs::read_to_string(target).unwrap(), "OTHER=preserve\n");
        assert!(!dir.join(".env.state.json").exists());
    }
}

#[test]
fn the_first_project_key_is_private_ignored_and_shared_by_writers() {
    for batch in [false, true] {
        let f = compose();
        f.script("hack-cli-compat", "echo replay > replay;exit 81");
        let root = &f.path;
        if batch {
            assert!(
                Command::new("git")
                    .current_dir(root)
                    .env_clear()
                    .env("PATH", "/usr/bin:/bin")
                    .env("HOME", root)
                    .args(["init", "-q"])
                    .status()
                    .unwrap()
                    .success()
            );
            fs::write(root.join(".gitignore"), "unrelated").unwrap();
        }
        let key = root.join(".hack.secret.key");
        let invoke = || {
            if batch {
                pipe(&f, &["hydrate", "--secret", "--json"], b"FIRST=sample\n")
            } else {
                pipe(
                    &f,
                    &["add", "FIRST", "--secret", "--value-stdin"],
                    b"sample\n",
                )
            }
        };
        let first = invoke();
        assert!(first.status.success(), "first {:?}", first.status);
        let ino = key.metadata().unwrap().ino();
        assert_eq!(key.metadata().unwrap().mode() & 0o777, 0o600);
        assert_eq!(key.metadata().unwrap().nlink(), 1);
        assert!(
            fs::read_to_string(&key)
                .unwrap()
                .starts_with("hack-env-key-v2:")
        );
        let ignore = fs::read_to_string(root.join(".gitignore")).unwrap();
        assert!(ignore.ends_with("# project env key\n.hack.secret.key\n"));
        if batch {
            assert!(ignore.starts_with("unrelated\n\n"));
        }
        let second = invoke();
        assert!(second.status.success());
        assert_eq!(key.metadata().unwrap().ino(), ino);
        for (result, created) in [(&first, true), (&second, false)] {
            let text = String::from_utf8(result.stdout.clone()).unwrap();
            assert!(!text.contains("sample"));
            if batch {
                assert_eq!(
                    serde_json::from_str::<Value>(&text).unwrap()["created_key"],
                    created
                );
            } else {
                assert_eq!(text.contains("generated project env key"), created);
            }
        }
        let get = f.cmd().args(["env", "get", "FIRST"]).output().unwrap();
        assert!(get.status.success() && get.stdout == b"sample");
        assert!(!root.join("replay").exists());
    }
}

#[test]
fn first_key_checks_sibling_layers_and_never_publishes_after_invalid_input() {
    let f = compose();
    f.script("hack-cli-compat", "echo replay > replay;exit 81");
    let args = ["hydrate", "--secret", "--json"];
    assert!(!pipe(&f, &args, b"invalid\n").status.success());
    assert!(!f.path.join(".hack.secret.key").exists());
    let blocked = f.path.join(".hack/Hack.Env.Other.YAML");
    fs::write(&blocked,"version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    OLD:\n      secure: unavailable\n").unwrap();
    let error = report(pipe(&f, &args, b"VALUE=sample\n"), 1);
    assert_eq!(error["error"]["code"], "E_ENV_KEY_MISSING");
    assert!(!f.path.join(".hack.secret.key").exists());
    assert!(!f.path.join(".hack/hack.env.local.yaml").exists());
    assert!(!f.path.join("replay").exists());
}

fn pending_secret(
    f: &Fixture,
    cwd: &std::path::Path,
) -> (std::process::Child, std::io::PipeWriter) {
    let (reader, mut writer) = std::io::pipe().unwrap();
    writer.write_all(b"fixture-only\n").unwrap();
    let mut child = f
        .cmd()
        .current_dir(cwd)
        .args(["env", "add", "EXAMPLE", "--secret", "--value-stdin"])
        .stdin(reader.try_clone().unwrap())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_read(reader, &mut child);
    (child, writer)
}

#[test]
fn a_late_sibling_change_ignore_edit_or_interrupt_prevents_the_first_key() {
    for event in ["sibling", "ignore", "interrupt"] {
        let f = compose();
        f.script("hack-cli-compat", "echo replay > replay; exit 81");
        let (child, writer) = pending_secret(&f, &f.path);
        let ignore = f.path.join(".gitignore");
        match event {
            "sibling" => fs::write(
                f.path.join(".hack/hack.env.qa.yaml"),
                "version: 1\nvalues: {}\n",
            )
            .unwrap(),
            "ignore" => fs::write(&ignore, "other rule\n").unwrap(),
            _ => {
                // SAFETY: the child is unreaped and still waiting for EOF.
                assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGINT) }, 0);
            }
        }
        drop(writer);
        let output = child.wait_with_output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(if event == "interrupt" { 130 } else { 1 }),
            "{event}"
        );
        assert!(
            output.stdout.is_empty()
                && !String::from_utf8_lossy(&output.stderr).contains("fixture-only")
        );
        if event == "ignore" {
            assert_eq!(fs::read(&ignore).unwrap(), b"other rule\n");
        } else {
            assert!(!ignore.exists());
        }
        for path in [".hack.secret.key", ".hack/hack.env.default.yaml", "replay"] {
            assert!(
                !f.path.join(path).exists(),
                "{event} unexpectedly wrote {path}"
            );
        }
    }
}

#[test]
fn concurrent_first_writers_in_primary_and_linked_checkouts_converge() {
    let f = compose();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .current_dir(&f.path)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", &f.path)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args)
                .output()
                .unwrap()
                .status
                .success()
        );
    };
    git(&["init", "-q"]);
    git(&["add", ".hack"]);
    git(&[
        "-c",
        "user.name=Tester",
        "-c",
        "user.email=dev@example.invalid",
        "commit",
        "-qm",
        "fixture",
    ]);
    git(&["worktree", "add", "-q", "--detach", "linked"]);
    let linked = f.path.join("linked");
    f.script("hack-cli-compat", "echo replay > replay; exit 81");
    let (a, first) = pending_secret(&f, &f.path);
    let (b, second) = pending_secret(&f, &linked);
    drop((first, second));
    let mut created = 0;
    for (child, root) in [(a, &f.path), (b, &linked)] {
        let result = child.wait_with_output().unwrap();
        assert!(result.status.success(), "first writer {:?}", result.status);
        let summary = String::from_utf8_lossy(&result.stdout);
        assert!(!summary.contains("fixture-only"));
        created += usize::from(summary.contains("generated project env key"));
        let read = f
            .cmd()
            .current_dir(root)
            .args(["env", "get", "EXAMPLE"])
            .output()
            .unwrap();
        assert!(read.status.success() && read.stdout == b"fixture-only");
        assert!(!root.join("replay").exists());
    }
    assert_eq!(created, 1);
    assert!(!linked.join(".hack.secret.key").exists());
    let shared = f.path.join(".git/.hack.secret.key");
    assert_eq!(shared.metadata().unwrap().mode() & 0o777, 0o600);
    let primary = f.path.join(".hack.secret.key");
    if primary.exists() {
        assert!(fs::read(primary).unwrap() == fs::read(shared).unwrap());
    }
    assert!(!f.path.join(".git/.hack.secret.key.lock").exists());
}

#[test]
fn apply_checks_the_journal_before_the_pinned_restart_selects_services() {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::DirBuilderExt;
    let f = Fixture::new();
    let root = f.path.canonicalize().unwrap();
    fs::write(
        root.join(".hack/hack.config.json"),
        br#"{"schema_version":1,"name":"sample","services":{"web":{"image":9}}}"#,
    )
    .unwrap();
    let home = root.join("machine");
    let id = hack_runtime_core::Hex(Sha256::digest(root.as_os_str().as_encoded_bytes()));
    let slot = home.join("env-migrations").join(format!("{id:x}"));
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&slot)
        .unwrap();
    let other = root.join("other");
    fs::create_dir(&other).unwrap();
    for name in ["hack-cli-compat", "docker", "hack-config-compiler", "decoy"] {
        f.script(name, "touch unexpected; exit 71");
    }
    let apply = || {
        report(
            f.cmd()
                .current_dir(&other)
                .env("HACK_HOME", &home)
                .env("HACK_RUNTIME_BACKEND", "compose")
                .env("HACK_MCP_COMMAND", root.join("decoy"))
                .args([
                    "env",
                    "apply",
                    "--path",
                    root.to_str().unwrap(),
                    "--branch=-HéLLo",
                    "--service",
                    "web",
                    "--json",
                ])
                .output()
                .unwrap(),
            1,
        )
    };
    let path = slot.join("journal.json");
    let write = |state: &str, source: &std::path::Path| {
        let body = serde_json::json!({"version":1,"kind":"hack-env-migration","state":state,"project":{"projectRoot":source},"private":"never-print-this-fixture"});
        fs::write(&path, body.to_string()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    };
    let refused = |reason: &str| {
        let before = fs::read(&path).unwrap();
        let out = apply();
        assert_eq!(out["error"]["code"], "E_UNEXPECTED");
        assert!(out["error"]["message"].as_str().unwrap().contains(reason));
        assert!(!out.to_string().contains("never-print-this-fixture"));
        assert_eq!(fs::read(&path).unwrap(), before);
    };
    write("applying", &root);
    refused("migration is unfinished");
    write("rolling_back", &root);
    refused("rollback is unfinished");
    write("complete", &other);
    refused("could not be verified");
    write("unknown", &root);
    refused("could not be verified");
    write("complete", &root);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    refused("could not be verified");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let out = apply();
    assert_eq!(out["error"]["code"], "E_NATIVE_PROJECT_UNSUPPORTED");
    assert!(
        out["error"]["message"]
            .as_str()
            .unwrap()
            .contains("hack restart <service>")
    );
    assert!(!root.join("unexpected").exists());
    assert!(!other.join("unexpected").exists());
}

#[test]
fn apply_resolves_candidate_journals_before_a_login_restart() {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::DirBuilderExt;

    let f = Fixture::new();
    let root = &f.path;
    fs::write(
        root.join(".hack/hack.config.json"),
        br#"{"schema_version":1,"name":"preview","services":{"web":{"image":"example/web:1"}}}"#,
    )
    .unwrap();
    for name in ["hack-cli-compat", "docker", "hack-native", "decoy"] {
        f.script(name, "touch unexpected; exit 71");
    }
    let cli = root.join("candidate");
    let id = hack_runtime_core::Hex(Sha256::digest(root.as_os_str().as_encoded_bytes()));
    let slot = cli.join("env-migrations").join(format!("{id:x}"));
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&slot)
        .unwrap();
    let apply = || {
        let mut cmd = f.cmd();
        cmd.env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
            .env("HACK_CANDIDATE_DEFAULT", "native")
            .env("HACK_HOME", root.join("ordinary"))
            .env(
                "HACK_GLOBAL_CONFIG_PATH",
                root.join("ordinary/hack.config.json"),
            )
            .env("HACK_CANDIDATE_CLI_HOME", &cli)
            .env("HACK_CANDIDATE_NATIVE_HOME", root.join("runtime"))
            .env("HACK_NATIVE_BINARY", root.join("hack-native"))
            .env("HACK_AUTOSTART_LOGIN", "1")
            .env("HACK_AUTOSTART_PROJECT_ID", "demo")
            .env("HACK_MCP_COMMAND", root.join("decoy"))
            .args(["env", "apply", "--service", "web", "--json"]);
        cmd
    };
    let report_code = |cmd: &mut Command| report(cmd.output().unwrap(), 1)["error"]["code"].clone();
    assert_eq!(report_code(&mut apply()), "E_NATIVE_PROJECT_UNSUPPORTED");
    let path = slot.join("journal.json");
    let body = serde_json::json!({"version":1,"kind":"hack-env-migration","state":"rolling_back","project":{"projectRoot":root}}).to_string();
    fs::write(&path, &body).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let out = report(apply().output().unwrap(), 1);
    assert_eq!(out["error"]["code"], "E_UNEXPECTED");
    assert!(
        out["error"]["message"]
            .as_str()
            .unwrap()
            .contains("rollback is unfinished")
    );
    assert_eq!(
        report_code(apply().env("HACK_NATIVE_HOME", root.join("other"))),
        "E_CONFIG_INVALID"
    );
    assert_eq!(
        report_code(apply().env_remove("HACK_CANDIDATE_CLI_HOME")),
        "E_CONFIG_INVALID"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), body);
    assert!(!root.join("unexpected").exists());
}
