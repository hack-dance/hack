mod common;

use common::Fixture;
use serde_json::{Value, json};
use std::fs;

fn project() -> Fixture {
    let f = Fixture::new();
    fs::create_dir(f.path.join("checkout")).unwrap();
    fs::rename(f.path.join(".hack"), f.path.join("checkout/.hack")).unwrap();
    for tool in ["hack-cli-compat", "op", "secret-tool", "security", "docker"] {
        f.script(tool, "echo contact >> \"$HOME/unexpected\"; exit 81");
    }
    fs::write(
        f.path.join("checkout/.hack/docker-compose.yml"),
        "services:\n  web: {image: scratch}\n",
    )
    .unwrap();
    f
}

fn show(f: &Fixture, args: &[&str]) -> Value {
    let result = f
        .cmd()
        .current_dir(f.path.join("checkout"))
        .env("HACK_HOME", f.path.join("state"))
        .args(["config", "show", "--json"])
        .args(args)
        .output()
        .unwrap();
    assert!(result.status.success());
    assert!(result.stderr.is_empty());
    assert!(!f.path.join("unexpected").exists());
    assert!(!String::from_utf8_lossy(&result.stdout).contains("withheld-sample"));
    serde_json::from_slice::<Value>(&result.stdout).unwrap()["data"].take()
}

#[test]
fn editor_ties_revisions_to_the_checkout_and_redacts_all_layers_without_opening_a_store() {
    let f = project();
    let dir = f.path.join("checkout/.hack");
    let env =
        "version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    KEY: withheld-sample\n";
    fs::write(dir.join("hack.env.default.yaml"), env).unwrap();
    fs::write(
        dir.join("hack.env.qa.local.yaml"),
        env.replace("withheld-sample", "{secure: opaque}"),
    )
    .unwrap();
    let config = dir.join("hack.config.json");
    fs::write(
        &config,
        r#"{"name":"app","startup":["withheld-sample"],"env":{"defaultOverlay":"qa"}}"#,
    )
    .unwrap();
    let before = show(&f, &[]);
    assert_eq!(before["overlay"], "qa");
    assert_eq!(before["env"][0]["winning"], "5:qa");
    assert!(
        before["env"][0]["values"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v["secret"] == true)
    );
    assert_eq!(before["project"]["startup"][0], "[redacted:1]");
    assert_eq!(show(&f, &[]), before);
    fs::write(
        &config,
        r#"{"name":"app","startup":["edited"],"env":{"defaultOverlay":"qa"}}"#,
    )
    .unwrap();
    let after = show(&f, &[]);
    assert_eq!(before["project"], after["project"]);
    assert_ne!(
        before["layers"][0]["revision"],
        after["layers"][0]["revision"]
    );
    assert_eq!(
        fs::read_to_string(dir.join("hack.env.default.yaml")).unwrap(),
        env
    );
}

#[test]
fn invalid_json_stops_inheritance_and_diagnostics_keep_private_service_names_out() {
    let f = project();
    let config = f.path.join("checkout/.hack/hack.config.json");
    fs::write(
        &config,
        "{\n\"name\":\"first\",\n\"\\u006eame\":\"withheld-sample\"}",
    )
    .unwrap();
    let invalid = show(&f, &["--branch", "checkout"]);
    assert_eq!(invalid["state"], "invalid");
    assert_eq!(invalid["issues"][0]["line"], 3);
    assert_eq!(invalid["layers"].as_array().unwrap().len(), 1);
    assert!(invalid["layers"][0]["source"].is_null());
    fs::write(config, "{}").unwrap();
    fs::write(f.path.join("checkout/.hack/docker-compose.yml"),"services:\n  \"https://fixture:withheld-sample@invalid.test\": {ports: [70000]}\n  web:\n    depends_on: [api]\n").unwrap();
    let report = show(&f, &[]);
    assert_eq!(
        report["issues"][0]["path"],
        json!(["services", "[redacted]", "ports"])
    );
    assert_eq!(report["issues"][1]["line"], 4);
    assert_eq!(report["services"][0]["name"], "web");
}

fn patch(f: &Fixture, changes: Value) -> Value {
    let view = show(f, &[]);
    let base: serde_json::Map<String, Value> = view["layers"]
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
    json!({"base":base,"changes":changes})
}
fn start(f: &Fixture, apply: bool) -> std::process::Child {
    use std::process::Stdio;
    let mut cmd = f.cmd();
    cmd.current_dir(f.path.join("checkout"));
    cmd.env("HACK_HOME", f.path.join("state")).args([
        "config",
        if apply { "apply" } else { "validate" },
        "--json",
    ]);
    if !apply {
        cmd.arg("--stdin");
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}
fn finish(f: &Fixture, mut child: std::process::Child, patch: &Value) -> Value {
    serde_json::to_writer(child.stdin.take().unwrap(), patch).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.stderr.is_empty());
    assert!(!String::from_utf8_lossy(&out.stdout).contains("withheld-sample"));
    assert!(!f.path.join("unexpected").exists());
    let response: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.success(), response.get("data").is_some());
    response
}
#[test]
fn preview_defers_encryption_and_apply_rejects_a_stale_sibling_before_publishing() {
    use std::os::unix::fs::PermissionsExt;
    let f = project();
    let dir = f.path.join("checkout/.hack");
    let local = dir.join("hack.env.local.yaml");
    let compose = dir.join("docker-compose.yml");
    let config = dir.join("hack.config.json");
    let original = fs::read(&config).unwrap();
    let changes = json!([
 {"kind":"project","layer":"1","path":"name","value":"changed"},
 {"kind":"env","layer":"5","key":"ITEM","value":"withheld-sample","scope":"web","secret":true}]);
    let initial = patch(&f, changes.clone());
    let validated = finish(&f, start(&f, false), &initial);
    assert_eq!(validated["data"]["valid"], true);
    assert!(!local.exists() && !f.path.join("state").exists());
    let mut text = fs::read_to_string(&compose).unwrap();
    text.push_str("# newer sibling\n");
    fs::write(&compose, text).unwrap();
    let stale = finish(&f, start(&f, true), &initial);
    assert_eq!(stale["error"]["code"], "E_CONFLICT");
    assert_eq!(fs::read(&config).unwrap(), original);
    assert!(!local.exists() && !f.path.join("state").exists());
    let updated = patch(&f, changes);
    let saved = finish(&f, start(&f, true), &updated);
    assert_eq!(saved["data"]["changed"], json!(["1", "5"]));
    assert_eq!(saved["data"]["restart_offered"], true);
    let yaml = fs::read_to_string(&local).unwrap();
    assert!(yaml.contains("secure:") && !yaml.contains("withheld-sample"));
    assert_eq!(
        fs::metadata(&local).unwrap().permissions().mode() & 0o077,
        0
    );
    let get = f
        .cmd()
        .current_dir(f.path.join("checkout"))
        .env("HACK_HOME", f.path.join("state"))
        .args(["env", "get", "--service", "web", "ITEM"])
        .output()
        .unwrap();
    assert!(get.status.success() && get.stderr.is_empty());
    assert!(String::from_utf8_lossy(&get.stdout).trim() == "withheld-sample");
    assert_eq!(
        finish(&f, start(&f, true), &updated)["error"]["code"],
        "E_CONFLICT"
    );
    assert_eq!(fs::read_to_string(&local).unwrap(), yaml);
}
#[test]
fn private_slots_cannot_be_reordered_and_invalid_env_edits_do_not_write_earlier_layers() {
    let f = project();
    let dir = f.path.join("checkout/.hack");
    let config = dir.join("hack.config.json");
    let original = r#"{"name":"dashboard","startup":["withheld-sample"]}"#;
    fs::write(&config, original).unwrap();
    for changes in [
        json!([{"kind":"source","layer":"1","text":r#"{"name":"[redacted:1]","startup":["changed"]}"#}]),
        json!([{"kind":"project","layer":"1","path":"name","value":"edited"},{"kind":"env","layer":"5","key":"API_TOKEN","value":"withheld-sample","scope":"global"}]),
    ] {
        let edit = patch(&f, changes);
        let response = finish(&f, start(&f, false), &edit);
        assert_eq!(response["data"]["valid"], false);
        assert_eq!(
            finish(&f, start(&f, true), &edit)["error"]["code"],
            "E_CONFIG_INVALID"
        );
        assert_eq!(fs::read_to_string(&config).unwrap(), original);
        assert!(!dir.join("hack.env.local.yaml").exists());
    }
    let source = show(&f, &[])["layers"][0]["source"]
        .as_str()
        .unwrap()
        .replace("dashboard", "edited");
    let change = patch(&f, json!([{"kind":"source","layer":"1","text":source}]));
    assert_eq!(
        finish(&f, start(&f, true), &change)["data"]["changed"],
        json!(["1"])
    );
    assert_eq!(
        fs::read_to_string(config).unwrap(),
        original.replace("dashboard", "edited")
    );
}

fn journal(f: &Fixture) -> std::path::PathBuf {
    let project = fs::read_dir(f.path.join("state/env-migrations"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    project.join("journal.json")
}
#[test]
fn first_change_migrates_plain_scoped_values_and_records_the_followup_edit() {
    let f = project();
    let dir = f.path.join("checkout/.hack");
    let config = dir.join("hack.config.json");
    fs::write(
        &config,
        r#"{"name":"demo","dev_host":"demo.hack","defaultEnvConfig":"qa"}"#,
    )
    .unwrap();
    fs::write(
        dir.join("hack.env.json"),
        r#"{"version":1,"vars":[{"key":"COLOR","services":["web"]},{"key":"SHARED"}]}"#,
    )
    .unwrap();
    fs::write(dir.join(".env"), "COLOR=green\nSHARED=base\n").unwrap();
    fs::write(dir.join(".env.qa"), "COLOR=purple\n").unwrap();
    let request = patch(
        &f,
        json!([
   {"kind":"project","layer":"1","path":"name","value":"renamed"},
   {"kind":"env","layer":"5","key":"AFTER","scope":"global","value":"new"}]),
    );
    let validated = finish(&f, start(&f, false), &request);
    assert_eq!(validated["data"]["valid"], true);
    assert!(!f.path.join("state").exists() && !dir.join("hack.env.default.yaml").exists());
    let status = finish(&f, start(&f, true), &request);
    assert_eq!(status["data"]["restart_offered"], true);
    let view = show(&f, &[]);
    assert_eq!(view["project"]["name"], "renamed");
    assert_eq!(view["project"]["env"]["defaultOverlay"], "qa");
    assert!(view["project"].get("defaultEnvConfig").is_none());
    let local = fs::read_to_string(dir.join("hack.env.local.yaml")).unwrap();
    assert!(local.contains("AFTER: new") && local.contains("web:\n    COLOR: green"));
    let overlay = fs::read_to_string(dir.join("hack.env.qa.local.yaml")).unwrap();
    assert!(overlay.contains("COLOR: purple") && !overlay.contains("SHARED"));
    let log: Value = serde_json::from_slice(&fs::read(journal(&f)).unwrap()).unwrap();
    assert_eq!(log["state"], "complete");
    assert_eq!(log["configEdits"].as_array().unwrap().len(), 2);
    for edit in log["configEdits"].as_array().unwrap() {
        assert_eq!(edit["committed"], true);
        assert_ne!(edit["before"]["sha256"], edit["after"]["sha256"]);
    }
    assert!(dir.join(".env").is_file());
    assert!(dir.join("hack.env.json").is_file());
}

#[test]
fn first_change_reuses_the_planned_encryption_key_without_publishing_the_store() {
    use aes_gcm::{AeadInOut, Aes256Gcm, KeyInit, Nonce};
    use base64::{Engine, engine::general_purpose::STANDARD};
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;
    let f = project();
    let dir = f.path.join("checkout/.hack");
    fs::write(dir.join("hack.config.json"),r#"{"name":"demo","controlPlane":{"secrets":{"backend":"encrypted_file","encryptedFile":{"keyPath":"test.key","path":"old.json"}}}}"#).unwrap();
    fs::write(
        dir.join("hack.env.json"),
        r#"{"version":1,"vars":[{"key":"PRIOR","source":"keychain","services":["web"]}]}"#,
    )
    .unwrap();
    let mut random = [0u8; 32];
    getrandom::fill(&mut random).unwrap();
    let key = STANDARD.encode(random);
    let cipher = Aes256Gcm::new_from_slice(&Sha256::digest(key.as_bytes())).unwrap();
    let iv = [0u8; 12];
    let mut data=serde_json::to_vec(&json!({"version":1,"entries":{"demo::PRIOR":"withheld-sample-old","other::PRIOR":"foreign","demo::UNLISTED":"not-in-contract"}})).unwrap();
    let tag = cipher
        .encrypt_inout_detached(&Nonce::from(iv), b"", data.as_mut_slice().into())
        .unwrap();
    let encrypted=json!({"version":1,"algorithm":"aes-256-gcm","iv":STANDARD.encode(iv),"tag":STANDARD.encode(tag),"ciphertext":STANDARD.encode(data)}).to_string();
    for (file, body) in [("test.key", &key), ("old.json", &encrypted)] {
        let path = f.path.join("checkout").join(file);
        fs::write(&path, body).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let request = patch(
        &f,
        json!([{"kind":"env","layer":"3","key":"NEW","scope":"web","secret":true,"value":"withheld-sample-new"}]),
    );
    let key_path = f.path.join("checkout/.hack.secret.key");
    fs::rename(f.path.join("checkout/test.key"), f.path.join("held")).unwrap();
    assert_eq!(
        finish(&f, start(&f, false), &request)["data"]["valid"],
        true
    );
    assert!(!key_path.exists() && !f.path.join("checkout/test.key").exists());
    fs::rename(f.path.join("held"), f.path.join("checkout/test.key")).unwrap();
    let outcome = finish(&f, start(&f, true), &request);
    assert_eq!(outcome["ok"], true);
    assert_eq!(
        fs::metadata(&key_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let doc = fs::read_to_string(dir.join("hack.env.default.yaml")).unwrap();
    assert!(
        !doc.contains("withheld-sample") && !doc.contains("UNLISTED") && !doc.contains("foreign")
    );
    assert!(
        !fs::read_to_string(journal(&f))
            .unwrap()
            .contains("withheld-sample")
    );
    for (name, expected) in [
        ("PRIOR", "withheld-sample-old"),
        ("NEW", "withheld-sample-new"),
    ] {
        let get = f
            .cmd()
            .current_dir(f.path.join("checkout"))
            .env("HACK_HOME", f.path.join("state"))
            .args(["env", "get", "--service", "web", name])
            .output()
            .unwrap();
        assert!(get.status.success() && get.stderr.is_empty());
        assert!(String::from_utf8_lossy(&get.stdout).trim() == expected);
    }
    assert!(fs::read_to_string(f.path.join("checkout/old.json")).unwrap() == encrypted);
    assert!(fs::read_to_string(f.path.join("checkout/test.key")).unwrap() == key);
}

#[test]
fn deferred_compose_repair_checks_delivery_and_rolls_back_through_the_original_snapshot() {
    let f = project();
    let dir = f.path.join("checkout/.hack");
    let compose = dir.join("docker-compose.yml");
    let initial = "services:\n  web:\n    image: scratch\n    env_file: [.env]\n";
    fs::write(&compose, initial).unwrap();
    fs::write(
        dir.join("hack.config.json"),
        r#"{"name":"demo","dev_host":"demo.hack"}"#,
    )
    .unwrap();
    fs::write(
        dir.join("hack.env.json"),
        r#"{"version":1,"vars":[{"key":"COLOR","services":["web"]}]}"#,
    )
    .unwrap();
    fs::write(dir.join(".env"), "COLOR=blue\n").unwrap();
    let request = patch(
        &f,
        json!([{"kind":"env","layer":"5","key":"AFTER","scope":"global","value":"saved"}]),
    );
    assert!(finish(&f, start(&f, true), &request).get("data").is_some());
    let journal = journal(&f);
    let read = || serde_json::from_slice::<Value>(&fs::read(&journal).unwrap()).unwrap();
    let original = read();
    assert_eq!(original["composeRepair"], "deferred");
    assert_eq!(fs::read_to_string(&compose).unwrap(), initial);
    let migrate = |args: &[&str], ok: bool| {
        let out = f
            .cmd()
            .current_dir(f.path.join("checkout"))
            .env("HACK_HOME", f.path.join("state"))
            .args(["env", "migrate", "--json"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.success(), ok);
        assert!(!f.path.join("unexpected").exists());
        assert!(!String::from_utf8_lossy(&out.stdout).contains("withheld-sample"));
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let layer = dir.join("hack.env.local.yaml");
    let text = fs::read_to_string(&layer).unwrap();
    fs::write(&layer, text.replace("blue", "withheld-sample")).unwrap();
    let refused = migrate(&[], true);
    assert_eq!(refused["data"]["composeRepair"], "unavailable");
    assert_eq!(refused["data"]["status"], "recovery_required");
    migrate(&["--apply"], false);
    assert_eq!(fs::read_to_string(&compose).unwrap(), initial);
    assert_eq!(read(), original);
    fs::write(&layer, text).unwrap();
    assert_eq!(migrate(&[], true)["data"]["status"], "ready");
    let done = migrate(&["--apply"], true);
    assert_eq!(done["data"]["manifestPath"], original["manifestPath"]);
    assert_eq!(done["data"]["status"], "applied");
    assert_eq!(read()["composeRepair"], "complete");
    assert!(!fs::read_to_string(&compose).unwrap().contains("env_file"));
    let rollback = [
        "--rollback-manifest",
        original["manifestPath"].as_str().unwrap(),
    ];
    assert_eq!(migrate(&rollback, true)["data"]["status"], "restored");
    assert_eq!(fs::read_to_string(&compose).unwrap(), initial);
    assert!(!layer.exists());
}
