//! CLI layer selection below a checkout. The provider lives outside Git.
use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::Value;
use std::path::PathBuf;

const LOCAL: &str = ".hack/hack.env.local.yaml";
const DEFAULT: &str = ".hack/hack.env.default.yaml";

fn primary(f: &Fixture) -> PathBuf {
    compiler::protocol(f);
    let dir = f.path.join("primary");
    fs::create_dir(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main", "--template="]);
    dir
}

fn project(f: &Fixture) -> PathBuf {
    let root = primary(f).join("apps/site");
    native_project(&root, "ordinary");
    root
}

fn layer(path: &Path, header: &str, value: &str) {
    private(
        path,
        &format!(
            "version: 1\n{header}secretsprovider: project_key\nvalues:\n  global:\n    DEMO: {value}\n"
        ),
    );
}

fn piped(cmd: &mut Command, input: &[u8]) -> std::process::Output {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap()
}

fn run(f: &Fixture, root: &Path, args: &[&str]) -> Vec<u8> {
    let out = f.cmd().current_dir(root).args(args).output().unwrap();
    assert!(out.status.success(), "{args:?} exited with {}", out.status);
    assert!(out.stderr.is_empty());
    out.stdout
}

#[test]
fn authored_commands_use_the_selected_worktree_index_even_under_a_git_hook() {
    let f = Fixture::new();
    let main = primary(&f);
    git(&main, &["commit", "--allow-empty", "-qm", "fixture"]);
    git(
        &main,
        &["worktree", "add", "-q", "-b", "topic", "../linked"],
    );
    let root = f.path.join("linked/apps/site");
    native_project(&root, "ordinary");
    let path = root.join(LOCAL);
    layer(&path, "", "overlay");
    let hook = |args: &[&str]| {
        let out = f
            .cmd()
            .current_dir(&root)
            .env("GIT_DIR", main.join(".git"))
            .env("GIT_WORK_TREE", &main)
            .env("GIT_INDEX_FILE", main.join(".git/index"))
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?} exited with {}", out.status);
        assert!(out.stderr.is_empty());
        out.stdout
    };
    assert_eq!(hook(&["env", "get", "DEMO"]), b"overlay");
    git(&root, &["add", "--", LOCAL]);
    assert_eq!(hook(&["env", "get", "DEMO"]), b"ordinary");
    assert_eq!(hook(&["env", "get", "DEMO", "--env", "local"]), b"overlay");
    let overlays = hook(&["env", "overlay", "list", "--json"]);
    let report: Value = serde_json::from_slice(&overlays).unwrap();
    assert_eq!(report["data"]["overlays"][0]["name"], "local");

    layer(
        &root.join(".hack/hack.env.default.local.yaml"),
        "",
        "private",
    );
    let list = hook(&["env", "list", "--json", "--plaintext-values"]);
    let report: Value = serde_json::from_slice(&list).unwrap();
    assert_eq!(report["vars"][0]["value"], "private");
    for group in ["env", "host"] {
        assert_eq!(
            hook(&[group, "exec", "--", "/bin/sh", "-c", r#"printf %s "$DEMO""#]),
            b"private"
        );
    }
}

#[test]
fn native_service_metadata_uses_the_label_below_a_checkout_root() {
    let f = Fixture::new();
    let root = project(&f);
    let path = root.join(LOCAL);
    private(
        &path,
        "version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    EXTRA: fixture\n",
    );
    let metadata = || {
        let plan = run(&f, &root, &["config", "plan", "--json"]);
        let report: Value = serde_json::from_slice(&plan).unwrap();
        report["environment_plan"]["workloads"]["web"].clone()
    };
    let before = metadata();
    assert_eq!(before["EXTRA"]["kind"], "managed");
    git(&root, &["add", "--", LOCAL]);
    assert_eq!(metadata(), before);
    private(
        &path,
        "version: 1\nenvironment: local\nsecretsprovider: project_key\nvalues:\n  global:\n    EXTRA: fixture\n",
    );
    assert!(metadata().get("EXTRA").is_none());
}

#[test]
fn a_separate_git_directory_can_supply_tracking_information() {
    let f = Fixture::new();
    compiler::protocol(&f);
    git(
        &f.path,
        &[
            "init",
            "-q",
            "--template=",
            "--separate-git-dir",
            "metadata",
            "work",
        ],
    );
    let root = f.path.join("work/apps/site");
    native_project(&root, "ordinary");
    layer(&root.join(LOCAL), "", "override");
    let read = || run(&f, &root, &["env", "get", "DEMO"]);
    assert_eq!(read(), b"override");
    git(&root, &["add", "--", LOCAL]);
    assert_eq!(read(), b"ordinary");
    let list = run(&f, &root, &["env", "overlay", "list", "--json"]);
    let report: Value = serde_json::from_slice(&list).unwrap();
    assert_eq!(report["data"]["overlays"][0]["name"], "local");
}

#[test]
fn private_edits_transfer_before_consuming_stdin() {
    let f = Fixture::new();
    let root = project(&f);
    let path = root.join(LOCAL);
    layer(&path, "", "shared");
    let before = fs::read(&path).unwrap();
    git(&root, &["add", "--", LOCAL]);
    f.script("hack-cli-compat", "cat; exit 81");
    for (args, input) in [
        (
            &["env", "set", "--local", "DEMO", "--value-stdin"][..],
            "edit",
        ),
        (&["env", "hydrate"][..], "DEMO=edit\n"),
    ] {
        let out = piped(f.cmd().current_dir(&root).args(args), input.as_bytes());
        assert_eq!(out.status.code(), Some(81));
        assert_eq!(out.stdout, input.as_bytes());
        assert_eq!(fs::read(&path).unwrap(), before);
        assert!(!root.join(".hack/hack.env.default.local.yaml").exists());
    }
}

#[test]
fn tracking_the_layer_during_approval_stops_the_launch() {
    for group in ["host", "env"] {
        let f = Fixture::new();
        let root = primary(&f).join("apps/site");
        native_provider(&root);
        private(
            &root.join(LOCAL),
            "version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    OTHER: local\n",
        );
        f.script(
            "op",
            r#"cd "$STAGE"
printf x >> calls
git add -- .hack/hack.env.local.yaml
printf fixture-answer"#,
        );
        let out = f
            .cmd()
            .current_dir(&root)
            .env("STAGE", &root)
            .env("HACK_OP_PATH", f.path.join("op"))
            .args([group, "exec", "--", "/bin/sh", "-c", "touch child"])
            .output()
            .unwrap();
        git(&root, &["ls-files", "--error-unmatch", "--", LOCAL]);
        assert_eq!(fs::read(root.join("calls")).unwrap(), b"x");
        assert_eq!(out.status.code(), Some(1));
        assert!(!root.join("child").exists());
        assert!(out.stdout.is_empty());
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(error.contains("No provider request was replayed"));
        assert!(!error.contains("fixture-answer"));
    }
}

fn test_key() -> String {
    let mut key = [0; 32];
    getrandom::fill(&mut key).unwrap();
    URL_SAFE_NO_PAD.encode(key)
}

#[test]
fn protecting_a_named_overlay_rechecks_its_role_under_the_write_lock() {
    for untrack in [false, true] {
        let f = Fixture::new();
        let root = project(&f);
        layer(&root.join(DEFAULT), "environment: default\n", "ordinary");
        let path = root.join(LOCAL);
        layer(&path, "environment: local\n", "shared");
        git(&root, &["add", "--", LOCAL]);
        let before = fs::read(&path).unwrap();
        let key = test_key();
        let call = |args: &[&str]| {
            f.cmd()
                .current_dir(&root)
                .env("HACK_ENV_SECRET_KEY", &key)
                .args(args)
                .output()
                .unwrap()
        };
        let listing = call(&["env", "protect", "--json"]);
        assert!(listing.status.success());
        let report: Value = serde_json::from_slice(&listing.stdout).unwrap();
        let entry = report["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["filePath"] == path.to_str().unwrap())
            .unwrap();
        assert_eq!(entry["environment"], "local");
        assert_eq!(entry["local"], false);
        if untrack {
            f.script(
                "git",
                r#"root="$HOME/primary/apps/site"
if test -f "$root/.hack/.internal/hack.env.local.yaml.lock" && ! test -e "$HOME/changed"; then
  /usr/bin/git -C "$root" rm --cached -q -- .hack/hack.env.local.yaml
  touch "$HOME/changed"
fi
exec /usr/bin/git "$@""#,
            );
        }
        let result = call(&["env", "protect", "--env", "local", "--json", "DEMO"]);
        if untrack {
            assert!(f.path.join("changed").is_file());
            assert_eq!(result.status.code(), Some(1));
            let report: Value = serde_json::from_slice(&result.stdout).unwrap();
            assert_eq!(report["error"]["code"], "E_PATH_CONFLICT");
            assert_eq!(fs::read(&path).unwrap(), before);
        } else {
            assert!(result.status.success());
            assert!(fs::read_to_string(&path).unwrap().contains("secure:"));
            let read = call(&["env", "get", "DEMO", "--env", "local"]);
            assert!(read.status.success());
            assert_eq!(read.stdout, b"shared");
        }
    }
}

#[test]
fn a_repository_key_precedes_the_environment_key_for_edits_too() {
    let f = Fixture::new();
    let root = project(&f);
    let path = root.join(DEFAULT);
    layer(&path, "environment: default\n", "ordinary");
    let before = fs::read(&path).unwrap();
    let primary = f.path.join("primary/.hack.secret.key");
    private(&primary, &test_key());
    private(&f.path.join("primary/.gitignore"), ".hack.secret.key\n");
    let other = test_key();
    private(&f.path.join("other"), &other);
    f.script("hack-cli-compat", "exit 81");
    for (flag, value) in [
        ("--key-env", "HACK_ENV_SECRET_KEY"),
        ("--key-file", "../../../other"),
    ] {
        let out = piped(
            f.cmd()
                .current_dir(&root)
                .env("HACK_ENV_SECRET_KEY", &other)
                .args([
                    "env",
                    "set",
                    "FIELD",
                    "--secret",
                    "--value-stdin",
                    flag,
                    value,
                ]),
            b"fixture",
        );
        assert_eq!(out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&out.stderr).contains("mixed keys"));
        assert_eq!(fs::read(&path).unwrap(), before);
    }
    // The compatibility writer owns adoption of an existing repository key.
    let out = f
        .cmd()
        .current_dir(&root)
        .env("HACK_ENV_SECRET_KEY", other)
        .args(["env", "protect", "DEMO"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(81));
    assert_eq!(fs::read(&path).unwrap(), before);
    assert!(!root.join(".hack.secret.key").exists());

    f.script("hack-cli-compat", "cat; exit 81");
    let out = piped(
        f.cmd()
            .current_dir(&root)
            .args(["env", "hydrate", "--secret"]),
        b"FIELD=fixture\n",
    );
    assert_eq!(out.status.code(), Some(81));
    assert_eq!(out.stdout, b"FIELD=fixture\n");
    assert!(!root.join(LOCAL).exists());
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn no_index_lookup_without_an_ambiguous_layer() {
    let f = Fixture::new();
    let root = project(&f);
    f.script(
        "git",
        r#"case "$*" in *ls-files*) touch "$HOME/unexpected";exit 12;; esac
exec /usr/bin/git "$@""#,
    );
    assert_eq!(
        run(
            &f,
            &root,
            &[
                "host",
                "exec",
                "--",
                "/bin/sh",
                "-c",
                r#"printf %s "$DEMO""#
            ]
        ),
        b"ordinary"
    );
    assert!(!f.path.join("unexpected").exists());
}

#[test]
fn a_primary_key_arriving_under_the_layer_lock_stops_protection() {
    let f = Fixture::new();
    let root = project(&f);
    layer(&root.join(DEFAULT), "environment: default\n", "ordinary");
    let before = fs::read(root.join(DEFAULT)).unwrap();
    private(&f.path.join("waiting"), &test_key());
    f.script("git", r#"dir="$HOME/primary"
if test -f "$dir/apps/site/.hack/.internal/hack.env.default.yaml.lock" && test -f "$HOME/waiting"; then
  mv "$HOME/waiting" "$dir/.hack.secret.key"
fi
exec /usr/bin/git "$@""#);
    f.script("hack-cli-compat", "touch replay; exit 81");
    let out = f
        .cmd()
        .current_dir(&root)
        .env("HACK_ENV_SECRET_KEY", test_key())
        .args(["env", "protect", "--json", "DEMO"])
        .output()
        .unwrap();
    assert!(f.path.join("primary/.hack.secret.key").is_file());
    assert_eq!(out.status.code(), Some(1));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["error"]["code"], "E_PATH_CONFLICT");
    assert_eq!(fs::read(root.join(DEFAULT)).unwrap(), before);
    assert!(!root.join("replay").exists());
}

#[test]
fn upgrade_secrets_check_uses_the_same_primary_key_as_get() {
    let f = Fixture::new();
    let root = project(&f);
    let primary = f.path.join("primary/.hack.secret.key");
    private(&primary, &test_key());
    private(&f.path.join("primary/.gitignore"), ".hack.secret.key\n");
    layer(&root.join(DEFAULT), "environment: default\n", "ordinary");
    let out = piped(
        f.cmd()
            .current_dir(&root)
            .args([
                "env",
                "set",
                "FIELD",
                "--secret",
                "--value-stdin",
                "--key-file",
            ])
            .arg(&primary),
        b"fixture",
    );
    assert!(out.status.success());
    assert_eq!(run(&f, &root, &["env", "get", "FIELD"]), b"fixture");
    assert!(!root.join(".hack.secret.key").exists());

    let home = f.path.join("state");
    fs::create_dir(&home).unwrap();
    let registry = serde_json::json!({"version":1,"projects":[{
        "name":"site","id":"site","repoRoot":root,"projectDir":root.join(".hack"),
        "projectDirName":".hack","createdAt":"2026-01-01T00:00:00Z"
    }]});
    private(&home.join("projects.json"), &registry.to_string());
    // Host probes stay off. Their incomplete state is independent of this finding.
    let out = f
        .cmd()
        .env("HACK_HOME", home)
        .args(["upgrade", "check", "--json"])
        .output()
        .unwrap();
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let findings = report["data"]["projects"][0]["findings"]
        .as_array()
        .unwrap();
    let secrets = findings
        .iter()
        .find(|item| item["id"] == "env-secrets")
        .unwrap();
    assert_eq!(secrets["status"], "ok");
}
