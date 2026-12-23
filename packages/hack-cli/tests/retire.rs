mod common;
#[path = "common/pty.rs"]
mod pty;

use aes_gcm::{AeadInOut, Aes256Gcm, KeyInit, Nonce};
use base64::{Engine, engine::general_purpose::STANDARD};
use common::Fixture;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const FIXTURE: &str = "mock-reader";
const PAYLOAD: &str = "mock-entry";
const ENV: &str = "HACK_SECRETS_FILE_KEY";

fn envelope() -> Vec<u8> {
    let cipher = Aes256Gcm::new_from_slice(&Sha256::digest(FIXTURE.as_bytes())).unwrap();
    let mut iv = [0u8; 12];
    getrandom::fill(&mut iv).unwrap();
    let mut body = serde_json::to_vec(&json!({"version":1,"entries":{"demo":PAYLOAD}})).unwrap();
    let tag = cipher
        .encrypt_inout_detached(&Nonce::from(iv), b"", body.as_mut_slice().into())
        .unwrap();
    serde_json::to_vec(&json!({"version":1,"algorithm":"aes-256-gcm","iv":STANDARD.encode(iv),"tag":STANDARD.encode(tag),"ciphertext":STANDARD.encode(body)})).unwrap()
}

fn put(path: &Path, data: impl AsRef<[u8]>) {
    fs::write(path, data).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}
fn configure(dir: &Path, store: &Path, key: &Path) {
    let cfg = json!({"name":"demo","controlPlane":{"secrets":{"backend":"encrypted_file","encryptedFile":{"path":store,"keyPath":key}}}});
    put(&dir.join("hack.config.json"), cfg.to_string());
}
struct Case {
    f: Fixture,
    project: PathBuf,
    home: PathBuf,
    store: PathBuf,
    key: PathBuf,
    bytes: Vec<u8>,
    binary: PathBuf,
}
impl Case {
    fn new(reference: bool) -> Self {
        let f = Fixture::new();
        let home = f.path.join("private");
        let project = f.path.join("demo/.hack");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir(&home).unwrap();
        put(
            &project.join("docker-compose.yml"),
            "services: {web: {image: app}}\n",
        );
        let store = home.join("secrets.enc.json");
        let key = home.join("secrets-file.key");
        let bytes = envelope();
        put(&store, &bytes);
        configure(&project, &store, &key);
        let binary = if reference {
            std::env::var_os("HACK_CLI_REFERENCE").unwrap().into()
        } else {
            f.binary.clone()
        };
        Self {
            f,
            project,
            home,
            store,
            key,
            bytes,
            binary,
        }
    }
    fn cmd(&self) -> Command {
        let mut cmd = self.f.command_at(&self.binary);
        cmd.env("HACK_HOME", &self.home)
            .args(["secrets", "retire-store", "--path"])
            .arg(self.project.parent().unwrap());
        cmd
    }
    fn yes(&self) -> Command {
        let mut cmd = self.cmd();
        cmd.args(["--yes", "--allow-unchecked"]);
        cmd
    }
    fn intact(&self) {
        assert!(fs::read(&self.store).is_ok_and(|b| b == self.bytes));
        assert!(!self.home.join("secrets.enc.json.lock").exists());
    }
    fn archives(&self) -> Vec<PathBuf> {
        fs::read_dir(&self.home)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("secrets.enc.json.retired-")
            })
            .collect()
    }
    fn reader(&self) -> PathBuf {
        let root = self.f.path.join("feature");
        let dir = root.join(".hack");
        fs::create_dir_all(&dir).unwrap();
        let alias = self.f.path.join("alias");
        symlink(&self.home, &alias).unwrap();
        configure(
            &dir,
            &alias.join("secrets.enc.json"),
            Path::new("custom.key"),
        );
        let row = json!({"id":"1","name":"reader","projectDirName":".hack","repoRoot":self.project.parent(),"projectDir":self.project,"createdAt":"now","worktrees":[{"path":root,"lastSeenAt":"now"}]});
        put(
            &self.home.join("projects.json"),
            json!({"version":1,"projects":[row]}).to_string(),
        );
        root.join("custom.key")
    }
}

#[track_caller]
fn check(cmd: &mut Command, code: i32, part: &str) -> String {
    let out = cmd.stdin(Stdio::null()).output().unwrap();
    let all = [out.stdout, out.stderr].concat();
    let text = String::from_utf8_lossy(&all).into_owned();
    assert!(!text.contains(PAYLOAD) && !text.contains(FIXTURE));
    assert_eq!(
        out.status.code(),
        Some(code),
        "expected {part}, got {} bytes",
        all.len()
    );
    assert!(
        text.contains(part),
        "missing {part}, got {} bytes",
        all.len()
    );
    text
}

fn reversible(reference: bool) {
    let c = Case::new(reference);
    let before = c.store.metadata().unwrap();
    check(c.cmd().arg("--yes"), 1, "--allow-unchecked");
    check(
        c.cmd().args(["--allow-unchecked", "--no-interactive"]),
        1,
        "--yes",
    );
    c.intact();
    let text = check(&mut c.yes(), 0, "Nothing was deleted");
    assert!(!c.store.exists() && !c.key.exists());
    let paths = c.archives();
    assert_eq!(paths.len(), 1);
    let dir = &paths[0];
    assert_eq!(dir.metadata().unwrap().mode() & 0o777, 0o700);
    let archived = dir.join(c.store.file_name().unwrap());
    assert!(text.contains(&format!("mv {} {}", archived.display(), c.store.display())));
    assert_eq!(archived.metadata().unwrap().ino(), before.ino());
    fs::rename(&archived, &c.store).unwrap();
    c.intact();
}

fn openers(reference: bool) {
    let c = Case::new(reference);
    check(c.yes().env(ENV, FIXTURE), 1, "opens with the key in use");
    put(&c.key, FIXTURE);
    check(&mut c.yes(), 1, "opens with the key in use");
    check(c.yes().env(ENV, "other"), 1, "still opens");
    put(&c.key, "other");
    let key = c.reader();
    put(&key, FIXTURE);
    check(&mut c.yes(), 1, "reader (worktree feature)");
    c.intact();
    put(&key, "wrong");
    check(&mut c.yes(), 0, "Moved");
    assert_eq!(fs::read_to_string(&key).unwrap(), "wrong");
    assert_eq!(fs::read_to_string(&c.key).unwrap(), "other");
}

fn refuse(reference: bool) {
    let c = Case::new(reference);
    let alias = c.f.path.join("end");
    symlink(&c.store, &alias).unwrap();
    configure(&c.project, &alias, &c.key);
    check(&mut c.yes(), 1, "itself a symlink");
    configure(&c.project, &c.store, &c.store);
    check(&mut c.yes(), 1, "own key file");
    put(&c.project.join("hack.config.json"), "not-json");
    check(&mut c.yes(), 1, "does not parse");
    c.intact();
    configure(&c.project, &c.store, &c.key);
    put(&c.store, "not a store");
    check(&mut c.yes(), 1, "not a Hack encrypted secret store");
    assert_eq!(fs::read_to_string(&c.store).unwrap(), "not a store");
    put(&c.store, &c.bytes);
    put(&c.home.join("projects.json"), "{");
    check(c.cmd().arg("--yes"), 1, "registry");
    c.intact();
    assert!(c.archives().is_empty());
}

fn alias(reference: bool) {
    let c = Case::new(reference);
    let dir = c.f.path.join("alias'\r\x1b[2K");
    symlink(&c.home, &dir).unwrap();
    configure(&c.project, &dir.join("secrets.enc.json"), &c.key);
    let response = check(&mut c.yes(), 0, "configured as");
    assert!(response.contains("alias'\\x0d\\x1b[2K"));
    assert!(!response.contains("\x1b[2K"));
    assert_eq!(c.archives().len(), 1);
}

#[test]
fn reversible_private_archive_needs_explicit_consent() {
    reversible(false)
}
#[test]
fn active_override_and_registered_worktree_keys_are_independent_evidence() {
    openers(false)
}
#[test]
fn aliases_controls_and_the_restore_command_are_safe_to_display() {
    alias(false)
}
#[test]
fn malformed_documents_aliases_and_unknown_registries_do_not_authorize_a_move() {
    refuse(false)
}

#[test]
#[ignore = "requires an isolated TypeScript reference"]
fn retirement_matches_the_typescript_reference() {
    reversible(true);
    openers(true);
    refuse(true);
    alias(true);
    nested(true);
}

fn ask(c: &Case) -> pty::Pty {
    let mut cmd = c.f.cmd();
    cmd.env("HACK_HOME", &c.home)
        .args(["secrets", "retire-store", "--allow-unchecked", "--path"])
        .arg(c.project.parent().unwrap());
    let mut term = pty::Pty::spawn(&mut cmd);
    term.until(|t| t.sent("[y/N]"));
    assert!(term.sent(c.store.to_str().unwrap()));
    term
}

#[test]
fn default_no_interrupt_and_replacement_after_confirmation_never_move_a_store() {
    let c = Case::new(false);
    c.f.script("hack-cli-compat", r#"touch "$HOME/replay";exit 78"#);
    for (input, code) in [(b'\r', 0), (3, 1)] {
        let mut term = ask(&c);
        term.send(&[input]);
        term.expect_exit(code);
        c.intact();
    }
    let mut term = ask(&c);
    let other = c.home.join("other");
    put(&other, &c.bytes);
    fs::rename(&c.store, c.home.join("before")).unwrap();
    fs::rename(&other, &c.store).unwrap();
    term.send(b"y");
    term.expect_exit(1);
    c.intact();
    let mut term = ask(&c);
    let path = c.reader();
    put(&path, FIXTURE);
    term.send(b"y");
    term.expect_exit(1);
    c.intact();
    assert!(c.archives().is_empty());
    assert!(!c.f.path.join("replay").exists());
}

#[test]
fn a_key_restored_while_the_writer_holds_the_lock_is_rechecked() {
    let c = Case::new(false);
    let lock = c.home.join("secrets.enc.json.lock");
    let mut term = ask(&c);
    put(&lock, format!("{}\n", std::process::id()));
    term.send(b"y");
    std::thread::sleep(std::time::Duration::from_millis(150));
    assert!(term.child.try_wait().unwrap().is_none());
    put(&c.key, FIXTURE);
    fs::remove_file(&lock).unwrap();
    term.expect_exit(1);
    c.intact();
    assert!(c.archives().is_empty());
}

#[test]
fn lock_aliases_unreadable_and_shared_files_are_not_lost_keys() {
    let c = Case::new(false);
    put(&c.key, "fixture");
    fs::set_permissions(&c.key, fs::Permissions::from_mode(0o644)).unwrap();
    check(&mut c.yes(), 1, "key refused");
    c.intact();
    let alias = c.home.join("other");
    symlink(&c.key, &alias).unwrap();
    configure(&c.project, &c.store, &alias);
    check(&mut c.yes(), 1, "key refused");
    c.intact();
    let lock = c.home.join("secrets.enc.json.lock");
    put(&lock, "2147483646\n");
    configure(&c.project, &c.store, &lock);
    check(&mut c.yes(), 1, "lock");
    assert_eq!(fs::read_to_string(&lock).unwrap(), "2147483646\n");
    assert!(c.store.exists() && c.archives().is_empty());
}

#[test]
fn cloud_selection_inherits_the_global_file_and_keeps_the_relative_key_at_the_project_root() {
    let c = Case::new(false);
    put(
        &c.home.join("hack.config.json"),
        r#"{"controlPlane":{"secrets":{"backend":"cloud","encryptedFile":{"keyPath":"client.key"}}}}"#,
    );
    put(&c.project.join("hack.config.json"), r#"{"name":"demo"}"#);
    let key = c.project.parent().unwrap().join("client.key");
    put(&key, FIXTURE);
    check(&mut c.yes(), 1, "opens with the key in use");
    c.intact();
    put(&key, "wrong");
    check(&mut c.yes(), 0, "Nothing was deleted");
    assert_eq!(fs::read_to_string(&key).unwrap(), "wrong");
}

#[test]
fn candidate_uses_its_own_store_before_requesting_confirmation() {
    let c = Case::new(false);
    c.f.script("hack-cli-compat", "echo replay >> replay;exit 81");
    // Only the receipt's CLI home selects a file store. An inherited global
    // config (or a lookup before activation) would select the OS keychain.
    configure(&c.home, &c.store, &c.key);
    let project = c.project.join("hack.config.json");
    put(&project, r#"{"name":"demo"}"#);
    let mut cmd = c.cmd();
    cmd.env("HACK_HOME", c.f.path.join("inherited"))
        .env("HACK_GLOBAL_CONFIG_PATH", &project)
        .env("HACK_DEBUG", "yes")
        .env("HACK_CANDIDATE_DEFAULT", "native")
        .env("HACK_CANDIDATE_ENTRYPOINT", c.f.path.join("hack-next"))
        .env("HACK_NATIVE_BINARY", c.f.path.join("hack-native"))
        .env("HACK_CANDIDATE_CLI_HOME", &c.home)
        .env("HACK_CANDIDATE_NATIVE_HOME", c.f.path.join("native"))
        .args(["--allow-unchecked", "--no-interactive"]);
    check(&mut cmd, 1, "--yes");
    c.intact();
    assert!(c.archives().is_empty());
    assert!(!c.f.path.join("replay").exists());
}

#[test]
fn an_unrelated_control_section_cannot_hide_a_known_opener() {
    let c = Case::new(false);
    let key = c.reader();
    put(&key, FIXTURE);
    let path = key.parent().unwrap().join(".hack/hack.config.json");
    let mut value: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    value["controlPlane"]["nodeId"] = json!("old-node");
    put(&path, value.to_string());
    check(&mut c.yes(), 1, "reader (worktree feature)");
    c.intact();
}

fn nested(reference: bool) {
    let c = Case::new(reference);
    let root = c.project.parent().unwrap().join("nested");
    let fallback = root.join(".dev");
    fs::create_dir_all(&fallback).unwrap();
    put(
        &fallback.join("docker-compose.yml"),
        "services: {api: {image: app}}\n",
    );
    let unrelated = c.home.join("nested.json");
    let before = envelope();
    put(&unrelated, &before);
    configure(&fallback, &unrelated, &c.key);
    let mut command = c.f.command_at(&c.binary);
    command
        .env("HACK_HOME", &c.home)
        .args([
            "secrets",
            "retire-store",
            "--yes",
            "--allow-unchecked",
            "--path",
        ])
        .arg(&root);
    check(&mut command, 0, "Moved");
    assert!(
        fs::read(&unrelated).is_ok_and(|bytes| bytes == before),
        "the nested .dev store must stay untouched"
    );
    assert!(!c.store.exists());
    assert_eq!(c.archives().len(), 1);
}
#[test]
fn enclosing_hack_project_takes_priority_over_a_nested_dev_fallback() {
    nested(false)
}
