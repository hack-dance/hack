//! Observe a linked Compose definition that runs directly on a Native VM.
use super::*;
use serde_json::json;
use std::os::unix::fs::DirBuilderExt;

/// Both branches are unborn. This test needs neither a commit nor an identity.
pub(super) fn worktree(root: &std::path::Path) -> PathBuf {
    let main = root.join("primary");
    fs::create_dir(&main).unwrap();
    let git = |args: &[&str]| {
        let result = Command::new("git")
            .current_dir(&main)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", root.join("home"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "Git {} failed with {}",
            args[0],
            result.status
        );
    };
    git(&["init", "-q", "--initial-branch=main"]);
    git(&[
        "worktree",
        "add",
        "-q",
        "--orphan",
        "-b",
        "linked",
        "../project",
    ]);
    let dir = main.join(".hack");
    fs::create_dir(&dir).unwrap();
    dir
}

#[test]
#[ignore = "requires an installed Apple Silicon Rust CLI and TypeScript reference"]
fn installed_linked_runtime() {
    let base = Project::create();
    let reference = base.reference().expect("TypeScript CLI path");
    let root = base.root.join("a");
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    for dir in ["home/.hack", "tmp", "observer/.hack"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    let main_dir = worktree(&root);
    let main = root.join("primary");
    let link = root.join("project");
    fs::create_dir(link.join(".hack")).unwrap();
    for file in ["hack.config.json", "docker-compose.yml"] {
        let src = base.root.join("project/.hack").join(file);
        fs::copy(&src, main_dir.join(file)).unwrap();
        fs::copy(&src, link.join(".hack").join(file)).unwrap();
    }
    fs::write(
        main_dir.join("docker-compose.yml"),
        "name: primary\nservices:\n  other: {image: busybox}\n",
    )
    .unwrap();
    fs::write(
        main_dir.join("hack.config.json"),
        r#"{"name":"lab","dev_host":"primary.hack.local"}"#,
    )
    .unwrap();
    let project = Project {
        root,
        hack: base.hack.clone(),
        standard: base.standard,
        use_saved_grant: false,
        #[cfg(direct_authored)]
        frontend: None,
    };
    project.inventory();
    project.register(
        &project.root.join("home/.hack/projects.json"),
        "owner",
        "lab",
    );
    let observer = project.root.join("observer");
    let registry = observer.join(".hack/projects.json");
    let seen = "2026-02-02T00:00:00Z";
    let saved = json!({"version":1,"projects":[{
        "id":"observer","name":"lab","repoRoot":main,"projectDir":main_dir,
        "projectDirName":".hack","createdAt":seen,"devHost":"primary.hack.local",
        "worktrees":[{"path":link,"lastSeenAt":seen,"branch":"linked"}]
    }]})
    .to_string();
    fs::write(&registry, &saved).unwrap();
    let observe = |bin: &std::path::Path, branch: &str, readonly: bool| {
        let mut cmd = project.command_at(
            bin,
            &[
                "projects",
                "--project",
                "lab",
                "--no-daemon",
                "--branch",
                branch,
                "--json",
            ],
        );
        cmd.current_dir(&main)
            .env("HOME", &observer)
            .env("HACK_DAEMON_AUTOSTART_DISABLE", "1");
        if readonly {
            cmd.args(["--observe", "--runtime"]);
        }
        let output = cmd.output().unwrap();
        assert!(
            output.status.success(),
            "{} listing exited {} ({} response bytes, {} diagnostic bytes)",
            if bin == project.hack {
                "Rust"
            } else {
                "reference"
            },
            output.status,
            output.stdout.len(),
            output.stderr.len()
        );
        let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
        let doc = if readonly {
            assert_eq!(doc["ok"], true);
            assert_eq!(fs::read_to_string(&registry).unwrap(), saved);
            &doc["data"]
        } else {
            &doc
        };
        assert_eq!(doc["branch"], "linked");
        let rows = doc["projects"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        rows[0].clone()
    };
    let compare = |state: &str| {
        // Classic branch filters use the slug, unlike authored instances.
        for (branch, readonly) in [("linked", true), ("Linked", true), ("linked", false)] {
            fs::write(&registry, &saved).unwrap();
            let row = observe(&project.hack, branch, readonly);
            fs::write(&registry, &saved).unwrap();
            let expected = observe(&reference, branch, readonly);
            for (key, value) in expected.as_object().unwrap() {
                assert!(
                    row.get(key) == Some(value),
                    "linked {state} {branch} {readonly} differs at {key}"
                );
            }
            assert!(row == expected);
            for key in ["state", "status", "runtime_status"] {
                assert_eq!(row[key], state);
            }
            assert_eq!(row["defined_services"], json!(["app"]));
            let entries = row["native_branch_runtime"].as_array().unwrap();
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0]["checkout"]["root"], json!(link));
            assert_eq!(entries[0]["branch"], "linked");
            assert_eq!(entries[0]["state"], "recorded");
            if state == "running" {
                assert_eq!(row["services"][0]["name"], "app");
            }
        }
    };
    project.run(&["up", "-d", "--branch", "linked", "--json", "--wait"]);
    compare("running");
    project.run(&["down", "--branch", "linked", "--json"]);
    project.quiet();
    compare("stopped");
    for dir in ["home", "observer"] {
        assert!(!project.root.join(dir).join("action").exists());
    }
}
