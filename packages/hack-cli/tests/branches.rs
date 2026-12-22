//! Copy just the Rust binary. Browser targets are captured by a fixture.
mod common;
use common::Fixture;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    process::Output,
};

const FILE: &str = ".hack/hack.branches.json";
const USAGE: &str = ".hack/.internal/branch-usage.json";

fn checkout() -> Fixture {
    let f = Fixture::new();
    fs::create_dir(f.path.join("state")).unwrap();
    fs::write(
        f.path.join(".hack/hack.config.json"),
        r#"{"name":"dashboard","dev_host":"app.hack.local","oauth":{"enabled":true}}"#,
    )
    .unwrap();
    f
}
fn run(f: &Fixture, args: &[&str]) -> Output {
    f.cmd()
        .env("HACK_HOME", f.path.join("state"))
        .args(["--no-interactive", "branch"])
        .args(args)
        .output()
        .unwrap()
}
fn successful(f: &Fixture, args: &[&str]) -> String {
    let out = run(f, args);
    assert!(out.status.success(), "{args:?}: {out:?}");
    assert!(out.stderr.is_empty(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}
fn read(f: &Fixture, file: &str) -> Value {
    serde_json::from_slice(&fs::read(f.path.join(file)).unwrap()).unwrap()
}

fn registration(root: &std::path::Path) -> Value {
    json!({"version":1, "projects":[{
        "id":"stable","name":"dashboard","repoRoot":root,
        "projectDir":root.join(".hack"),"projectDirName":".hack",
        "createdAt":"2026-01-01T00:00:00Z","autostart":{"paused":true}
    }]})
}

#[test]
fn candidate_branch_uses_the_selected_home_and_never_borrows_a_missing_name() {
    let f = checkout();
    let state = f.path.join("state");
    let active = f.path.join("active");
    let other = f.path.join("other");
    fs::create_dir(&active).unwrap();
    fs::create_dir_all(other.join(".hack")).unwrap();
    fs::write(
        other.join(".hack/hack.config.json"),
        r#"{"name":"dashboard"}"#,
    )
    .unwrap();
    fs::write(
        state.join("projects.json"),
        registration(&f.path).to_string(),
    )
    .unwrap();
    let call = |args: &[&str]| {
        f.cmd()
            .env("HACK_HOME", &state)
            .env("HACK_CANDIDATE_DEFAULT", "native")
            .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
            .env("HACK_CANDIDATE_CLI_HOME", &active)
            .env("HACK_CANDIDATE_NATIVE_HOME", active.join("native"))
            .env("HACK_NATIVE_BINARY", f.path.join("not-installed"))
            .arg("branch")
            .args(args)
            .output()
            .unwrap()
    };
    let args = ["add", "feature", "--project", "dashboard"];
    let absent = call(&args);
    assert_eq!(absent.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&absent.stderr).contains("Unknown project"));
    assert!(!f.path.join(FILE).exists());
    fs::write(
        active.join("projects.json"),
        registration(&other).to_string(),
    )
    .unwrap();
    let selected = call(&args);
    assert!(
        selected.status.success() && selected.stderr.is_empty(),
        "{selected:?}"
    );
    assert!(other.join(FILE).is_file());
    assert!(!f.path.join(FILE).exists());
    let local = call(&["add", "local"]);
    assert!(local.status.success());
    assert_eq!(
        String::from_utf8(local.stderr).unwrap(),
        format!(
            "WARN: Project name conflict: \"dashboard\" is already registered at {}\nIncoming project dir: {}\nTip: rename one project (hack.config.json name) to keep names unique.\n",
            other.display(),
            f.path.join(".hack").display()
        )
    );
    assert!(f.path.join(FILE).is_file());
    assert_eq!(read(&f, "state/projects.json"), registration(&f.path));
    assert_eq!(read(&f, "active/projects.json"), registration(&other));
    assert!(!active.join("native").exists());
}

#[test]
fn a_registered_empty_checkout_is_unknown_even_when_cwd_has_a_project() {
    let f = checkout();
    let other = f.path.join("empty");
    fs::create_dir(&other).unwrap();
    fs::write(
        f.path.join("state/projects.json"),
        registration(&other).to_string(),
    )
    .unwrap();
    let out = run(&f, &["add", "topic", "--project", "dashboard"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Unknown project \"dashboard\""));
    assert!(!f.path.join(FILE).exists());
    assert!(!other.join(".hack").exists());
}

#[test]
fn a_real_linked_checkout_keeps_the_primary_owner_and_records_the_git_branch() {
    let f = checkout();
    let primary = f.path.join("primary");
    let linked = f.path.join("linked");
    fs::create_dir_all(primary.join(".hack")).unwrap();
    fs::write(
        primary.join(".hack/hack.config.json"),
        r#"{"name":"dashboard"}"#,
    )
    .unwrap();
    let git = |args: &[&str]| {
        assert!(
            std::process::Command::new("git")
                .env_clear()
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("HOME", &f.path)
                .env("PATH", "/usr/bin:/bin")
                .current_dir(&primary)
                .args([
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=fixture@example.invalid"
                ])
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    };
    git(&["init", "-q"]);
    git(&["add", ".hack/hack.config.json"]);
    git(&["commit", "-qm", "fixture"]);
    git(&["worktree", "add", "-q", "-b", "topic/Linked", "../linked"]);
    let original = registration(&primary);
    fs::write(f.path.join("state/projects.json"), original.to_string()).unwrap();
    for command in [
        vec!["add", "local", "--path", "linked"],
        vec!["list", "--path", "linked"],
    ] {
        successful(&f, &command);
        let mut registry = read(&f, "state/projects.json");
        let row = registry["projects"][0].as_object_mut().unwrap();
        let copies = row.remove("worktrees").unwrap();
        assert_eq!(copies.as_array().unwrap().len(), 1);
        assert_eq!(copies[0]["path"], json!(linked));
        assert_eq!(copies[0]["branch"], "topic/Linked");
        assert!(copies[0]["lastSeenAt"].is_string());
        assert_eq!(registry, original);
    }
    assert!(linked.join(FILE).is_file());
    assert!(!primary.join(FILE).exists());

    git(&["worktree", "add", "-q", "--detach", "../detached"]);
    successful(&f, &["list", "--path", "detached"]);
    let mut registry = read(&f, "state/projects.json");
    let copies = registry["projects"][0]
        .as_object_mut()
        .unwrap()
        .remove("worktrees")
        .unwrap();
    assert_eq!(copies.as_array().unwrap().len(), 2);
    assert_eq!(copies[0]["path"], json!(f.path.join("detached")));
    assert_eq!(copies[0].get("branch"), Some(&Value::Null));
    assert_eq!(copies[1]["branch"], "topic/Linked");
    assert_eq!(registry, original);
    let saved = read(&f, "state/projects.json");
    f.script(
        "git",
        r#"
case " $* " in
    *' branch --show-current '*) echo blocked >> "$HOME/blocked"; exit 31;;
esac
PATH=/usr/bin:/bin exec git "$@"
"#,
    );
    successful(&f, &["list", "--path", "linked"]);
    assert!(f.path.join("blocked").is_file());
    assert_eq!(read(&f, "state/projects.json"), saved);
}

#[test]
fn update_preserves_creation_and_keeps_usage_in_the_checkout() {
    let f = checkout();
    assert!(successful(&f, &["list"]).contains("No branches registered"));
    assert_eq!(
        successful(&f, &["add", "Feat/one_1"]),
        "Added branch \"feat-one-1\"\n"
    );
    let created = read(&f, FILE)["branches"][0]["created_at"].clone();
    let usage = f.path.join(USAGE);
    assert_eq!(
        usage.metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );
    let first = read(&f, USAGE);
    assert_eq!(first["branches"]["feat-one-1"]["last_used_at"], created);
    assert_eq!(
        successful(&f, &["add", "feat one-1", "--note", " reason "]),
        "Updated branch \"feat-one-1\"\n"
    );
    successful(&f, &["add", "feat one-1", "--note", " "]);
    successful(&f, &["add", "Other"]);
    let registry = read(&f, FILE);
    assert_eq!(
        registry["branches"][0],
        json!({"name":"feat one-1","slug":"feat-one-1","created_at":created,"note":"reason"})
    );
    let tracked = fs::read(f.path.join(FILE)).unwrap();
    let list = successful(&f, &["list"]);
    assert!(list.contains("Last used") && list.contains("reason"));
    assert_eq!(fs::read(f.path.join(FILE)).unwrap(), tracked);
    assert_eq!(
        successful(&f, &["remove", "FEAT/ONE-1"]),
        "Removed branch \"feat-one-1\".\n"
    );
    assert_eq!(read(&f, FILE)["branches"][0]["name"], "Other");
    let local = read(&f, USAGE);
    assert!(local["branches"].get("feat-one-1").is_none());
    assert!(local["branches"]["other"]["last_used_at"].is_string());
    let out = run(&f, &["remove", "unknown"]);
    assert!(out.status.success() && out.stdout.is_empty());
    assert_eq!(out.stderr, b"WARN: No branch matched \"unknown\".\n");
}

#[test]
fn legacy_timestamp_remains_a_fallback_and_unknown_data_is_never_dropped() {
    let f = checkout();
    let path = f.path.join(FILE);
    let mut doc =
        json!({"version":1,"branches":[{"name":"First","slug":"first","last_used_at":"earlier"}]});
    fs::write(&path, doc.to_string()).unwrap();
    assert!(successful(&f, &["list"]).contains("earlier"));
    successful(&f, &["add", "first"]);
    assert!(!successful(&f, &["list"]).contains("earlier"));
    assert_eq!(read(&f, FILE)["branches"][0]["last_used_at"], "earlier");
    doc["branches"][0]["next"] = json!(true);
    fs::write(&path, doc.to_string()).unwrap();
    let out = run(&f, &["add", "other"]);
    assert!(!out.status.success());
    assert_eq!(read(&f, FILE), doc);
    fs::remove_file(&path).unwrap();
    let outside = f.path.join("external");
    fs::write(&outside, r#"{"version":1,"branches":[]}"#).unwrap();
    symlink(&outside, &path).unwrap();
    assert!(!run(&f, &["add", "other"]).status.success());
    assert!(path.is_symlink());
    assert_eq!(
        fs::read_to_string(outside).unwrap(),
        r#"{"version":1,"branches":[]}"#
    );
}

#[test]
fn branch_open_uses_the_selected_host_and_never_changes_the_registry() {
    let f = checkout();
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    f.script(opener, "printf '%s\\n' \"$1\" >> \"$HOME/opened\"");
    let alias = "https://feature-x.app.hack.gy";
    let dev = "https://feature-x.app.hack.local";
    assert_eq!(
        successful(&f, &["open", "feature/x"]),
        format!("Opening {alias}\n")
    );
    assert_eq!(
        successful(&f, &["open", "feature/x", "--prefer", "dev"]),
        format!("Opening {dev}\n")
    );
    let out = run(&f, &["open", "feature/x", "--prefer", "no"]);
    assert!(!out.status.success());
    assert_eq!(
        fs::read_to_string(f.path.join("opened")).unwrap(),
        format!("{alias}\n{dev}\n")
    );
    for name in [FILE, USAGE] {
        assert!(!f.path.join(name).exists());
    }
}

#[test]
fn native_input_refusal_precedes_registration() {
    let f = checkout();
    fs::write(
        f.path.join(".hack/hack.config.json"),
        r#"{"schema_version":1,"name":"dashboard"}"#,
    )
    .unwrap();
    let out = run(&f, &["add", "topic"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("E_NATIVE_PROJECT_UNSUPPORTED"));
    assert!(!f.path.join("state/projects.json").exists());
    assert!(!f.path.join(FILE).exists());
}
