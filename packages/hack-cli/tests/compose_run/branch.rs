//! One-off commands prepare the branch's public identity before Docker.
use super::{
    CONFIG, Fixture, args, calls,
    checkout::{self, git},
    cmd, setup,
};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::PathBuf,
};

const ROUTES: &str = r#"name: shop
services:
  api:
    image: scratch
    labels:
      caddy: https://api.shop.hack.local, shop.hack, elsewhere.test, shop.hack, shop.hack.gy, api.shop.hack:8080
      caddy.reverse_proxy: "{{upstreams 3000}}"
      caddy.tls: internal
      caddy_1: admin.shop.hack
  worker:
    image: scratch
    environment: [HACK_BRANCH, HACK_SERVICE_NAME=job]
    labels:
      - caddy_2=http://jobs.shop.hack.local
      - caddy_2.reverse_proxy={{upstreams 8500}}
"#;

fn routed() -> Fixture {
    let f = setup();
    let dir = f.path.join(".hack");
    fs::write(dir.join("docker-compose.yml"), ROUTES).unwrap();
    fs::write(
        dir.join("hack.config.json"),
        CONFIG.replace("\"name\":", r#""oauth":{"enabled":true},"name":"#),
    )
    .unwrap();
    f
}

#[test]
fn explicit_branch_writes_ordered_labels_and_metadata_with_the_saved_base_and_env() {
    let f = routed();
    let dir = f.path.join(".hack");
    let internal = dir.join(".internal");
    fs::create_dir(&internal).unwrap();
    let saved = internal.join("runtime-state.json");
    let row = json!({"composeProject":"prior--feature-copy","launchBranch":"feature-copy","launchComposeBase":"prior","envName":"qa","updatedAt":"2026-01-01T00:00:00Z"});
    let state = json!({"entries":[row]}).to_string();
    fs::write(&saved, &state).unwrap();
    let registry = dir.join("hack.branches.json");
    fs::write(&registry, "tracked fixture").unwrap();
    let usage = internal.join("branch-usage.json");
    fs::write(&usage,r#"{"version":1,"branches":{"feature-copy":{"name":"Feature/Copy","last_used_at":"before"}}}"#).unwrap();
    fs::set_permissions(&usage, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(dir.join("hack.env.qa.yaml"),"version: 1\nenvironment: qa\nsecretsprovider: project_key\nvalues:\n  api:\n    MODE_NAME: qa-selection\n").unwrap();
    let branch = dir.join(".branch");
    let labels = branch.join("compose.feature-copy.override.yml");
    let runtime = branch.join("compose.feature-copy.runtime.override.yml");
    let env = internal.join("compose.env.override.yml");
    let mut original = None;
    for _ in 0..2 {
        let out = cmd(&f, "23")
            .env("RUN_BRANCH", "feature-copy")
            .env("RUN_BASE", "prior")
            .args(["--branch", " Feature/Copy ", "api", "tool"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(23), "{out:?}");
        assert_eq!(out.stdout, b"ran\0");
        assert_eq!(out.stderr, b"child stderr\n");
        assert_eq!(fs::read_to_string(&saved).unwrap(), state);
        assert_eq!(fs::read_to_string(&registry).unwrap(), "tracked fixture");
        let used: Value = serde_json::from_slice(&fs::read(&usage).unwrap()).unwrap();
        assert_eq!(used["branches"]["feature-copy"]["name"], "Feature/Copy");
        assert_ne!(used["branches"]["feature-copy"]["last_used_at"], "before");
        let argv = args(&f);
        assert_eq!(&argv[..3], ["compose", "-p", "prior--feature-copy"]);
        let files = argv
            .windows(2)
            .filter(|w| w[0] == "-f")
            .map(|w| PathBuf::from(&w[1]))
            .collect::<Vec<_>>();
        assert_eq!(
            files,
            [
                dir.join("docker-compose.yml"),
                labels.clone(),
                runtime.clone(),
                env.clone()
            ]
        );
        assert_eq!(branch.metadata().unwrap().mode() & 0o777, 0o700);
        let ids = [&labels, &runtime, &env].map(|file| {
            let m = file.metadata().unwrap();
            assert_eq!(m.mode() & 0o777, 0o600);
            m.ino()
        });
        assert_eq!(*original.get_or_insert(ids), ids);
        assert!(!internal.join("compose.runtime.override.yml").exists());
        assert!(!fs::read_to_string(&env).unwrap().contains("qa-selection"));
    }
    assert_eq!(
        fs::read_to_string(labels).unwrap(),
        r#"services:
  api:
    labels:
      caddy: "https://api.feature-copy.shop.hack.local, feature-copy.shop.hack, feature-copy.shop.hack.gy, api.feature-copy.shop.hack:8080"
      caddy.reverse_proxy: "{{upstreams 3000}}"
      caddy.tls: internal
      caddy_1: admin.feature-copy.shop.hack
  worker:
    labels:
      caddy_2: http://jobs.feature-copy.shop.hack.local
      caddy_2.reverse_proxy: "{{upstreams 8500}}"
"#
    );
    let doc: serde_yaml_ng::Value = serde_yaml_ng::from_slice(&fs::read(runtime).unwrap()).unwrap();
    let services = &doc["services"];
    let api = &services["api"]["environment"];
    assert_eq!(api["HACK_BRANCH"], "feature-copy");
    assert_eq!(api["HACK_DEV_HOST"], "feature-copy.shop.hack.local");
    assert_eq!(api["HACK_ALIAS_HOST"], "feature-copy.shop.hack.gy");
    let metadata: Value =
        serde_json::from_str(api["HACK_RUNTIME_METADATA"].as_str().unwrap()).unwrap();
    assert_eq!(metadata["branch"], "feature-copy");
    assert_eq!(metadata["composeProject"], "prior--feature-copy");
    assert_eq!(
        metadata["services"],
        json!({"api":{"urls":["https://api.feature-copy.shop.hack.local","https://feature-copy.shop.hack","https://feature-copy.shop.hack.gy"]}})
    );
    let worker = &services["worker"]["environment"];
    assert!(worker.get("HACK_BRANCH").is_none() && worker.get("HACK_SERVICE_NAME").is_none());
    assert_eq!(worker["HACK_SERVICE_URLS"], "[]");
    calls(&f, "ps\nrun\nps\nrun\n");
}

#[test]
fn numeric_branches_keep_text_identity_and_qualified_site_urls() {
    let f = setup();
    let dir = f.path.join(".hack");
    fs::write(
        dir.join("docker-compose.yml"),
        r#"name: shop
services:
  api:
    image: scratch
    labels:
      caddy: shop.hack
      caddy.header: "X-Example:"
"#,
    )
    .unwrap();
    let out = cmd(&f, "0")
        .env("RUN_BRANCH", "213")
        .args(["--branch", "213", "api"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let branch = dir.join(".branch");
    let labels = fs::read_to_string(branch.join("compose.213.override.yml")).unwrap();
    assert!(labels.contains("caddy: 213.shop.hack\n"));
    assert!(labels.contains("caddy.header: \"X-Example:\"\n"));
    let runtime = fs::read(branch.join("compose.213.runtime.override.yml")).unwrap();
    let doc: serde_yaml_ng::Value = serde_yaml_ng::from_slice(&runtime).unwrap();
    let env = &doc["services"]["api"]["environment"];
    assert_eq!(env["HACK_BRANCH"].as_str(), Some("213"));
    assert_eq!(env["HACK_SERVICE_URL"], "https://213.shop.hack");
    calls(&f, "ps\nrun\n");
}

#[test]
fn an_unrouted_branch_omits_an_old_label_file_and_never_edits_the_base() {
    let f = setup();
    let dir = f.path.join(".hack");
    let branch = dir.join(".branch");
    fs::create_dir(&branch).unwrap();
    let labels = branch.join("compose.test.override.yml");
    fs::write(&labels, "stale").unwrap();
    let out = cmd(&f, "0")
        .env("RUN_BRANCH", "test")
        .args(["--branch", "test", "api"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(fs::read_to_string(labels).unwrap(), "stale");
    assert!(
        !args(&f)
            .iter()
            .any(|s| s.ends_with("compose.test.override.yml"))
    );
    assert!(!dir.join(".internal/compose.runtime.override.yml").exists());
    calls(&f, "ps\nrun\n");
}

#[test]
fn invalid_branch_routes_and_redirected_files_stop_before_the_usage_attempt() {
    for reason in ["missing", "foreign", "numbered", "redirected", "link"] {
        let f = routed();
        let dir = f.path.join(".hack");
        let branch = dir.join(".branch");
        let other = f.path.join("unrelated");
        fs::create_dir(&other).unwrap();
        match reason {
            "missing" => fs::write(
                dir.join("hack.config.json"),
                r#"{"internal":{"dns":false,"tls":false}}"#,
            )
            .unwrap(),
            "foreign" => fs::write(
                dir.join("docker-compose.yml"),
                ROUTES.replace("shop.hack", "outside.test"),
            )
            .unwrap(),
            "numbered" => fs::write(
                dir.join("docker-compose.yml"),
                ROUTES.replace("admin.shop.hack", "admin.example.test"),
            )
            .unwrap(),
            "redirected" => symlink(&other, &branch).unwrap(),
            _ => {
                fs::create_dir(&branch).unwrap();
                symlink(
                    other.join("file"),
                    branch.join("compose.test.runtime.override.yml"),
                )
                .unwrap();
            }
        }
        let out = cmd(&f, "0")
            .args(["--branch", "test", "api"])
            .output()
            .unwrap();
        assert!(out.stdout.is_empty());
        if reason == "missing" {
            assert_eq!(out.status.code(), Some(1));
            assert_eq!(
                String::from_utf8(out.stderr).unwrap(),
                format!(
                    "ERROR: Missing dev_host in {} (or hack.toml). Run: hack init\n",
                    dir.join("hack.config.json").display()
                )
            );
        } else {
            assert_eq!(out.status.code(), Some(42), "{reason} {out:?}");
            assert!(out.stderr.is_empty());
        }
        assert!(!dir.join(".internal").exists() && !f.path.join("calls").exists());
        assert_eq!(fs::read_dir(&other).unwrap().count(), 0);
    }
}

#[test]
fn a_rewritten_branch_file_after_the_probe_never_runs_or_replays() {
    for mode in ["labels", "branch-meta"] {
        let f = routed();
        let out = cmd(&f, mode)
            .env("RUN_BRANCH", "test")
            .args(["--branch", "test", "api"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("E_COMPOSE_FAILED"));
        calls(&f, "ps\n");
    }
}

pub(super) fn linked(f: &Fixture) -> PathBuf {
    checkout::init_with_exclude(&f.path, "# fixture\n", 0o644);
    add_checkout(f)
}

fn add_checkout(f: &Fixture) -> PathBuf {
    git(
        &f.path,
        &["add", ".hack/hack.config.json", ".hack/docker-compose.yml"],
    );
    git(&f.path, &["commit", "-qm", "fixture"]);
    git(
        &f.path,
        &["worktree", "add", "-q", "-b", "feature/copy", "linked"],
    );
    let root = f.path.join("linked");
    fs::copy(f.path.join("result"), root.join("result")).unwrap();
    root
}

#[test]
fn empty_git_template_uses_the_common_directory_and_the_callers_umask() {
    use std::os::unix::process::CommandExt;

    let f = routed();
    git(&f.path, &["init", "-q", "-b", "main", "--template="]);
    let root = add_checkout(&f);
    let info = f.path.join(".git/info");
    assert!(!info.exists());
    let mut run = cmd(&f, "0");
    // SAFETY: umask is async-signal-safe and applies only to the child.
    unsafe {
        run.pre_exec(|| {
            libc::umask(0o077);
            Ok(())
        });
    }
    let out = run
        .current_dir(&root)
        .env("HOME", &root)
        .env("RUN_BRANCH", "feature-copy")
        .arg("api")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(info.metadata().unwrap().mode() & 0o777, 0o700);
    assert_eq!(
        info.join("exclude").metadata().unwrap().mode() & 0o777,
        0o600
    );
    git(&root, &["check-ignore", "-q", ".hack/.branch/test"]);
    assert!(!f.path.join(".hack/.internal").exists());
    assert!(!root.join("transfers").exists());
    assert_eq!(fs::read_to_string(root.join("calls")).unwrap(), "ps\nrun\n");
}

#[test]
fn git_hook_run_writes_only_the_selected_checkouts_exclusions() {
    // The standard binary also inventories the existing engine before
    // choosing Compose. Never treat these calls as a service launch.
    let inventory = r#"
case "$1 $2" in
  "info --format") echo fixture-daemon; exit ;;
  "volume ls"|"ps --all") exit 0 ;;
  "compose version") echo 2.34.4; exit ;;
esac
"#;
    for (in_linked, mode) in [(false, "0"), (true, "0"), (true, "branch-meta")] {
        let f = setup();
        let copy = linked(&f);
        let other = f.path.join("other");
        fs::create_dir(&other).unwrap();
        let unrelated = checkout::init_with_exclude(&other, "# unrelated\n", 0o644);
        f.script("docker", &format!("{inventory}{}", super::DOCKER));
        let mut run = cmd(&f, mode);
        let root = if in_linked {
            run.env("GIT_DIR", f.path.join(".git"))
                .env("GIT_WORK_TREE", &f.path)
                .env("RUN_BRANCH", "feature-copy");
            &copy
        } else {
            run.env("GIT_COMMON_DIR", other.join(".git"));
            &f.path
        };
        let out = run
            .current_dir(root)
            .env("HOME", root)
            .arg("api")
            .output()
            .unwrap();
        let expected = if mode == "0" {
            assert!(out.status.success(), "{out:?}");
            "ps\nrun\n"
        } else {
            assert_eq!(out.status.code(), Some(1), "{out:?}");
            assert!(String::from_utf8_lossy(&out.stderr).contains("E_COMPOSE_FAILED"));
            "ps\n"
        };
        assert_eq!(fs::read_to_string(root.join("calls")).unwrap(), expected);
        assert!(!root.join("transfers").exists());
        assert_eq!(fs::read_to_string(unrelated).unwrap(), "# unrelated\n");
        let block = fs::read_to_string(f.path.join(".git/info/exclude")).unwrap();
        assert_eq!(block.matches("/.hack/.branch/\n").count(), 1);
        let unused = if in_linked { &f.path } else { &copy };
        assert!(!unused.join(".hack/.internal").exists());
    }
}

#[test]
fn implicit_selection_updates_the_common_exclude_and_only_the_linked_checkout() {
    let f = routed();
    let root = linked(&f);
    let exclude = f.path.join(".git/info/exclude");
    fs::write(&exclude, "# local\n").unwrap();
    fs::set_permissions(&exclude, fs::Permissions::from_mode(0o640)).unwrap();
    let group = exclude.metadata().unwrap().gid();
    let out = cmd(&f, "0")
        .current_dir(&root)
        .env("HOME", &root)
        .env("RUN_BRANCH", "feature-copy")
        .arg("api")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"ran\0");
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        "Linked worktree detected → using branch instance \"feature-copy\" (override with --branch <name>, disable with worktree.auto_branch=false)\nchild stderr\n"
    );
    assert_eq!(fs::read_to_string(root.join("calls")).unwrap(), "ps\nrun\n");
    assert!(!root.join("transfers").exists());
    assert!(
        root.join(".hack/.branch/compose.feature-copy.override.yml")
            .is_file()
    );
    assert!(root.join(".hack/.internal/branch-usage.json").is_file());
    assert!(!f.path.join(".hack/.branch").exists() && !f.path.join(".hack/.internal").exists());
    let metadata = exclude.metadata().unwrap();
    assert_eq!(metadata.mode() & 0o7777, 0o640);
    assert_eq!(metadata.gid(), group);
    let block = fs::read_to_string(exclude).unwrap();
    assert!(block.starts_with("# local\n\n# managed by hack"));
    assert_eq!(block.matches("/.hack/.branch/\n").count(), 1);
}

#[test]
fn a_group_writable_git_exclude_is_handed_off_before_any_edit() {
    assert_exclude_handoff(0o664, false);
}

#[test]
fn an_executable_git_exclude_is_handed_off_before_any_edit() {
    assert_exclude_handoff(0o755, false);
    assert_exclude_handoff(0o755, true);
}

fn assert_exclude_handoff(mode: u32, hook: bool) {
    let f = routed();
    let root = linked(&f);
    let exclude = f.path.join(".git/info/exclude");
    let before = fs::read(&exclude).unwrap();
    fs::set_permissions(&exclude, fs::Permissions::from_mode(mode)).unwrap();
    let other = f.path.join("other");
    fs::create_dir(&other).unwrap();
    let foreign = checkout::init_with_exclude(&other, "# unrelated\n", 0o644);
    let mut run = cmd(&f, "0");
    if hook {
        run.env("GIT_COMMON_DIR", other.join(".git"));
    }
    let out = run
        .current_dir(&root)
        .env("HOME", &root)
        .arg("api")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(42), "{out:?}");
    assert_eq!(
        fs::read_to_string(root.join("transfers")).unwrap(),
        "transfer\n"
    );
    assert_eq!(fs::read(&exclude).unwrap(), before);
    assert_eq!(exclude.metadata().unwrap().mode() & 0o7777, mode);
    assert_eq!(fs::read_to_string(foreign).unwrap(), "# unrelated\n");
    assert!(!root.join("calls").exists());
    assert!(!root.join(".hack/.branch").exists() && !root.join(".hack/.internal").exists());
}

#[test]
fn a_branch_change_while_checking_dependencies_stops_before_launch() {
    let f = routed();
    let root = linked(&f);
    let out = cmd(&f, "switch")
        .current_dir(&root)
        .env("HOME", &root)
        .env("RUN_BRANCH", "feature-copy")
        .arg("api")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(out.stdout.is_empty());
    let err = String::from_utf8(out.stderr).unwrap();
    assert_eq!(err.matches("Linked worktree detected").count(), 1);
    assert!(err.contains("E_COMPOSE_FAILED"));
    assert_eq!(fs::read_to_string(root.join("calls")).unwrap(), "ps\n");
    assert!(!root.join("transfers").exists());
    assert!(
        !root
            .join(".hack/.branch/compose.another-copy.runtime.override.yml")
            .exists()
    );
}

#[test]
fn malformed_inherited_host_mappings_defer_before_notice_or_usage() {
    let f = routed();
    let root = linked(&f);
    let internal = f.path.join(".hack/.internal");
    fs::create_dir(&internal).unwrap();
    fs::write(internal.join("extra-hosts.json"), "{").unwrap();
    let exclude = f.path.join(".git/info/exclude");
    let before = fs::read(&exclude).unwrap();
    let out = cmd(&f, "0")
        .current_dir(&root)
        .env("HOME", &root)
        .arg("api")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(42), "{out:?}");
    assert!(out.stdout.is_empty() && out.stderr.is_empty());
    assert_eq!(fs::read(exclude).unwrap(), before);
    assert!(!root.join(".hack/.branch").exists() && !root.join(".hack/.internal").exists());
    assert!(!root.join("calls").exists());
}
