use super::{Fixture, cmd, override_store, ran, repository::git, setup};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
};

const FILE: &str = ".hack/.internal/branch-usage.json";
const STORED: &str = r#"{"version":1,"branches":{"z":{"last_used_at":"old"},"feature-copy":{"last_used_at":"before","name":"Feature/Copy"},"10":{"last_used_at":"ten"},"2":{"last_used_at":"two"}}}"#;

fn private(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

fn usage(root: &Path, slug: &str) -> Value {
    let path = root.join(FILE);
    assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    let bytes = fs::read(path).unwrap();
    assert!(bytes.ends_with(b"\n"));
    let doc: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(doc["version"], 1);
    let stamp = doc["branches"][slug]["last_used_at"].as_str().unwrap();
    assert_eq!(stamp.len(), 24);
    assert!(stamp.ends_with('Z'));
    time::OffsetDateTime::parse(stamp, &time::format_description::well_known::Rfc3339).unwrap();
    doc["branches"].clone()
}

fn args(root: &Path) -> Vec<String> {
    fs::read_to_string(root.join("args"))
        .unwrap()
        .split_terminator('\0')
        .map(str::to_owned)
        .collect()
}

#[test]
fn exec_preserves_original_names_and_updates_only_local_usage_on_a_failed_child() {
    let f = setup();
    let file = f.path.join(FILE);
    private(&file, STORED);
    let registry = f.path.join(".hack/hack.branches.json");
    fs::write(&registry, b"tracked fixture").unwrap();
    let out = cmd(&f, "23")
        .args(["--branch", "feature_copy", "api", "tool"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(23), "{out:?}");
    assert_eq!(out.stdout, b"child\0");
    assert_eq!(out.stderr, b"notice\n");
    assert_eq!(fs::read(registry).unwrap(), b"tracked fixture");
    let saved = usage(&f.path, "feature-copy");
    assert_eq!(saved["feature-copy"]["name"], "Feature/Copy");
    assert_eq!(saved["z"]["last_used_at"], "old");
    let text = fs::read_to_string(file).unwrap();
    assert!(text.find("\"2\"") < text.find("\"10\""));
    assert!(text.find("\"10\"") < text.find("\"feature-copy\""));
    assert!(text.find("\"feature-copy\"") < text.find("\"z\""));
    assert_eq!(&args(&f.path)[..3], ["compose", "-p", "shop--feature-copy"]);
    ran(&f, "exec\n");
}

#[test]
fn generated_files_follow_branch_then_internal_then_runtime_order() {
    let f = setup();
    let dir = f.path.join(".hack");
    let branch = dir.join(".branch");
    fs::create_dir(&branch).unwrap();
    let store = override_store(&f);
    let stored = store.join("feature-copy.yml");
    let legacy = dir.join(".internal/compose.override.yml");
    let overrides = branch.join("compose.feature-copy.override.yml");
    let runtime = branch.join("compose.feature-copy.runtime.override.yml");
    for path in [&legacy, &stored, &overrides, &runtime] {
        fs::write(path, "services:\n  api: {}\n").unwrap();
    }
    for path in [
        store.join("@base.yml"),
        dir.join(".internal/compose.runtime.override.yml"),
    ] {
        fs::write(path, "services:\n  removed: {}\n").unwrap();
    }
    for internal in [&stored, &legacy] {
        let out = cmd(&f, "0")
            .args(["--branch", "Feature/Copy", "api", "tool"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let files: Vec<_> = args(&f.path)
            .windows(2)
            .filter(|parts| parts[0] == "-f")
            .map(|pair| PathBuf::from(&pair[1]))
            .collect();
        assert_eq!(
            files,
            [
                dir.join("docker-compose.yml"),
                overrides.clone(),
                internal.clone(),
                runtime.clone()
            ]
        );
        fs::remove_file(internal).unwrap();
    }
    ran(&f, "exec\nexec\n");
}

#[test]
fn overlay_mismatch_names_the_original_option_but_records_only_the_slug() {
    let f = setup();
    let record = json!({"composeProject":"shop--feature-copy","launchBranch":"feature-copy","launchComposeBase":"shop","envName":"staging","updatedAt":"2026-01-01T00:00:00Z"});
    fs::write(
        f.path.join(".hack/.internal/runtime-state.json"),
        json!({"entries":[record]}).to_string(),
    )
    .unwrap();
    let out = cmd(&f, "0")
        .args(["--env", "base", "--branch", "Feature/Copy", "api", "tool"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("hack restart --branch Feature/Copy --env base")
    );
    assert!(out.stdout.is_empty());
    let saved = usage(&f.path, "feature-copy");
    assert!(saved["feature-copy"].get("name").is_none());
    assert!(!f.path.join("calls").exists() && !f.path.join("transfers").exists());
}

#[test]
fn unsafe_records_or_stale_overrides_transfer_without_an_early_usage_write() {
    let f = setup();
    let path = f.path.join(FILE);
    let other = f.path.join("other");
    private(&other, STORED);
    let invoke = || {
        let out = cmd(&f, "0")
            .args(["--branch", "Feature/Copy", "api", "tool"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(42), "{out:?}");
        assert!(out.stdout.is_empty() && out.stderr.is_empty());
        assert!(!f.path.join("calls").exists());
        assert_eq!(fs::read_to_string(&other).unwrap(), STORED);
    };
    symlink(&other, &path).unwrap();
    invoke();
    fs::remove_file(&path).unwrap();
    fs::hard_link(&other, &path).unwrap();
    invoke();
    fs::remove_file(&path).unwrap();
    for text in [
        "{",
        r#"{"version":2,"branches":{}}"#,
        r#"{"version":1,"branches":[]}"#,
    ] {
        private(&path, text);
        invoke();
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }
    private(&path, STORED);
    let branch = f.path.join(".hack/.branch");
    fs::create_dir(&branch).unwrap();
    fs::write(
        branch.join("compose.feature-copy.override.yml"),
        "services:\n  stale: {}\n",
    )
    .unwrap();
    invoke();
    assert_eq!(fs::read_to_string(&path).unwrap(), STORED);
}

fn linked(f: &Fixture) -> PathBuf {
    git(&f.path, &["init", "-q", "-b", "main"]);
    git(
        &f.path,
        &["add", ".hack/hack.config.json", ".hack/docker-compose.yml"],
    );
    git(&f.path, &["commit", "-qm", "fixture"]);
    git(
        &f.path,
        &["worktree", "add", "-q", "-b", "feature/copy", "linked"],
    );
    f.path.join("linked")
}

#[test]
fn implicit_worktree_uses_a_local_stamp_and_one_notice_on_stderr() {
    let f = setup();
    let root = linked(&f);
    let out = cmd(&f, "0")
        .current_dir(&root)
        .env("HOME", &root)
        .args(["api", "tool"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"child\0");
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        "Linked worktree detected → using branch instance \"feature-copy\" (override with --branch <name>, disable with worktree.auto_branch=false)\nnotice\n"
    );
    assert_eq!(&args(&root)[..3], ["compose", "-p", "shop--feature-copy"]);
    assert_eq!(fs::read_to_string(root.join("calls")).unwrap(), "exec\n");
    assert_eq!(
        root.join(".hack/.internal")
            .metadata()
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert!(
        usage(&root, "feature-copy")["feature-copy"]
            .get("name")
            .is_none()
    );
    assert!(!f.path.join(FILE).exists() && !root.join("transfers").exists());
}

#[test]
fn deferred_worktree_exec_does_not_print_a_notice_or_create_local_state() {
    let f = setup();
    let root = linked(&f);
    let out = cmd(&f, "0")
        .current_dir(&root)
        .env("HOME", &root)
        .args(["unknown", "tool"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(42), "{out:?}");
    assert!(out.stdout.is_empty() && out.stderr.is_empty());
    assert_eq!(
        fs::read_to_string(root.join("transfers")).unwrap(),
        "transfer\n"
    );
    assert!(!root.join(".hack/.internal").exists());
    assert!(!f.path.join(FILE).exists());
}

#[test]
fn an_explicit_name_with_spaces_is_kept_in_the_env_mismatch_hint() {
    let f = setup();
    let record = json!({"composeProject":"shop--my-copy","launchBranch":"my-copy","launchComposeBase":"shop","envName":null,"updatedAt":"2026-01-01T00:00:00Z"});
    fs::write(
        f.path.join(".hack/.internal/runtime-state.json"),
        json!({"entries":[record]}).to_string(),
    )
    .unwrap();
    let out = cmd(&f, "0")
        .args(["--branch", "My Copy", "--env", "qa", "api", "tool"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("hack restart --branch My Copy --env qa")
    );
    assert_eq!(usage(&f.path, "my-copy").as_object().unwrap().len(), 1);
    assert!(!f.path.join("calls").exists() && !f.path.join("transfers").exists());
}
