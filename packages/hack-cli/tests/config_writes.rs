mod common;

use common::Fixture;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::Path,
    process::{Command, Stdio},
};

fn project() -> Fixture {
    let f = Fixture::new();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "services: {web: {image: app}}\n",
    )
    .unwrap();
    for tool in ["hack-cli-compat", "op", "secret-tool", "security", "docker"] {
        f.script(tool, "echo contacted >> \"$HOME/unexpected\"; exit 81");
    }
    f
}
fn invoke(f: &Fixture) -> Command {
    let mut cmd = f.cmd();
    cmd.env("HACK_HOME", f.path.join("state"));
    cmd
}
fn run(f: &Fixture, args: &[&str], code: i32) -> Value {
    let result = invoke(f).args(args).arg("--json").output().unwrap();
    assert_eq!(result.status.code(), Some(code), "{args:?}");
    assert!(!f.path.join("unexpected").exists());
    serde_json::from_slice(&result.stdout).unwrap()
}
fn doc(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[test]
fn global_set_is_ordered_typed_idempotent_and_preserves_other_fields() {
    let f = project();
    let path = f.path.join("state/hack.config.json");
    let set = |k: &str, v: &str, code| run(&f, &["config", "set", "--global", k, v], code);
    assert_eq!(set("sessions.mux", "bad", 1)["error"]["code"], "E_USAGE");
    assert!(!path.exists());
    assert_eq!(set("sessions.mux", "TMUX", 0)["data"]["changed"], true);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(set("default_domain", "Example.Test", 0)["ok"], true);
    assert_eq!(set("logging.enabled", "false", 0)["ok"], true);
    assert_eq!(set("proxy.bind_address", "[::1]", 0)["ok"], true);
    let key = r#"custom["one.two"].entry"#;
    let value = r#"{"z":[1.5,0.000001,null,true],"3":"text","1":{}}"#;
    assert_eq!(set(key, value, 0)["data"]["changed"], true);
    let before = path.metadata().unwrap();
    assert_eq!(before.mode() & 0o777, 0o600);
    assert_eq!(set(key, value, 0)["data"]["changed"], false);
    assert_eq!(path.metadata().unwrap().ino(), before.ino());
    let text = fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("0.000001")
            && text.find("\"1\"") < text.find("\"3\"")
            && text.find("\"3\"") < text.find("\"z\"")
    );
    let data = doc(&path);
    assert_eq!(data["sessions"]["mux"], "tmux");
    assert_eq!(data["default_domain"], "example.test");
    assert_eq!(data["logging"]["enabled"], false);
    assert_eq!(data["proxy"]["bind_address"], "::1");
    assert_eq!(
        data["custom"]["one.two"]["entry"]["z"],
        json!([1.5, 0.000001, null, true])
    );
    assert_eq!(
        set("sessions.mux.bad", "value", 1)["error"]["code"],
        "E_CONFIG_INVALID"
    );
    assert_eq!(fs::read_to_string(path).unwrap(), text);
    assert!(!f.path.join("state/projects.json").exists());
}

#[test]
fn competing_project_edits_read_under_the_shared_lock_and_register_once() {
    let f = project();
    let children = (0..5)
        .map(|i| {
            invoke(&f)
                .args([
                    "config",
                    "set",
                    &format!("commands.item{i}"),
                    "true",
                    "--json",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect::<Vec<_>>();
    let failures = children
        .into_iter()
        .enumerate()
        .filter_map(|(i, child)| {
            let out = child.wait_with_output().unwrap();
            (!out.status.success()).then(|| {
                let body = serde_json::from_slice::<Value>(&out.stdout).unwrap_or_default();
                (
                    i,
                    out.status.code(),
                    body["error"]["code"].as_str().map(str::to_owned),
                )
            })
        })
        .collect::<Vec<_>>();
    assert!(failures.is_empty(), "failed config writers: {failures:?}");
    let data = doc(&f.path.join(".hack/hack.config.json"));
    assert_eq!(data["name"], "dashboard");
    for i in 0..5 {
        assert_eq!(data["commands"][format!("item{i}")], true);
    }
    let registry = doc(&f.path.join("state/projects.json"));
    assert_eq!(registry["projects"].as_array().unwrap().len(), 1);
    assert!(
        !f.path
            .join(".hack/.internal/hack.config.json.lock")
            .exists()
    );
    assert!(!f.path.join("unexpected").exists());
}

#[test]
fn a_native_document_and_a_compose_file_cannot_receive_a_legacy_edit() {
    let f = project();
    let file = f.path.join(".hack/hack.config.json");
    let document = r#"{"schema_version":1,"name":"sample","services":{}}"#;
    fs::write(&file, document).unwrap();
    let out = run(&f, &["config", "set", "commands.one", "true"], 1);
    assert_eq!(out["error"]["code"], "E_NATIVE_PROJECT_CONFLICT");
    assert_eq!(fs::read_to_string(file).unwrap(), document);
    assert!(!f.path.join("state/projects.json").exists());
}

#[test]
fn an_unsafe_layer_lock_directory_never_redirects_a_config_write() {
    let f = project();
    let dir = f.path.join(".hack");
    let outside = f.path.join("other");
    fs::create_dir(&outside).unwrap();
    symlink(&outside, dir.join(".internal")).unwrap();
    let result = run(&f, &["config", "set", "name", "other"], 1);
    assert_eq!(result["error"]["code"], "E_PATH_CONFLICT");
    assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
    assert_eq!(doc(&dir.join("hack.config.json"))["name"], "dashboard");
    assert!(!f.path.join("state").exists());
}

#[test]
fn candidate_writes_engine_to_the_caller_and_other_settings_to_the_selected_home() {
    let f = project();
    let caller = f.path.join("caller.json");
    let cli = f.path.join("candidate");
    fs::create_dir(&cli).unwrap();
    let active = cli.join("hack.config.json");
    fs::write(&caller, br#"{"extra":"caller"}"#).unwrap();
    fs::write(
        &active,
        br#"{"extra":"candidate","runtime":{"engine":"compose"}}"#,
    )
    .unwrap();
    let set = |key: &str, value: &str, conflict: bool, expected: i32| {
        let mut cmd = invoke(&f);
        cmd.env("HACK_GLOBAL_CONFIG_PATH", &caller)
            .env("HACK_CANDIDATE_DEFAULT", "native")
            .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
            .env("HACK_CANDIDATE_CLI_HOME", &cli)
            .env("HACK_CANDIDATE_NATIVE_HOME", f.path.join("managed"))
            .env("HACK_NATIVE_BINARY", f.path.join("not-installed"));
        if conflict {
            cmd.env("HACK_NATIVE_HOME", f.path.join("other"));
        }
        let out = cmd
            .args(["config", "set", "--global", key, value, "--json"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(expected), "{key} {out:?}");
        assert!(out.stderr.is_empty());
        assert!(!f.path.join("unexpected").exists());
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    assert_eq!(
        set("extra", "cold", true, 1)["error"]["code"],
        "E_CONFIG_INVALID"
    );
    assert_eq!(doc(&active)["extra"], "candidate");
    assert_eq!(set("extra", "first", false, 0)["data"]["changed"], true);
    assert_eq!(doc(&active)["extra"], "first");
    assert_eq!(doc(&caller), json!({"extra":"caller"}));
    assert_eq!(
        set("runtime.engine", "compose", true, 0)["data"]["engine_source"],
        "global"
    );
    assert_eq!(doc(&caller)["runtime"]["engine"], "compose");
    assert_eq!(set("extra", "second", true, 0)["data"]["changed"], true);
    assert_eq!(doc(&caller)["extra"], "second");
    assert_eq!(doc(&active)["extra"], "first");
    assert!(!f.path.join("managed").exists());
}

#[test]
fn an_absent_config_subdirectory_uses_the_parent_without_creating_the_path() {
    let f = project();
    let args = ["config", "set", "name", "updated", "--path", "new/child"];
    let data = run(&f, &args, 0);
    assert_eq!(data["data"]["changed"], true);
    assert_eq!(
        doc(&f.path.join(".hack/hack.config.json"))["name"],
        "updated"
    );
    assert!(!f.path.join("new").exists());
    let data = run(&f, &["config", "get", "name", "--path", "new/child"], 0);
    assert_eq!(data["data"]["value"], "updated");
}

#[test]
fn explicit_engine_writes_validate_the_selected_format_and_do_not_migrate_data() {
    for name in ["hack.config.json", "hack.project.json"] {
        let f = Fixture::new();
        let config = f.path.join(".hack/hack.config.json");
        let path = f.path.join(".hack").join(name);
        if path != config {
            fs::remove_file(&config).unwrap();
        }
        f.script("hack-cli-compat", "echo replay > unexpected;exit 81");
        let set = |code| run(&f, &["config", "set", "runtime.engine", "compose"], code);
        fs::write(
            &path,
            r#"{"schema_version":1,"name":"fixture","services":{"web":{"image":"web:1"}}}"#,
        )
        .unwrap();
        let denied = set(1);
        assert_eq!(denied["error"]["code"], "E_COMPILER_MISSING");
        assert!(doc(&path).get("runtime").is_none());
        f.script(
            "hack-config-compiler",
            &format!(
                "test \"$1\" = --protocol;printf '%s' '{}'",
                hack_config_compiler::protocol()
            ),
        );
        let data = set(0);
        assert_eq!(data["data"]["configured"], "compose");
        assert_eq!(data["data"]["changed"], true);
        assert_eq!(doc(&path)["runtime"]["engine"], "compose");
        assert_eq!(set(0)["data"]["changed"], false);
        assert!(!f.path.join("state").exists());
        assert!(path == config || !config.exists());
        assert_eq!(
            run(&f, &["config", "set", "sessions.mux", "tmux"], 1)["error"]["code"],
            "E_NATIVE_PROJECT_UNSUPPORTED"
        );
        let malformed = r#"{"schema_version":1,"services":false}"#;
        fs::write(&path, malformed).unwrap();
        assert_eq!(set(1)["error"]["code"], "E_USAGE");
        assert_eq!(fs::read_to_string(&path).unwrap(), malformed);
    }
}

#[test]
fn choosing_a_backend_reports_the_global_layer_while_status_honors_project_overrides() {
    let f = project();
    let local = f.path.join(".hack/hack.config.json");
    fs::write(
        &local,
        r#"{"controlPlane":{"secrets":{"backend":"keychain"}}}"#,
    )
    .unwrap();
    let select =
        |args: &[&str], code| run(&f, &[&["env", "backend", "use"][..], args].concat(), code);
    let path = f.path.join("state/hack.config.json");
    assert_eq!(select(&["cloud"], 1)["error"]["code"], "E_USAGE");
    assert!(!path.exists());
    let report = select(
        &["cloud", "--provider", "vault", "--secret-project", "test"],
        0,
    );
    assert_eq!(report["backend"], "cloud");
    assert_eq!(report["cloud"]["project"], "test");
    let report = select(
        &[
            "encrypted_file",
            "--store-path",
            "store",
            "--key-path",
            ".hack-secrets-file.key",
        ],
        0,
    );
    assert_eq!(report["backend"], "encrypted_file");
    assert_eq!(report["encrypted_file"]["path"], "~/state/store");
    assert_eq!(
        report["encrypted_file"]["keyPath"],
        "~/.hack/secrets-file.key"
    );
    assert!(report["encrypted_file_key_provisioned"].is_null());
    assert_eq!(
        run(&f, &["env", "backend", "status"], 0)["backend"],
        "keychain"
    );
    assert_eq!(
        doc(&path)["controlPlane"]["secrets"]["cloud"]["provider"],
        "vault"
    );
    assert!(!f.path.join("state/store").exists());
    assert!(!f.path.join(".hack/secrets-file.key").exists());
}

#[test]
fn an_overlapping_replace_of_the_same_inode_cannot_report_two_successes() {
    let f = project();
    let path = f.path.join("state/hack.config.json");
    let set = |k: &str, code| run(&f, &["config", "set", "--global", k, "true"], code);
    set("first", 0);
    let original = fs::read(&path).unwrap();
    let held = fs::File::open(&path).unwrap();
    held.try_lock().unwrap();
    assert_eq!(set("second", 1)["error"]["code"], "E_PATH_CONFLICT");
    assert_eq!(
        run(&f, &["env", "backend", "use", "keychain"], 1)["error"]["code"],
        "E_PATH_CONFLICT"
    );
    assert_eq!(
        run(
            &f,
            &["config", "set", "--global", "runtime.engine", "compose"],
            1
        )["error"]["code"],
        "E_PATH_CONFLICT"
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    drop(held);
    set("second", 0);
    let saved = doc(&path);
    assert_eq!(saved["first"], true);
    assert_eq!(saved["second"], true);
}

const PROVISION: &[&str] = &["env", "backend", "use", "encrypted_file", "--provision-key"];
fn with_source(f: &Fixture, source: &str, success: bool) -> Value {
    let result = invoke(f)
        .args(PROVISION)
        .arg("--json")
        .env("HACK_SECRETS_FILE_KEY", source)
        .output()
        .unwrap();
    assert_eq!(result.status.success(), success);
    assert!(!f.path.join("unexpected").exists());
    for output in [&result.stdout, &result.stderr] {
        assert!(!String::from_utf8_lossy(output).contains(source));
    }
    serde_json::from_slice(&result.stdout).unwrap()
}
#[test]
fn explicit_provisioning_honors_hack_home_and_keeps_a_shared_key() {
    let f = project();
    let path = f.path.join("state/secrets-file.key");
    let field = "encrypted_file_key_provisioned";
    let first = run(&f, PROVISION, 0);
    assert_eq!(first[field]["source"], "generated");
    assert_eq!(first[field]["keyPath"], path.to_str().unwrap());
    let key = fs::read_to_string(&path).unwrap();
    assert!(key.ends_with('\n') && key.len() == 44);
    assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
    assert_eq!(run(&f, PROVISION, 0)[field]["source"], "file");
    assert_eq!(
        with_source(&f, "fixture-replacement", false)["error"]["code"],
        "E_UNEXPECTED"
    );
    assert!(fs::read_to_string(&path).unwrap() == key);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    let result = run(&f, PROVISION, 1);
    assert!(
        result["error"]["message"]
            .as_str()
            .unwrap()
            .contains("chmod 600")
    );
    assert_eq!(with_source(&f, key.trim(), true)[field]["source"], "env");
    assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
    assert!(fs::read_to_string(&path).unwrap() == key);
    assert!(!path.with_extension("key.lock").exists());
}

#[test]
fn a_store_must_be_absent_zero_length_or_authenticated_before_provisioning() {
    use aes_gcm::{AeadInOut, Aes256Gcm, KeyInit, Nonce};
    use base64::{Engine, engine::general_purpose::STANDARD};
    use sha2::{Digest, Sha256};
    let f = project();
    let dir = f.path.join("state");
    fs::create_dir(&dir).unwrap();
    let store = dir.join("secrets.enc.json");
    let path = dir.join("secrets-file.key");
    let value = "fixture-source";
    let message = "encrypted_file_key_provisioned";
    for bytes in [" ", "\n", "{}", "bad"] {
        fs::write(&store, bytes).unwrap();
        with_source(&f, value, false);
        assert!(!path.exists());
        assert!(
            run(&f, PROVISION, 1)["error"]["message"]
                .as_str()
                .unwrap()
                .contains("Keychain fallback is disabled")
        );
        assert!(!path.exists());
        assert_eq!(
            doc(&dir.join("hack.config.json"))["controlPlane"]["secrets"]["backend"],
            "encrypted_file"
        );
    }
    let cipher = Aes256Gcm::new_from_slice(&Sha256::digest(value.as_bytes())).unwrap();
    let mut iv = [0u8; 12];
    getrandom::fill(&mut iv).unwrap();
    let mut body = br#"{"version":1,"entries":{"example":"fixture"}}"#.to_vec();
    let tag = cipher
        .encrypt_inout_detached(&Nonce::from(iv), b"", body.as_mut_slice().into())
        .unwrap();
    let envelope=json!({"version":1,"algorithm":"aes-256-gcm","iv":STANDARD.encode(iv),"tag":STANDARD.encode(tag),"ciphertext":STANDARD.encode(body)}).to_string();
    fs::write(&store, &envelope).unwrap();
    with_source(&f, "different-fixture", false);
    assert!(!path.exists());
    assert_eq!(with_source(&f, value, true)[message]["source"], "env");
    assert!(fs::read_to_string(&path).unwrap().trim() == value);
    assert!(fs::read_to_string(&store).unwrap() == envelope);
}

#[test]
fn provisioning_keeps_link_targets_and_tracked_keys_untouched() {
    let f = project();
    let dir = f.path.join("state");
    fs::create_dir(&dir).unwrap();
    let file = dir.join("secrets-file.key");
    let target = f.path.join("example");
    fs::write(&target, "").unwrap();
    symlink(&target, &file).unwrap();
    with_source(&f, "fixture", false);
    assert!(file.is_symlink());
    assert_eq!(target.metadata().unwrap().len(), 0);
    fs::remove_file(&file).unwrap();
    fs::write(&file, "").unwrap();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .env_clear()
                .env("HOME", &f.path)
                .env("PATH", "/usr/bin:/bin")
                .current_dir(&dir)
                .args(args)
                .status()
                .unwrap()
                .success()
        )
    };
    git(&["init", "-q"]);
    git(&["add", "secrets-file.key"]);
    with_source(&f, "fixture", false);
    assert_eq!(file.metadata().unwrap().len(), 0);
    assert!(!dir.join("secrets-file.key.lock").exists());
}
