//! Differential checks before a first start. Keep both clients off Docker
//! and require Native state to stay absent, including after failed commands.
use super::{Project, Value, env, fs};
use std::{os::unix::fs::PermissionsExt, path::Path};

const CASES: &[&[&str]] = &[
    &["ps", "--json"],
    &["exec-sessions", "--json"],
    &["exec-sessions"],
    &["files", "ls", "app", "/", "--json"],
    &["files", "cat", "$bad", "/foo", "--json"],
    &["use", "--no-interactive"],
    &["data", "cleanup", "--json"],
    &["data", "export", "--json"],
    &["data", "import", "absent", "--json"],
    &["exec", "app", "--", "/bin/true"],
    &["run", "app", "--", "/bin/true"],
    &["logs", "app", "--no-follow", "--tail", "5"],
    &["logs", "app", "--no-follow", "--tail", "5", "--json"],
    &["logs", "--no-follow", "--tail", "5", "--json"],
    &["logs", "app", "--tail", "5"],
    &["open", "--json"],
    &["logs", "app", "--tail", "5", "--json"],
    &["logs", "app", "--follow", "--tail", "5", "--json"],
    &["logs", "--follow", "--tail", "5", "--json"],
    &["logs", "app", "--follow", "--tail", "5"],
    &["run", "--profile", "dev", "app", "--", "/bin/true"],
    &["run", "--env", "qa", "app", "--", "/bin/true"],
    &["exec", "--workdir", "local", "app", "--", "/bin/true"],
    &["exec", "--env", "qa", "app", "--", "/bin/true"],
    &["run", "--workdir", "local", "app", "--", "/bin/true"],
    &[
        "run",
        "--env",
        "dev",
        "--profile",
        "web",
        "app",
        "--",
        "/bin/true",
    ],
    &[
        "exec",
        "--env",
        "dev",
        "--profile",
        "web",
        "app",
        "--",
        "/bin/true",
    ],
    &["logs", "app", "--no-follow", "--tail", "0", "--json"],
    &["logs", "app", "--no-follow", "--tail", "1001", "--json"],
    &["logs", "x:y", "--no-follow", "--tail", "1", "--json"],
    &["logs", "app", "--follow", "--tail", "0", "--json"],
    &[
        "logs",
        "app",
        "--since",
        "5m",
        "--timestamps",
        "--follow",
        "--tail",
        "1",
        "--json",
    ],
    &["ps", "--wide", "--json"],
    &["ps", "--profile", "dev", "--json"],
    &["run", "--branch", "test", "app", "--", "/bin/true"],
    &["exec", "--branch", "test", "app", "--", "/bin/true"],
    &[
        "logs",
        "--branch",
        "test",
        "app",
        "--no-follow",
        "--tail",
        "5",
        "--json",
    ],
    &["open", "--branch", "test", "--json"],
    &["status", "--json"],
    &["exec", "x:y", "--", "/bin/true"],
    &["run", "x:y", "--", "/bin/true"],
    &["exec", "x.y", "--", "/bin/true"],
    &["run", "x.y", "--", "/bin/true"],
    &["logs", "x.y", "--no-follow", "--json"],
    &["exec", "app", "--", ""],
    &["run", "app", "--", ""],
    &[
        "exec",
        "--env",
        "qa",
        "--workdir",
        "local",
        "app",
        "--",
        "/bin/true",
    ],
    &[
        "run",
        "--env",
        "qa",
        "--workdir",
        "local",
        "app",
        "--",
        "/bin/true",
    ],
    &["exec", "app"],
    &["run", "app"],
    &["logs", "app", "--follow", "--tail", "1001", "--json"],
    &["logs", "x:y", "--follow", "--json"],
    &["logs", "--follow", "--tail", "1001", "--json"],
    &["logs", "app", "--since", "never", "--follow", "--json"],
    &["logs", "app", "--timestamps", "--no-follow", "--json"],
    &["logs", "app", "--pretty", "--no-follow"],
    &["logs", "app", "--timestamps", "--follow", "--json"],
    &["logs", "--timestamps", "--follow", "--json"],
    &["logs", "app", "--tail", "0", "--json"],
    &["open", "app", "--json"],
    &["open", "absent", "--json"],
    &["logs", "--services", "app", "--json"],
    &["run", "--profile", "", "app", "--", "/bin/true"],
    &["exec", "--env", "", "app", "--", "/bin/true"],
];

// Compare stdout and stderr separately. Validate both event timestamps before
// dropping the clock from the comparison. Never include output in a panic.
fn same(a: &[u8], b: &[u8], events: bool) -> bool {
    if events {
        let frames = |bytes: &[u8]| {
            let mut stream: Vec<Value> = std::str::from_utf8(bytes)
                .unwrap()
                .lines()
                .map(|s| serde_json::from_str(s).unwrap())
                .collect();
            assert_eq!(stream.len(), 2);
            assert!(stream[0]["type"] == "start" && stream[1]["type"] == "end");
            assert!(stream[1]["reason"] == "native_log_failed");
            for item in &mut stream {
                time::OffsetDateTime::parse(
                    item["ts"].as_str().unwrap(),
                    &time::format_description::well_known::Rfc3339,
                )
                .unwrap();
                item.as_object_mut().unwrap().remove("ts");
            }
            stream
        };
        return frames(a) == frames(b);
    }
    a == b
        || matches!((serde_json::from_slice::<Value>(a),serde_json::from_slice::<Value>(b)),(Ok(left),Ok(right)) if left==right)
}

#[test]
#[ignore = "requires separate installed Apple Silicon Rust and TypeScript CLIs with matching Native assets"]
fn installed_initial_commands() {
    assert_eq!((env::consts::OS, env::consts::ARCH), ("macos", "aarch64"));
    let project = Project::create();
    let other = project.reference().expect("TypeScript CLI path");
    let root = project.root.join("initial");
    // A command outside either checkout must select the installed runtime
    // by capability, without inventing a project or scanning Docker.
    fs::create_dir(&root).unwrap();
    if project.standard {
        for args in [
            &["exec-sessions", "--json"][..],
            &["exec-sessions", "--reconcile", "--json"][..],
        ] {
            for (name, binary) in [("rust", &project.hack), ("reference", &other)] {
                let home = root.join(name);
                let native = home.join("n");
                fs::create_dir_all(&native).unwrap();
                fs::set_permissions(&native, fs::Permissions::from_mode(0o700)).unwrap();
                let result = project
                    .command_at(binary, args)
                    .current_dir(&root)
                    .env("HOME", &home)
                    .env("HACK_NATIVE_HOME", home.join("n"))
                    .output()
                    .unwrap();
                assert_eq!(result.status.code(), Some(0), "{name} {args:?}");
                let report: Value = serde_json::from_slice(&result.stdout).unwrap();
                assert_eq!(
                    report,
                    serde_json::json!({
                        "version": 1,
                        "sessions": [],
                        "reconciled": args.contains(&"--reconcile").then_some(true)
                    })
                );
                assert!(result.stderr.is_empty());
                assert!(!home.join("action").exists() && !home.join("inventory").exists());
                assert!(!home.join("n/.hack-local/pool").exists());
            }
        }
    }
    let existing = root.join("prepared");
    fs::create_dir_all(&existing).unwrap();
    fs::set_permissions(&existing, fs::Permissions::from_mode(0o700)).unwrap();
    for shape in ["legacy", "authored"] {
        let base = root.join(shape);
        let dir = base.join(".hack");
        fs::create_dir_all(&dir).unwrap();
        if shape == "legacy" {
            fs::write(
                dir.join("hack.config.json"),
                r#"{"name":"lab","dev_host":"lab.hack.local","logs":{"follow_backend":"loki","clear_on_down":true,"retention_period":"48h"}}"#,
            )
            .unwrap();
            fs::write(dir.join("docker-compose.yml"),"name: lab\nservices:\n  app:\n    image: oven/bun:1.4.4-slim\n    command: [\"sleep\",\"60\"]\n").unwrap();
        } else {
            fs::write(dir.join("hack.project.json"),r#"{"schema_version":1,"name":"lab","services":{"app":{"image":"oven/bun:1.4.4-slim","command":{"exec":["sleep","60"]}}}}"#).unwrap();
        }
        let home = base.join("home");
        fs::create_dir(&home).unwrap();
        let boundaries = [128, 129, 256, 257].map(|count| {
            let mut words = vec!["exec", "app", "--", "/bin/true"];
            words.resize(count + 3, "a");
            words
        });
        for automatic in [false, true] {
            if automatic && !project.standard {
                continue;
            }
            for state in ["missing", "prepared"] {
                for args in CASES
                    .iter()
                    .copied()
                    .chain(boundaries.iter().map(Vec::as_slice))
                {
                    let attempt = |binary: &Path| {
                        let mut command = project.command_at(binary, args);
                        if !automatic {
                            command
                                .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
                                .env("HACK_RUNTIME_BACKEND", "native");
                        }
                        let result = command
                            .current_dir(&base)
                            .env("HOME", &home)
                            .env("HACK_NATIVE_HOME", root.join(state))
                            .output()
                            .unwrap();
                        assert!(!home.join("action").exists());
                        let success = match args[0] {
                            "ps" => !args.contains(&"--profile"),
                            "status" => true,
                            "exec-sessions" => state == "prepared",
                            "open" => shape == "legacy",
                            _ => false,
                        };
                        assert_eq!(
                            result.status.code(),
                            Some(i32::from(!success)),
                            "{shape} {state} automatic={automatic} {args:?}"
                        );
                        assert!(!root.join("missing").exists());
                        for path in [".hack-local/direct", ".hack-local/pool"] {
                            assert!(!existing.join(path).exists());
                        }
                        for path in [".internal/native-runs", ".internal/native-authored-runs"] {
                            assert!(!dir.join(path).exists());
                        }
                        result
                    };
                    let actual = attempt(&project.hack);
                    let expected = attempt(&other);
                    let stream = args.starts_with(&["logs", "app"])
                        && args.contains(&"--follow")
                        && args.contains(&"--json")
                        && !expected.stdout.is_empty();
                    assert!(
                        same(&actual.stdout, &expected.stdout, stream),
                        "{shape} {state} automatic={automatic} stdout {args:?}"
                    );
                    assert!(
                        same(&actual.stderr, &expected.stderr, false),
                        "{shape} {state} automatic={automatic} stderr {args:?}"
                    );
                }
            }
            // The automatic legacy path must consult Docker, even if both
            // CLIs would give the same answer by ignoring existing data.
            if shape == "legacy" {
                assert_eq!(home.join("inventory").exists(), automatic);
            }
        }
    }
}
