//! Opt-in installed workflows. Use an isolated Apple Silicon installation or
//! the Linux KVM development bundle and an empty private scratch directory.
#[cfg(direct_authored)]
#[path = "direct_project/authored.rs"]
mod authored;
#[cfg(direct_stream)]
#[path = "direct_project/background.rs"]
mod background;
#[path = "direct_project/commands.rs"]
mod commands;
#[cfg(direct_authored)]
#[path = "direct_project/examples.rs"]
mod examples;
#[path = "common/helper.rs"]
mod helper;
#[path = "direct_project/helpers.rs"]
mod helpers;
#[path = "direct_project/hooks.rs"]
mod hooks;
#[cfg(direct_authored)]
#[path = "direct_project/initial.rs"]
mod initial;
#[path = "direct_project/linked.rs"]
mod linked;
#[cfg(target_os = "linux")]
#[path = "direct_project/linux.rs"]
mod linux;
#[path = "direct_project/managed.rs"]
mod managed;
#[path = "direct_project/processes.rs"]
mod processes;
#[path = "common/pty.rs"]
mod pty;
#[path = "direct_project/settings.rs"]
mod settings;
#[cfg(direct_stream)]
#[path = "direct_project/stream.rs"]
mod stream;

use pty::Pty;
use serde_json::Value;
use std::{
    env, fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::PathBuf,
    process::{Command, Stdio},
    time::Duration,
};

// A standard installation places assets beside bin. The unpacked archive
// and the development bundle keep them beside the executable.
fn installed_assets(binary: &std::path::Path) -> PathBuf {
    let dir = binary.parent().unwrap();
    // The TypeScript entry in the split archive is named hack.
    let archive = binary.ends_with("hack-rust")
        || (binary.ends_with("hack") && dir.join("hack-rust").is_file());
    if dir.ends_with("bin") && !archive {
        dir.with_file_name("assets")
    } else {
        dir.join("assets")
    }
}

#[test]
fn runtime_assets_follow_the_install_layout() {
    for (binary, expected) in [
        ("home/bin/hack", "home/assets"),
        ("home/bin/hack-cli-compat", "home/assets"),
        ("bundle/hack", "bundle/assets"),
        ("bundle/bin/hack-rust", "bundle/bin/assets"),
    ] {
        assert_eq!(installed_assets(binary.as_ref()), PathBuf::from(expected));
    }
}

// Refuse both companion layouts. In a split archive 'hack' itself is
// the TypeScript entry, even if the archive was unpacked into 'bin'.
fn standalone_cli(binary: &std::path::Path) -> bool {
    if binary.ends_with("hack") && binary.with_file_name("hack-rust").try_exists().unwrap() {
        return false;
    }
    let companion = if binary.ends_with("hack-rust") {
        "hack"
    } else {
        "hack-cli-compat"
    };
    binary.is_file() && !binary.with_file_name(companion).try_exists().unwrap()
}

#[test]
fn split_archive_in_bin_cannot_pass_as_a_standalone_install() {
    use std::os::unix::fs::DirBuilderExt;
    let root = env::temp_dir().join(format!("hack-layout-{:016x}", getrandom::u64().unwrap()));
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    let hack = bin.join("hack");
    let rust = bin.join("hack-rust");
    let compat = bin.join("hack-cli-compat");
    fs::write(&hack, []).unwrap();
    fs::write(&compat, []).unwrap();
    assert!(!standalone_cli(&hack));
    fs::remove_file(compat).unwrap();
    assert!(standalone_cli(&hack));
    assert_eq!(installed_assets(&hack), root.join("assets"));
    fs::write(&rust, []).unwrap();
    assert_eq!(installed_assets(&hack), bin.join("assets"));
    assert!(!standalone_cli(&hack));
    assert!(!standalone_cli(&rust));
    fs::remove_file(hack).unwrap();
    assert!(standalone_cli(&rust));
    fs::remove_dir_all(root).unwrap();
}

struct Project {
    root: PathBuf,
    hack: PathBuf,
    standard: bool,
    use_saved_grant: bool,
    #[cfg(direct_authored)]
    frontend: Option<authored::Frontend>,
}

impl Project {
    fn create() -> Self {
        Self::configured("lab", |root| {
            let dir = root.join(".hack");
            fs::write(
                dir.join("hack.config.json"),
                r#"{"name":"lab","dev_host":"lab.hack.local",
  "native":{"sourceLimitMiB":256},
  "controlPlane":{"tui":{"logs":{"maxEntries":300,"maxLines":120}},"usage":{"historySize":10},"daemon":{"autoStart":false}},
  "logs":{"follow_backend":"compose","snapshot_backend":"loki","clear_on_down":false},
  "lifecycle":{"runner":"supervisor","processes":[],"sharedHelpers":[]}}"#,
            )
            .unwrap();
            fs::write(
                dir.join("docker-compose.yml"),
                r#"name: lab
services:
  app:
    image: oven/bun:1.4.4-slim
    working_dir: /tmp
    command:
      - bun
      - -e
      - >-
        Bun.serve({hostname:"0.0.0.0",port:3000,fetch(){
        console.log("tick-event");console.error("tick-error");return new Response("ok")}});
        const instance = crypto.randomUUID().slice(0,8);
        let tick = 0;
        function pulse() { console.log("pulse-"+instance+"-"+(++tick)+"!"); }
        console.log("probe-online");pulse();setInterval(pulse,1500)
"#,
            )
            .unwrap();
        })
    }

    fn configured(name: &str, initialize: impl FnOnce(&std::path::Path)) -> Self {
        let project = Self::unregistered(|root| {
            fs::create_dir(root.join(".hack")).unwrap();
            initialize(root);
        });
        let home = project.root.join("home/.hack");
        fs::create_dir(&home).unwrap();
        project.register(&home.join("projects.json"), "original", name);
        project
    }

    fn unregistered(initialize: impl FnOnce(&std::path::Path)) -> Self {
        let hack = PathBuf::from(env::var_os("HACK_TEST_DIRECT_CLI").expect("installed CLI path"))
            .canonicalize()
            .unwrap();
        let root = PathBuf::from(
            env::var_os("HACK_TEST_DIRECT_ROOT").expect("empty private scratch path"),
        )
        .canonicalize()
        .unwrap();
        assert!(standalone_cli(&hack), "expected an isolated Rust CLI");
        assert_eq!(root.metadata().unwrap().mode() & 0o077, 0);
        assert!(root.read_dir().unwrap().next().is_none());
        for path in ["home", "tmp", "project"] {
            fs::create_dir(root.join(path)).unwrap();
        }
        initialize(&root.join("project"));
        let standard = match env::var("HACK_TEST_DIRECT_STANDARD") {
            Err(env::VarError::NotPresent) => false,
            Ok(value) if value == "1" => true,
            _ => panic!("HACK_TEST_DIRECT_STANDARD must be unset or 1"),
        };
        let project = Self {
            root,
            hack,
            standard,
            use_saved_grant: false,
            #[cfg(direct_authored)]
            frontend: None,
        };
        project.inventory();
        project
    }

    fn register(&self, path: &std::path::Path, id: &str, name: &str) {
        let root = self.root.join("project");
        let registry = serde_json::json!({"version":1,"projects":[{
            "id":id,"name":name,"repoRoot":root,"projectDir":root.join(".hack"),
            "projectDirName":".hack","createdAt":"2026-01-01T00:00:00.000Z"
        }]});
        fs::write(path, serde_json::to_vec(&registry).unwrap()).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn without_docker(&self) {
        let path = "/usr/bin:/bin:/usr/sbin:/sbin";
        assert!(env::split_paths(path).all(|p| !p.join("docker").exists()));
        let run = |args: &[&str]| self.command(args).env("PATH", path).output().unwrap();
        // For an existing legacy checkout the absence of a Docker client is
        // inconclusive. Do not assume it means that no Compose data exists.
        let refused = run(&["up", "-d", "--json"]);
        assert_eq!(refused.status.code(), Some(1));
        let result: Value = serde_json::from_slice(&refused.stdout).unwrap();
        assert_eq!(result["error"]["code"], "E_COMPOSE_FAILED");
        self.quiet();
        for args in [
            &["config", "set", "runtime.engine", "native", "--json"][..],
            &["up", "-d", "--json"],
            &["restart", "--json"],
            &["exec", "app", "--", "sh", "-c", "test -r /etc/hosts"],
            &["down", "--json"],
        ] {
            let out = run(args);
            assert!(
                out.status.success(),
                "dockerless {} exited {}",
                args[0],
                out.status
            );
            if matches!(args[0], "up" | "restart") {
                let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
                assert!(reply["ok"] == true && reply["data"]["readiness"] == "ready");
            }
            assert!(!self.root.join("n/.hack-local/pool").exists());
        }
        self.quiet();
    }

    fn inventory(&self) {
        let bin = self.root.join("inventory");
        fs::create_dir(&bin).unwrap();
        let docker = bin.join("docker");
        fs::write(
            &docker,
            r#"#!/bin/sh
set -eu
case "$1" in
    info) echo info >> "$HOME/inventory"
        test ! -f "$HOME/offline" || exit 19
        if test -f "$HOME/reassigned"; then mv "$HOME/reassigned" "$HOME/.hack/projects.json"; fi
        echo fixture-inventory;;
    ps) echo ps >> "$HOME/inventory";;
    context) if [ "$#" = 2 ] && [ "$2" = show ]; then
        echo context >> "$HOME/inventory"
        echo default
    else echo unexpected >> "$HOME/action";exit 45;fi;;
    volume) if [ "$2" = ls ]; then
        echo volume >> "$HOME/inventory"
        if test -f "$HOME/conflict"; then echo '"lab"'; fi
    else echo unexpected >> "$HOME/action";exit 45;fi;;
    *) echo unexpected >> "$HOME/action";exit 46;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(docker, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn reassigned(&self) {
        let change = self.root.join("home/reassigned");
        self.register(&change, "new-owner", "lab");
        let output = self
            .command(&["up", "--project", "lab", "-d", "--json"])
            .output()
            .unwrap();
        assert!(!output.status.success() && !change.exists());
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["error"]["code"], "E_COMPOSE_FAILED");
        assert!(!self.root.join("n").exists());
    }

    fn refused_inventory(&self, mode: &str, problem: &str) {
        let marker = self.root.join("home").join(mode);
        fs::write(&marker, b"").unwrap();
        let output = self.command(&["up", "-d", "--json"]).output().unwrap();
        fs::remove_file(marker).unwrap();
        assert!(!output.status.success());
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], false);
        assert_eq!(report["error"]["code"], "E_COMPOSE_FAILED");
        assert!(
            report["error"]["message"]
                .as_str()
                .unwrap()
                .contains(problem)
        );
        assert!(!self.root.join("home/action").exists());
        self.quiet();
    }
    fn terminal(&self, args: &[&str]) -> Pty {
        let mut terminal = Pty::spawn(&mut self.command(args));
        // On assertion failure the foreground owner can still be draining
        // services or waiting for a competing stop to release the project.
        terminal.shutdown_grace = Duration::from_secs(75);
        terminal
    }

    fn command(&self, args: &[&str]) -> Command {
        self.command_at(&self.hack, args)
    }

    fn command_at(&self, binary: &std::path::Path, args: &[&str]) -> Command {
        let mut command = Command::new(binary);
        command
            .env_clear()
            .current_dir(self.root.join("project"))
            .env("TERM", "xterm-256color")
            .env("LANG", "en_US.UTF-8")
            .env(
                "PATH",
                env::join_paths(
                    std::iter::once(self.root.join("inventory"))
                        .chain(env::split_paths("/usr/bin:/bin:/usr/sbin:/sbin")),
                )
                .unwrap(),
            )
            .env(
                "DOCKER_HOST",
                format!("unix://{}", self.root.join("unavailable.sock").display()),
            )
            .env("HOME", self.root.join("home"))
            .env("TMPDIR", self.root.join("tmp"))
            .env("HACK_NATIVE_HOME", self.root.join("n"))
            .args(args);
        if !self.use_saved_grant {
            command.env("HACK_NATIVE_SHARED_SOURCE", "1");
        }
        #[cfg(direct_authored)]
        if let Some(frontend) = &self.frontend {
            frontend.configure(&mut command);
        }
        if !self.standard {
            command.env("HACK_RUNTIME_BACKEND", "native");
        }
        command
    }

    #[track_caller]
    fn run(&self, args: &[&str]) -> Vec<u8> {
        let output = self.command(args).output().unwrap();
        assert!(
            output.status.success(),
            "{} failed with {} ({} response bytes, {} diagnostic bytes)",
            args[0],
            output.status,
            output.stdout.len(),
            output.stderr.len()
        );
        output.stdout
    }

    fn initial_refusals(&self) {
        let reference = self.reference();
        let root = self.root.join("first-use");
        for child in ["project/.hack", "reference/.hack", "home", "existing"] {
            fs::create_dir_all(root.join(child)).unwrap();
        }
        fs::set_permissions(root.join("existing"), fs::Permissions::from_mode(0o700)).unwrap();
        for file in ["hack.config.json", "docker-compose.yml"] {
            let path = PathBuf::from("project/.hack").join(file);
            fs::copy(self.root.join(&path), root.join(&path)).unwrap();
            fs::copy(
                self.root.join(path),
                root.join("reference/.hack").join(file),
            )
            .unwrap();
        }
        for (action, grant, code, reason) in [
            (
                "restart",
                true,
                "E_STARTUP_INCOMPLETE",
                "use hack up for initial startup",
            ),
            ("up", false, "E_PERMISSION", "projectRoots"),
            ("restart", false, "E_PERMISSION", "projectRoots"),
        ] {
            let attempt = |binary: &std::path::Path, home: &str, json: bool| {
                let mut command = self.command_at(binary, &[action]);
                command
                    .current_dir(root.join(if binary == self.hack {
                        "project"
                    } else {
                        "reference"
                    }))
                    .env("HOME", root.join("home"))
                    .env("HACK_NATIVE_HOME", root.join(home))
                    .env("HACK_RUNTIME_BACKEND", "native");
                if !grant {
                    command.env_remove("HACK_NATIVE_SHARED_SOURCE");
                }
                if json {
                    command.arg("--json");
                }
                let out = command.output().unwrap();
                assert_eq!(out.status.code(), Some(1));
                if json {
                    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
                    assert_eq!(doc["ok"], false);
                    assert_eq!(doc["error"]["code"], code);
                    doc["error"]["message"].as_str().unwrap().to_owned()
                } else {
                    String::from_utf8(out.stderr).unwrap().trim().to_owned()
                }
            };
            for home in ["new", "existing"] {
                let line = attempt(&self.hack, home, false);
                let message = attempt(&self.hack, home, true);
                assert!(message.contains(reason) && line.ends_with(&message));
                assert!(!root.join("new").exists());
                assert!(!root.join("existing/.hack-local/pool").exists());
                assert!(!root.join("existing/.hack-local/direct").exists());
            }
            if let Some(binary) = &reference {
                // The detached reference wraps these errors in an owner
                // diagnostic. Compare the actual reason in foreground mode.
                let user = attempt(&self.hack, "existing", false);
                assert!(
                    user == attempt(binary, "existing", false),
                    "{action} grant={grant}"
                );
            }
        }
    }

    fn refuses_pool_job(&self) {
        let result = self
            .command(&["run", "app", "--", "true"])
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("No command ran."));
        assert!(!self.root.join("n/.hack-local/pool").exists());
    }

    // Compare both clients on one boot. A second launch would change the
    // container identities and could hide a wrong projection.

    fn compare_report(&self, path: &std::path::Path, args: &[&str]) -> Value {
        let read = |binary: &std::path::Path, args: &[&str]| {
            let mut command = self.command_at(binary, args);
            // A route lease pins the installed runtime path as well as its bytes.
            if binary == path && args[0] == "status" && args.contains(&"--project") {
                let assets = installed_assets(&self.hack);
                assert!(assets.join("native/hack-native").is_file());
                command.env("HACK_ASSETS_DIR", assets);
            }
            let out = command.output().unwrap();
            assert!(out.status.success(), "{args:?} exited with {}", out.status);
            let mut result: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(result["ok"], true);
            if args[0] == "projects" {
                let data = &mut result["data"];
                for key in ["generated_at", "runtime_checked_at", "runtime_last_ok_at"] {
                    let field = data.get_mut(key).unwrap();
                    if key != "generated_at" && !args.contains(&"--runtime") {
                        assert!(field.is_null());
                    } else {
                        time::OffsetDateTime::parse(
                            field.as_str().unwrap(),
                            &time::format_description::well_known::Rfc3339,
                        )
                        .unwrap();
                        *field = Value::from("timestamp");
                    }
                }
            }
            result
        };

        let actual = read(&self.hack, args);
        let reference = read(path, args);
        assert!(actual == reference, "installed JSON differs for {args:?}");
        actual
    }

    fn verify_branch(&self) {
        let path = self.reference();
        let observe = |expected: &str| {
            let mut args = vec![
                "projects",
                "--observe",
                "--json",
                "--no-daemon",
                "--project",
                "lab",
            ];
            let check = |args: &[&str]| {
                let report = if let Some(path) = &path {
                    self.compare_report(path, args)
                } else {
                    serde_json::from_slice(&self.run(args)).unwrap()
                };
                let rows = report["data"]["projects"].as_array().unwrap();
                assert_eq!(rows.len(), 1);
                let records = rows[0]["native_branch_runtime"].as_array().unwrap();
                assert_eq!(records.len(), 1);
                assert_eq!(records[0]["branch"], "verify-copy");
                assert_eq!(records[0]["state"], "recorded");
                rows[0].clone()
            };
            check(&args);
            args.extend(["--branch", "verify/copy"]);
            let before = fs::read(self.root.join("home/inventory")).unwrap_or_default();
            check(&args);
            assert_eq!(
                before,
                fs::read(self.root.join("home/inventory")).unwrap_or_default()
            );
            args.push("--runtime");
            let row = check(&args);
            assert_eq!(row["state"], expected);
            assert_eq!(row["status"], expected);
            assert_eq!(row["runtime_status"], expected);
            assert!(row["runtime"].is_null());
            self.listing("stopped");
        };
        self.run(&["up", "-d", "--always", "--branch", "verify/copy", "--json"]);
        self.check_intent(Some("verify-copy"), false);
        observe("running");
        self.run(&["down", "--branch", "verify/copy", "--json"]);
        self.quiet();
        self.check_intent(Some("verify-copy"), true);
        observe("stopped");
        // This is the Direct receipt family understood by both clients.
        // Only the Rust CLI reads an authored Direct VM receipt.
        if let Some(reference) = &path {
            let args = ["down", "--branch", "verify/copy", "--json"];
            let down = |path: &std::path::Path| {
                self.command_at(path, &args)
                    .env("HACK_RUNTIME_BACKEND", "native")
                    .output()
                    .unwrap()
            };
            let response = down(&self.hack);
            assert!(response.status.success());
            let idle: Value = serde_json::from_slice(&response.stdout).unwrap();
            assert_eq!(idle["status"], "not_started");
            let out = down(reference);
            assert!(
                out.status.success(),
                "reference idle stop returned {}",
                out.status
            );
            assert_eq!(idle, serde_json::from_slice::<Value>(&out.stdout).unwrap());
            self.check_intent(Some("verify-copy"), true);
            self.quiet();
        }
    }

    fn check_intent(&self, branch: Option<&str>, paused: bool) {
        let data: Value =
            serde_json::from_slice(&fs::read(self.root.join("home/.hack/projects.json")).unwrap())
                .unwrap();
        let policy = &data["projects"][0]["autostart"];
        assert_eq!(policy["branch"], serde_json::json!(branch));
        assert_eq!(policy["paused"], paused);
        assert!(policy["lastAttemptBootId"].is_null());
    }

    fn reference(&self) -> Option<PathBuf> {
        let path = fs::canonicalize(env::var_os("HACK_TEST_DIRECT_REFERENCE")?).unwrap();
        let installed = self.hack.metadata().unwrap();
        let reference = path.metadata().unwrap();
        assert!(reference.is_file());
        assert_ne!(
            (installed.dev(), installed.ino()),
            (reference.dev(), reference.ino())
        );
        assert!(
            installed.len() != reference.len()
                || fs::read(&self.hack).unwrap() != fs::read(&path).unwrap(),
            "reference is a copy of the Rust CLI"
        );
        Some(path)
    }

    fn compare_reference(&self, running: bool) {
        let Some(path) = self.reference() else {
            return;
        };
        let mut projects = vec![
            "projects",
            "--observe",
            "--json",
            "--no-daemon",
            "--project",
            "lab",
        ];
        let compare = |args: &[&str]| {
            self.compare_report(&path, args);
        };
        compare(&projects);
        compare(&["projects", "--observe", "--json", "--no-daemon"]);
        compare(&[
            "projects",
            "--observe",
            "--json",
            "--no-daemon",
            "--runtime",
        ]);
        projects.push("--runtime");
        compare(&projects);
        projects.push("--summary");
        compare(&projects);
        compare(&["status", "--json", "--project", "lab"]);
        compare(&["ps", "--json"]);
        for binary in [&self.hack, &path] {
            let sessions = self
                .command_at(binary, &["exec-sessions", "--json"])
                .output()
                .unwrap();
            assert_eq!(sessions.status.code(), Some(0));
            assert!(sessions.stderr.is_empty());
            assert_eq!(
                serde_json::from_slice::<Value>(&sessions.stdout).unwrap(),
                serde_json::json!({"version":1, "sessions":[], "reconciled":null})
            );
        }
        self.compare_exec(&path, running);
        assert!(!self.root.join("home/action").exists());
        assert!(!self.root.join("n/.hack-local/pool").exists());
    }

    fn listing(&self, expected: &str) {
        self.service_listing(expected, "app");
    }
    fn service_listing(&self, expected: &str, service: &str) {
        let before = fs::read(self.root.join("home/inventory")).unwrap_or_default();
        let read = |args: &[&str]| {
            let response: Value = serde_json::from_slice(&self.run(args)).unwrap();
            assert_eq!(response["ok"], true);
            let rows = response["data"]["projects"].as_array().unwrap();
            assert_eq!(rows.len(), 1);
            let backend = if self.standard && !args.contains(&"--runtime") {
                "compose"
            } else {
                "native"
            };
            assert_eq!(rows[0]["backend"], backend);
            rows[0].clone()
        };
        let row = read(&["projects", "--project", "lab", "--observe", "--json"]);
        assert_eq!(
            row["state_reason"],
            if self.standard {
                "observation-unavailable"
            } else {
                "native-observer-required"
            }
        );
        assert_eq!(
            fs::read(self.root.join("home/inventory")).unwrap_or_default(),
            before
        );
        let row = read(&[
            "projects",
            "--project",
            "lab",
            "--observe",
            "--runtime",
            "--json",
        ]);
        let all = read(&["projects", "--observe", "--runtime", "--json"]);
        for listing in [&row, &all] {
            assert_eq!(listing["state"], expected);
            assert_eq!(listing["status"], expected);
            assert_eq!(listing["runtime_status"], expected);
            assert_eq!(listing.get("provider"), Some(&Value::Null));
        }
        if self.standard {
            assert_eq!(row["engine_source"], "default");
            assert_eq!(row["engine_reason"], "eligible");
        } else {
            assert_eq!(row["engine_source"], "environment");
            assert!(row.get("engine_reason").is_none());
        }
        assert!(row["state_reason"].is_null());
        if expected == "running" {
            assert_eq!(row["services"][0]["name"], service);
            assert_eq!(row["services"][0]["ready"], true);
        } else {
            assert_eq!(row["services"], serde_json::json!([]));
        }
        assert!(!self.root.join("home/action").exists());
    }

    fn status(&self, expected: &str, cached: Option<&Value>) {
        let before = fs::read(self.root.join("home/inventory")).unwrap_or_default();
        let output: Value =
            serde_json::from_slice(&self.run(&["status", "--project", "lab", "--json"])).unwrap();
        assert_eq!(output["ok"], true);
        let data = &output["data"];
        assert_eq!(data["status"], expected);
        if expected == "observed" {
            assert_eq!(data["readiness"], "ready");
            assert_eq!(data["items"][0]["service"], "app");
            assert!(data["items"][0].get("readiness").is_none());
        }
        assert_eq!(data["backend"], "native");
        assert_eq!(data["engine"], "native");
        if self.standard {
            assert_eq!(data["engine_source"], "default");
            assert_eq!(data["engine_reason"], "eligible");
            let evidence = fs::read_to_string(self.root.join("home/inventory")).unwrap();
            assert!(evidence.contains("info\nps\nvolume\ninfo\n"));
        } else {
            assert_eq!(data["engine_source"], "environment");
            assert!(data.get("engine_reason").is_none());
            assert_eq!(
                fs::read(self.root.join("home/inventory")).unwrap_or_default(),
                before
            );
        }
        assert!(!self.root.join("home/action").exists());
        assert_eq!(data["autostart"]["enabled"], false);
        assert_eq!(data["autostart_global"]["paused"], false);
        assert!(data.get("provider").is_some_and(Value::is_null));
        if let Some(image) = cached {
            let tags = data["imageTags"].as_array().unwrap();
            assert_eq!(tags.len(), 1);
            assert_eq!(tags[0]["reference"], "docker.io/oven/bun:1.4.4-slim");
            assert_eq!(
                tags[0]["source_digest"],
                image["tag_resolution"]["source_digest"]
            );
            let selection = &tags[0]["selections"][0];
            assert_eq!(selection["platform"], "linux/arm64");
            assert_eq!(selection["image_id"], image["image_id"]);
        } else {
            assert!(data.get("imageTags").is_none());
        }
        assert!(!self.root.join("n/.hack-local/pool").exists());
    }
    fn check_timings(&self, action: &str, name: &str) {
        let file = self.root.join(name);
        let timed = self
            .command(&[
                action,
                "--json",
                "--timings",
                "--timings-file",
                file.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert_eq!(timed.status.code(), Some(0));
        let value: Value = serde_json::from_slice(&timed.stdout).unwrap();
        assert_eq!(value["ok"], true);
        let text = std::str::from_utf8(&timed.stderr).unwrap();
        let title = if action == "ps" {
            "Status timeline ("
        } else {
            "Restart timeline ("
        };
        assert!(text.contains(title));
        assert!(!text.contains("Startup timeline"));
        let contents = fs::read_to_string(&file).unwrap();
        let records = contents
            .lines()
            .map(|s| hack_runtime_core::timings::Record::parse_line(s).unwrap())
            .collect::<Vec<_>>();
        let total = records.last().unwrap();
        assert_eq!(total.step, "command.total");
        assert!(total.parent.is_none());
        assert!(
            records
                .iter()
                .any(|s| s.step == "runtime.request" && s.parent.as_ref() == Some(&total.span))
        );
        if action == "ps" {
            let plain = self.observe();
            assert!(plain == value, "timing changed the ps response");
            let repeated = self
                .command(&[action, "--json", "--timings-file", file.to_str().unwrap()])
                .output()
                .unwrap();
            assert!(repeated.status.success());
            assert!(serde_json::from_slice::<Value>(&repeated.stdout).unwrap() == value);
            assert!(fs::read_to_string(file).unwrap() == contents);
        }
    }

    fn observe(&self) -> Value {
        let data: Value = serde_json::from_slice(&self.run(&["ps", "--json"])).unwrap();
        assert_eq!(data["ok"], true);
        assert_eq!(data["data"]["backend"], "native");
        if data["data"]["status"] == "observed" {
            assert_eq!(data["data"]["items"][0]["readiness"], "started");
        }
        assert!(!self.root.join("n/.hack-local/pool").exists());
        assert!(self.root.join("n/.hack-local/direct/projects").is_dir());
        data
    }

    fn send_event(&self) {
        let reply = self.run(&[
            "exec",
            "app",
            "--no-interactive",
            "--",
            "bun",
            "-e",
            "console.log(await(await fetch('http://127.0.0.1:3000/')).text())",
        ]);
        assert_eq!(reply, b"ok\n");
    }

    fn wait_for_provisional(&self) -> bool {
        #[derive(serde::Deserialize)]
        struct Boot {
            provisional: bool,
        }
        let path = self.root.join("n/.hack-local/run/hack-vmm/stacks");
        path.read_dir().unwrap().flatten().any(|dir| {
            fs::read(dir.path().join("stack-state.json"))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Boot>(&bytes).ok())
                .is_some_and(|boot| boot.provisional)
        })
    }
    fn cancel_launch(&self) {
        self.quiet();
        let file = self.root.join("project/.hack/docker-compose.yml");
        let original = fs::read_to_string(&file).unwrap();
        let slow = r#"    healthcheck:
      test: ["CMD","bun","-e","Bun.sleepSync(7500)"]
      timeout: 13s
      interval: 1s
      retries: 1
"#;
        fs::write(&file, format!("{original}{slow}")).unwrap();
        // Interrupt both at publication and after the launch helper has
        // had time to begin its health checks. Neither may strand a run.
        for delay in [Duration::ZERO, Duration::from_millis(250)] {
            let mut launch = self.terminal(&["up", "-d", "--json"]);
            launch.until_within(Duration::from_secs(45), "provisional boot", |_| {
                self.wait_for_provisional()
            });
            if !delay.is_zero() {
                std::thread::sleep(delay);
                assert!(self.wait_for_provisional());
            }
            launch.send(&[3]);
            launch.expect_exit(130);
            assert!(launch.sent("E_CANCELLED"));
            assert!(launch.sent("Project startup interrupted."));
            assert!(!launch.sent("E_UNEXPECTED"));
            self.quiet();
            assert_eq!(self.observe()["data"]["status"], "not_started");
            self.nothing_running();
        }
        fs::write(file, original).unwrap();
    }

    fn nothing_running(&self) {
        let out: Value = serde_json::from_slice(&self.run(&["down", "--json"])).unwrap();
        assert_eq!(
            out,
            serde_json::json!({"backend":"native","status":"not_started","dataPreserved":true})
        );
        self.quiet();
    }

    fn quiet(&self) {
        let path = self.root.join("n/.hack-local/run/hack-vmm/stacks");
        if path.exists() {
            assert!(
                path.read_dir().unwrap().all(|child| !child
                    .unwrap()
                    .path()
                    .join("stack-state.json")
                    .exists())
            );
        }
        assert!(!self.root.join("n/.hack-local/pool").exists());
    }
}
impl Drop for Project {
    fn drop(&mut self) {
        if self.root.join("project/.git").is_file() {
            let _ = self
                .command(&["down", "--branch", "linked", "--json"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        let _ = self
            .command(&["down", "--branch", "verify-copy", "--json"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = self
            .command(&["down", "--json"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn contents(p: &Pty) -> String {
    let mut parser = vt100::Parser::new(26, 102, 0);
    parser.process(&p.bytes);
    parser.screen().contents()
}

fn screen(p: &Pty, words: &str) -> bool {
    contents(p).contains(words)
}

fn pulse(p: &Pty, ignore: Option<&str>) -> Option<(String, u64)> {
    contents(p)
        .split("pulse-")
        .skip(1)
        .filter_map(|line| {
            let (id, rest) = line.split_once('-')?;
            if Some(id) == ignore || id.len() != 8 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            let (tick, _) = rest.split_once('!')?;
            Some((id.to_owned(), tick.parse().ok()?))
        })
        .max_by_key(|(_, tick)| *tick)
}

fn wait_for_live_logs(p: &mut Pty, ignore: Option<&str>) -> String {
    p.until_within(Duration::from_secs(35), "service log instance", |p| {
        screen(p, "1/1 running") && pulse(p, ignore).is_some()
    });
    let (id, first) = pulse(p, ignore).unwrap();
    p.until_within(
        Duration::from_secs(35),
        "new logs after the initial tail",
        |p| {
            screen(p, "1/1 running")
                && pulse(p, ignore).is_some_and(|(now, tick)| now == id && tick > first)
        },
    );
    id
}

#[test]
#[ignore = "requires the installed Apple Silicon Direct VM build and a fresh image cache"]
fn installed_direct_follow_dashboard_and_foreground_interrupt() {
    assert_eq!((env::consts::OS, env::consts::ARCH), ("macos", "aarch64"));
    let project = Project::create();
    project.initial_refusals();
    if project.standard {
        project.refused_inventory("offline", "Cannot determine");
        project.reassigned();
    }
    project.status("runtime_not_set_up", None);
    project.nothing_running();
    assert!(!project.root.join("n").exists());
    let pull: Value = serde_json::from_slice(&project.run(&["pull", "--json"])).unwrap();
    assert_eq!(pull["ok"], true);
    let images = pull["data"]["images"].as_array().unwrap();
    assert_eq!(images.len(), 1);
    assert_eq!(images[0]["platform"], "linux/arm64");
    assert_eq!(images[0]["phase"], "archive-verified");
    assert_eq!(images[0]["tag_resolution"]["source"], "registry");
    assert_eq!(
        images[0]["tag_resolution"]["reference"],
        "docker.io/oven/bun:1.4.4-slim"
    );
    assert!(!project.root.join("n/.hack-local/pool").exists());
    project.quiet();
    // The verified archive and its tag must be usable before the first boot.
    let cached = Some(&images[0]);
    project.status("not_started", cached);
    project.nothing_running();
    // Pull holds a short writer lease for eligibility. It leaves the private
    // directory marker, never an enrollment, operation lock or branch mapping.
    let runs = project.root.join("project/.hack/.internal/native-runs");
    let files = fs::read_dir(&runs)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<Vec<_>>();
    assert_eq!(files, [".gitignore"]);
    assert_eq!(fs::read(runs.join(".gitignore")).unwrap(), b"*\n");
    let projects = project.root.join("n/.hack-local/direct/projects");
    if projects.exists() {
        assert!(projects.read_dir().unwrap().next().is_none());
    }
    let mut owner = project.terminal(&["up"]);
    owner.until_within(Duration::from_secs(240), "fresh direct project", |p| {
        p.sent("up in ") && p.sent("native")
    });
    assert_eq!(project.observe()["data"]["status"], "observed");
    #[cfg(not(direct_stream))]
    project.refuses_pool_job();
    #[cfg(direct_stream)]
    project.check_stream("app", false);
    project.status("observed", cached);
    project.listing("running");
    project.compare_reference(true);
    project.refuses_targeted_start("app", "E_USAGE");
    project.check_timings("ps", "live.jsonl");
    assert!(String::from_utf8_lossy(&project.run(&["ps", "--wide"])).contains("IMAGE TAG"));
    assert_eq!(
        project.observe()["data"]["imageTags"][0]["reference"],
        images[0]["tag_resolution"]["reference"]
    );
    let mut logs =
        Pty::spawn(&mut project.command(&["logs", "app", "--follow", "--tail", "0", "--json"]));
    logs.until(|p| p.sent("hack.logs.v1"));
    for n in 1..=2 {
        project.send_event();
        logs.until(|p| {
            messages(&p.bytes, "stdout", "tick-event") == n
                && messages(&p.bytes, "stderr", "tick-error") == n
        });
    }
    logs.send(&[3]);
    logs.expect_exit(130);
    assert!(logs.sent("exit:130"));
    assert!(!logs.sent("probe-online"));
    assert_eq!(messages(&logs.bytes, "stdout", "tick-event"), 2);
    assert_eq!(messages(&logs.bytes, "stderr", "tick-error"), 2);

    let site: Value = serde_json::from_slice(&project.run(&["open", "--json"])).unwrap();
    assert_eq!(site["url"], "https://lab.hack.local");
    assert_eq!(site["serving"], true);
    let mut dashboard = project.terminal(&["tui"]);
    let original = wait_for_live_logs(&mut dashboard, None);
    #[cfg(direct_stream)]
    {
        dashboard.send(b"i");
        dashboard.until_within(Duration::from_secs(12), "dashboard terminal handoff", |p| {
            p.sent("\x1b[?1049l")
        });
        dashboard.send(b"test -t 0 && echo dashboard-''shell-ok; exit\r");
        dashboard.until_within(Duration::from_secs(30), "dashboard shell", |p| {
            p.sent("dashboard-shell-ok")
        });
        dashboard.until_within(Duration::from_secs(30), "dashboard return", |p| {
            p.bytes
                .windows(b"\x1b[?1049h".len())
                .filter(|w| *w == b"\x1b[?1049h")
                .count()
                == 2
        });
        assert_eq!(wait_for_live_logs(&mut dashboard, None), original);
    }
    dashboard.send(b"r");
    dashboard.until_within(Duration::from_secs(35), "dashboard restart", |p| {
        screen(p, "restart finished")
    });
    // Old log lines stay on screen. Only the restarted process can publish
    // an instance marker that was absent from the original stream.
    let restarted = wait_for_live_logs(&mut dashboard, Some(&original));
    assert_ne!(restarted, original);
    dashboard.send(b"q");
    dashboard.expect_exit(0);
    assert!(dashboard.sent("\x1b[?1049h") && dashboard.sent("\x1b[?1049l"));
    project.send_event();
    owner.send(&[3]);
    owner.expect_exit(130);
    project.refuses_pool_job();
    // Dropping an attached owner (e.g. an assertion failure while the app
    // is running) sends SIGTERM. A stopped VM alone is insufficient. The
    // same checkout must accept down without a stale operation lock.
    let mut interrupted = project.terminal(&["up"]);
    interrupted.until_within(Duration::from_secs(90), "reopened direct project", |p| {
        p.sent("up in ") && p.sent("native")
    });
    drop(interrupted);
    project.quiet();
    project.nothing_running();
    project.cancel_launch();
    let mut start = project.terminal(&["tui"]);
    start.until(|p| screen(p, "u start project"));
    start.send(b"u");
    start.until_within(Duration::from_secs(90), "dashboard startup", |p| {
        screen(p, "up finished") && screen(p, "probe-online")
    });
    start.send(b"q");
    start.expect_exit(0);
    assert!(start.sent("\x1b[?1049h") && start.sent("\x1b[?1049l"));
    project.send_event();
    #[cfg(direct_stream)]
    let (mut job, key) = project.hold_one_off();
    project.check_timings("restart", "restart.jsonl");
    #[cfg(direct_stream)]
    {
        job.expect_exit(1);
        assert!(job.sent("did not retry"));
        project.reject_previous_shell(&key);
    }
    assert_eq!(project.observe()["data"]["status"], "observed");
    project.run(&["down", "--recover", "--json"]);
    project.listing("stopped");
    project.compare_reference(false);
    project.refuses_targeted_start("app", "E_USAGE");
    project.check_timings("ps", "idle.jsonl");
    project.status("not_started", cached);
    if project.standard {
        project.refused_inventory("conflict", "Both native and Compose");
        project.status("not_started", cached);
    }
    project.quiet();
    project.verify_hooks();
    project.verify_branch();
    if project.standard {
        project.without_docker();
    }
    project.managed_shutdown();
    #[cfg(direct_authored)]
    project.check_authored();
}

fn messages(bytes: &[u8], stream: &str, expected: &str) -> usize {
    bytes
        .split(|b| *b == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .filter(|v| {
            v["type"] == "log"
                && v["entry"]["stream"] == stream
                && v["entry"]["raw"] == format!("app | {expected}")
        })
        .count()
}
