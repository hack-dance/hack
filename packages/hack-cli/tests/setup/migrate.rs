//! Private homes only. No installed client or network service participates.
use super::{Fixture, fixture, reference};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::Output,
};

const CODEX: &str = ".codex/skills/hack-cli/SKILL.md";
const INIT: &str = ".claude/skills/hack-init/SKILL.md";
const CURSOR: &str = ".cursor/rules/hack.mdc";
const SHARED: &str = ".ai/skills/hack-cli/SKILL.md";
const RULE: &str = include_str!("../../../../.cursor/rules/hack.mdc");
const SKILL: &str = include_str!("../../../../.codex/skills/hack-cli/SKILL.md");
const START: &str = include_str!("../../../../.codex/skills/hack-init/SKILL.md");

fn put(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o640)).unwrap();
}
fn home() -> Fixture {
    let f = fixture();
    fs::create_dir_all(f.path.join("work/.git")).unwrap();
    for executable in ["codex", "claude", "cursor", "hack-cli-compat"] {
        f.script(executable, r#"touch "$HOME/launched";exit 41"#)
    }
    f
}
fn command(f: &Fixture, bin: &Path, args: &[&str]) -> Output {
    let out = f
        .command_at(bin)
        .current_dir(f.path.join("work"))
        .env("HACK_HOME", f.path.join("storage"))
        .env("HACK_NO_INTERACTIVE", "1")
        .args(["setup", "migrate"])
        .args(args)
        .output()
        .unwrap();
    assert!(!f.path.join("launched").exists());
    out
}

fn read(f: &Fixture, bin: &Path, args: &[&str], code: i32) -> Value {
    let mut full = args.to_vec();
    full.push("--json");
    let out = command(f, bin, &full);
    assert_eq!(out.status.code(), Some(code), "{args:?}: {out:?}");
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{out:?}"));
    assert!(out.stderr.is_empty(), "{out:?}");
    doc
}
fn enable(f: &Fixture) {
    put(
        &f.path.join(".codex/config.toml"),
        "[plugins.\"hack@hack-dance\"]\nenabled = true\n",
    );
}
fn install(f: &Fixture) {
    let root = f.path.join("work");
    put(&root.join(CODEX), SKILL);
    put(&root.join(CURSOR), RULE);
    put(&root.join(INIT), START);
    put(&f.path.join(SHARED), SKILL);
}

#[test]
fn decisions_are_per_client_and_nearest_settings_win() {
    let f = home();
    install(&f);
    let root = f.path.join("work");
    put(
        &f.path.join(".claude/settings.json"),
        r#"{"enabledPlugins":{"hack@hack-dance":true}}"#,
    );
    let plugin = f.path.join("plugin");
    put(
        &f.path.join(".claude/plugins/installed_plugins.json"),
        &json!({"plugins":{"hack@hack-dance":[{"installPath":plugin}]}}).to_string(),
    );
    enable(&f);
    let preview = || read(&f, &f.binary, &["--all-scopes"], 0);
    assert_eq!(preview()["data"]["plugins"][0]["status"], "incomplete");
    put(&plugin.join("skills/hack-cli/SKILL.md"), SKILL);
    put(&plugin.join("skills/hack-init/SKILL.md"), START);
    let doc = preview();
    assert_eq!(
        doc["data"]["counts"],
        json!({"remove":3,"preserve":1,"absent":5})
    );
    put(
        &root.join(".claude/settings.local.json"),
        r#"{"enabledPlugins":{"hack@hack-dance":false}}"#,
    );
    put(&root.join(".codex/config.toml"), "invalid = [");
    let doc = read(&f, &f.binary, &["--all-scopes", "--apply"], 1);
    assert_eq!(doc["data"]["plugins"][0]["status"], "disabled");
    assert_eq!(doc["data"]["plugins"][1]["status"], "unreadable");
    assert_eq!(doc["data"]["reason"], "blocked");
    assert!(root.join(INIT).exists() && root.join(CODEX).exists());
    assert!(!f.path.join("storage/agent-migrations").exists());
}

#[test]
fn customized_and_linked_files_survive_skipped_checks() {
    let f = home();
    let root = f.path.join("work");
    put(&root.join(CURSOR), RULE);
    put(&root.join(INIT), &format!("{START}edited"));
    let linked = f.path.join("other");
    put(&linked.join("SKILL.md"), SKILL);
    fs::create_dir_all(root.join(".codex/skills")).unwrap();
    symlink(&linked, root.join(".codex/skills/hack-cli")).unwrap();
    let doc = read(&f, &f.binary, &["--apply", "--skip-plugin-check", "all"], 0);
    assert_eq!(doc["data"]["status"], "nothing-to-migrate");
    for (i, reason) in [
        "no-plugin-replacement",
        "customized-content",
        "symlinked-path",
    ]
    .iter()
    .enumerate()
    {
        assert_eq!(doc["data"]["targets"][i]["reason"], *reason)
    }
    assert_eq!(fs::read_to_string(root.join(CODEX)).unwrap(), SKILL);
    assert!(root.join(INIT).exists() && root.join(CURSOR).exists());
    assert!(!f.path.join("storage/agent-migrations").exists());
}

fn apply(f: &Fixture, bin: &Path) -> PathBuf {
    let doc = read(
        f,
        bin,
        &["--apply", "--all-scopes", "--skip-plugin-check", "claude"],
        0,
    );
    assert_eq!(doc["data"]["status"], "applied");
    assert_eq!(doc["data"]["results"].as_array().unwrap().len(), 3);
    assert!(!f.path.join("work").join(CODEX).exists());
    assert!(!f.path.join("work").join(INIT).exists());
    assert!(!f.path.join(SHARED).exists());
    assert_eq!(
        fs::read_to_string(f.path.join("work").join(CURSOR)).unwrap(),
        RULE
    );
    let manifest = PathBuf::from(doc["data"]["manifestPath"].as_str().unwrap());
    assert_eq!(
        manifest.metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(manifest.starts_with(f.path.join("storage/agent-migrations")));
    manifest
}
fn rollback(f: &Fixture, bin: &Path, manifest: &Path, code: i32) -> Value {
    read(
        f,
        bin,
        &["--rollback-manifest", manifest.to_str().unwrap()],
        code,
    )["data"]
        .clone()
}
fn restored(f: &Fixture) {
    for (path, text) in [
        (f.path.join(SHARED), SKILL),
        (f.path.join("work").join(CODEX), SKILL),
        (f.path.join("work").join(INIT), START),
    ] {
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o640);
    }
}

#[test]
fn validate_every_entry_before_recovering_and_never_replace_new_content() {
    let f = home();
    install(&f);
    enable(&f);
    let root = f.path.join("work");
    let manifest = apply(&f, &f.binary);
    let mut doc: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    assert_eq!(doc["state"], "applied");
    let bad = f.path.join("invalid.json");
    for key in [
        "root",
        "path",
        "target",
        "sha256",
        "contentBase64",
        "relativePath",
        "mode",
    ] {
        let mut invalid = doc.clone();
        invalid["entries"][2][key] = json!("modified");
        put(&bad, &invalid.to_string());
        assert_eq!(
            rollback(&f, &f.binary, &bad, 1)["status"],
            "invalid-manifest"
        );
        assert!(!root.join(CODEX).exists() && !root.join(INIT).exists());
    }
    doc["state"] = json!("applying");
    for row in doc["entries"].as_array_mut().unwrap() {
        row.as_object_mut().unwrap().remove("outcome");
    }
    let recovering = f.path.join("applying.json");
    put(&recovering, &doc.to_string());
    put(&root.join(CODEX), "newer\n");
    let data = rollback(&f, &f.binary, &recovering, 1);
    assert_eq!(data["results"][0]["status"], "restored");
    assert_eq!(data["results"][1]["status"], "conflict");
    assert_eq!(fs::read_to_string(root.join(CODEX)).unwrap(), "newer\n");
    assert_eq!(
        rollback(&f, &f.binary, &manifest, 1)["results"][0]["status"],
        "already-present"
    );
}

#[test]
fn older_cursor_backups_restore_but_cannot_supply_arbitrary_bytes() {
    let f = home();
    let root = f.path.join("work");
    let file = f.path.join("prior.json");
    let record = |text: &str| {
        put(&file,&json!({"version":1,"kind":"hack-plugin-migration","id":"historic","createdAt":"2026-10-01T00:00:00Z","state":"applied",
            "entries":[{"scope":"project","root":root,"target":"cursor-rules","path":root.join(CURSOR),"relativePath":CURSOR,
                "mode":0o640,"sha256":format!("{:x}",hack_runtime_core::Hex(Sha256::digest(text.as_bytes()))),"contentBase64":STANDARD.encode(text)}]}).to_string())
    };
    record(&format!("{RULE}\ncustom"));
    assert_eq!(
        rollback(&f, &f.binary, &file, 1)["status"],
        "invalid-manifest"
    );
    assert!(!root.join(CURSOR).exists());
    record(RULE);
    assert_eq!(
        rollback(&f, &f.binary, &file, 0)["results"][0]["status"],
        "restored"
    );
    assert_eq!(fs::read_to_string(root.join(CURSOR)).unwrap(), RULE);
}

#[test]
fn identical_project_and_global_roots_remain_recoverable() {
    let f = home();
    enable(&f);
    put(&f.path.join(CODEX), SKILL);
    fs::create_dir(f.path.join(".git")).unwrap();
    let doc = read(
        &f,
        &f.binary,
        &[
            "--all-scopes",
            "--codex",
            "--path",
            f.path.to_str().unwrap(),
            "--apply",
        ],
        0,
    );
    let path = Path::new(doc["data"]["manifestPath"].as_str().unwrap());
    assert_eq!(rollback(&f, &f.binary, path, 0)["status"], "rolled-back");
    assert_eq!(fs::read_to_string(f.path.join(CODEX)).unwrap(), SKILL);
}

#[test]
#[ignore = "requires a compiled TypeScript reference"]
fn compare_migration_plans_refusals_and_cross_language_restore() {
    let f = home();
    install(&f);
    let ts = reference();
    for (args, code) in [
        (&[][..], 0),
        (&["--codex", "--global"], 0),
        (&["--apply"], 1),
        (&["--all-scopes", "--skip-plugin-check", "all"], 0),
        (&["--cursor", "--apply"], 0),
        (&["--skip-plugin-check", "bogus"], 1),
        (&["--rollback-manifest", "absent"], 1),
    ] {
        assert_eq!(
            read(&f, &f.binary, args, code),
            read(&f, &ts, args, code),
            "{args:?}"
        );
    }
    for args in [
        &["--all-scopes", "--codex"][..],
        &["--apply", "--codex"],
        &["--cursor", "--apply"],
        &["--rollback-manifest", "absent"],
    ] {
        let a = command(&f, &f.binary, args);
        let b = command(&f, &ts, args);
        assert_eq!(a.status.code(), b.status.code());
        assert_eq!(
            String::from_utf8_lossy(&a.stdout),
            String::from_utf8_lossy(&b.stdout),
            "{args:?}"
        );
        assert_eq!(
            String::from_utf8_lossy(&a.stderr),
            String::from_utf8_lossy(&b.stderr),
            "{args:?}"
        );
    }
    enable(&f);
    for (writer, reader) in [(&f.binary, &ts), (&ts, &f.binary)] {
        let manifest = apply(&f, writer);
        assert_eq!(rollback(&f, reader, &manifest, 0)["status"], "rolled-back");
        restored(&f);
    }
}
