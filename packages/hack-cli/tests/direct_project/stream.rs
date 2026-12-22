//! Installed guest I/O and ephemeral writes. Assertions never print command
//! input, stored values or captured command output.
use super::Project;
use std::{io::Write, process::Stdio, time::Duration};

#[test]
#[ignore = "requires an isolated Apple Silicon installation and access to the fixture registry"]
fn installed_guest_exec_inheritance() {
    assert_eq!(
        (std::env::consts::OS, std::env::consts::ARCH),
        ("macos", "aarch64")
    );
    let project = migrated_project(false);
    project.run(&["up", "-d", "--wait", "--json"]);
    let check = r#"
        test "$(id -u)" = 12345
        test "$(id -g)" = 23456
        test "$MARKER" = from-compose
        test "$LAYER" = managed
        test "$PWD" = "$1"
        grep -q localhost /etc/hosts
        printf 'identity-ok\n'
    "#;
    for op in ["exec", "run"] {
        for (flag, dir) in [(None, "/tmp"), (Some("--workdir=/"), "/")] {
            let mut args = vec![op];
            args.extend(flag);
            args.extend(["app", "--", "/bin/sh", "-ec", check, "check", dir]);
            let output = project.run(&args);
            assert!(output == b"identity-ok\n", "unexpected {op} result");
        }
    }
    let mut session = project.terminal(&[
        "exec", "app", "--", "/bin/sh", "-ec", check, "check", "/tmp",
    ]);
    session.expect_exit(0);
    assert!(session.sent("identity-ok"));
    project.run(&["down", "--json"]);
    project.quiet();
    assert!(!project.root.join("n/.hack-local/pool").exists());
}

fn migrated_project(storage: bool) -> Project {
    Project::configured("lab", |root| {
        let dir = root.join(".hack");
        std::fs::write(
            dir.join("hack.config.json"),
            r#"{"name":"lab","dev_host":"lab.hack.local",
              "controlPlane":{"secrets":{"backend":"encrypted_file",
                "encryptedFile":{"path":"previous.json","keyPath":"previous.key"}}}}"#,
        )
        .unwrap();
        let compose = r#"name: lab
services:
  app:
    image: busybox:1.37
    user: "12345:23456"
    working_dir: /tmp
    command: ["sleep","3600"]
    environment:
      MARKER: from-compose
"#;
        if storage {
            std::fs::write(
                dir.join("docker-compose.yml"),
                format!("{compose}    volumes: [labdata:/data]\nvolumes:\n  labdata: {{}}\n"),
            )
            .unwrap();
        } else {
            std::fs::write(dir.join("docker-compose.yml"), compose).unwrap();
        }
        std::fs::write(
            dir.join("hack.env.default.yaml"),
            "version: 1\nsecretsprovider: project_key\nvalues:\n  app:\n    LAYER: managed\n",
        )
        .unwrap();
    })
}

#[test]
#[ignore = "requires installed Apple Silicon Rust and TypeScript CLIs and the fixture registry"]
fn installed_local_directories() {
    local_directory(true);
}

#[test]
#[ignore = "requires installed Apple Silicon Rust and TypeScript CLIs and the fixture registry"]
fn installed_missing_local_directory() {
    local_directory(false);
}

fn local_directory(existing: bool) {
    use serde_json::Value;
    use std::{fs, os::unix::fs::PermissionsExt};
    let project = Project::configured("lab", |root| {
        let source = root.join("src");
        let modules = source.join("node_modules");
        fs::create_dir(&source).unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o755)).unwrap();
        if existing {
            fs::create_dir(&modules).unwrap();
            fs::set_permissions(&modules, fs::Permissions::from_mode(0o755)).unwrap();
            fs::write(modules.join("host-only"), "untouched\n").unwrap();
        }
        let visible = source.join("visible");
        fs::write(&visible, "host\n").unwrap();
        fs::set_permissions(visible, fs::Permissions::from_mode(0o644)).unwrap();
        fs::write(
            root.join(".hack/hack.config.json"),
            r#"{"name":"lab","dev_host":"lab.hack.local","localDirectories":["src/node_modules"]}"#,
        )
        .unwrap();
        fs::write(
            root.join(".hack/docker-compose.yml"),
            r#"name: lab
services:
  app:
    image: busybox:1.37
    user: "12345:23456"
    working_dir: /tmp
    command: ["sleep", "3600"]
    volumes: [../src:/app]
"#,
        )
        .unwrap();
    });
    let reference = project.reference().expect("TypeScript CLI path");
    let host = project.root.join("project/src/node_modules");
    let record = project
        .root
        .join("project/.hack/.internal/native-local-directories.json");
    let check = |op: &str, phase: &str| {
        let script = r#"
            test "$(id -u)" = 12345
            test "$(cat /app/visible)" = host
            cd /app/node_modules
            test ! -e host-only
            if test "$1" = first; then
                test ! -e guest-only
                echo kept > guest-only
            fi
            test "$(cat guest-only)" = kept
            echo verified
        "#;
        assert!(
            project.run(&[op, "app", "--", "sh", "-ec", script, "check", phase]) == b"verified\n",
            "unexpected output from {op} during {phase}"
        );
        if existing {
            assert_eq!(
                fs::read_to_string(host.join("host-only")).unwrap(),
                "untouched\n"
            );
        } else {
            assert_eq!(
                fs::symlink_metadata(&host).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(fs::read_dir(&host).unwrap().count(), 0);
        }
        assert!(!host.join("guest-only").exists());
        assert!(!project.root.join("n/.hack-local/pool").exists());
        let history: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
        assert_eq!(
            history["instances"][""],
            serde_json::json!(["app /app/node_modules hack-local-src-node-modules-8ecfeda9"])
        );
    };
    if existing {
        project.run(&["up", "-d", "--wait", "--json"]);
    } else {
        project.run(&["pull", "--json"]);
        assert!(!host.exists());
        assert!(!record.exists());
        assert!(!project.root.join("n/.hack-local/pool").exists());
        project.run(&["up", "-d", "--wait", "--offline", "--json"]);
    }
    check("exec", "first");
    check("run", "initial");
    project.run(&["restart", "--json"]);
    check("exec", "restart");
    project.run(&["down", "--json"]);
    project.quiet();
    let reopen = project
        .command_at(&reference, &["up", "-d", "--offline", "--wait", "--json"])
        .output()
        .unwrap();
    assert!(
        reopen.status.success(),
        "reference reopen exited {} ({} response bytes, {} diagnostic bytes)",
        reopen.status,
        reopen.stdout.len(),
        reopen.stderr.len()
    );
    check("exec", "reopen");
    check("run", "reopen");
    project.run(&["down", "--json"]);
    project.quiet();
}

#[test]
#[ignore = "requires an isolated Apple Silicon installation and access to the fixture registry"]
fn installed_managed_named_volume() {
    let project = migrated_project(true);
    let compose = project.root.join("project/.hack/docker-compose.yml");
    let original = std::fs::read_to_string(&compose).unwrap();
    let host_mount = original.replace(
        "volumes: [labdata:/data]",
        "volumes: [labdata:/data, ..:/checkout]",
    );
    assert_ne!(host_mount, original);
    let refusal = |args: &[&str]| {
        std::fs::write(&compose, &host_mount).unwrap();
        let reply = project.command(args).output().unwrap();
        std::fs::write(&compose, &original).unwrap();
        assert!(!reply.status.success());
        let report: serde_json::Value = serde_json::from_slice(&reply.stdout).unwrap();
        assert_eq!(report["error"]["code"], "E_UNEXPECTED");
        assert!(
            report["error"]["message"]
                .as_str()
                .unwrap()
                .contains("guest-only inputs")
        );
        assert!(!project.root.join("home/action").exists());
    };
    for args in [&["pull", "--json"][..], &["up", "-d", "--wait", "--json"]] {
        refusal(args);
        assert!(!project.root.join("n").exists());
        assert!(
            !project
                .root
                .join("project/.hack/.internal/native-runs")
                .exists()
        );
    }
    project.run(&["up", "-d", "--wait", "--json"]);
    assert_eq!(project.observe()["data"]["status"], "observed");
    let check = |op: &str, phase: &str| {
        let script = r#"
            test "$(id -u)" = 12345
            test "$MARKER" = from-compose
            if test "$1" = first; then
                test "$LAYER" = managed
                test ! -e /data/marker
                echo started > /data/marker
            else
                test "$LAYER" = updated
                test "$(cat /data/marker)" = started
            fi
            echo verified
        "#;
        let reply = project.run(&[op, "app", "--", "/bin/sh", "-ec", script, "verify", phase]);
        assert!(
            reply == b"verified\n",
            "unexpected {op} output during {phase}"
        );
    };
    check("exec", "first");
    let before = project.observe()["data"]["items"][0]["container"].clone();
    assert!(before.is_string());
    refusal(&["restart", "--json"]);
    assert_eq!(project.observe()["data"]["items"][0]["container"], before);
    std::fs::write(
        project.root.join("project/.hack/hack.env.default.yaml"),
        "version: 1\nsecretsprovider: project_key\nvalues:\n  app:\n    LAYER: updated\n",
    )
    .unwrap();
    check("exec", "late");
    check("run", "late");
    project.run(&["restart", "--json"]);
    check("exec", "restart");
    project.run(&["down", "--json"]);
    project.quiet();
    project.run(&["up", "-d", "--offline", "--wait", "--json"]);
    check("exec", "reopen");
    check("run", "reopen");
    project.run(&["down", "--json"]);
    project.quiet();
    for file in [
        "project/previous.json",
        "project/previous.key",
        "project/.hack/previous.json",
        "project/.hack/previous.key",
        "home/action",
    ] {
        assert!(!project.root.join(file).exists());
    }
}

impl Project {
    pub(super) fn hold_one_off(&self) -> (super::Pty, String) {
        let visible = self.observe();
        let app = visible["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["service"] == "app")
            .unwrap();
        assert!(app.get("dashboardShell").is_none());
        let key = app["container"].as_str().unwrap().to_owned();
        let mut job = self.terminal(&[
            "run",
            "app",
            "--",
            "/bin/sh",
            "-ec",
            "echo attached-to-original; exec sleep 60",
        ]);
        job.until_within(Duration::from_secs(20), "one-off before restart", |p| {
            p.sent("attached-to-original")
        });
        (job, key)
    }

    pub(super) fn reject_previous_shell(&self, key: &str) {
        let root = self.root.join("project");
        let mut stale = self.terminal(&[
            "--hack-dashboard-shell",
            key,
            "exec",
            "--path",
            root.to_str().unwrap(),
            "app",
            "--",
            "/bin/sh",
        ]);
        stale.expect_exit(1);
        assert!(stale.sent("The selected service changed. No command ran."));
    }

    // A migration in progress can invalidate all three paths. Use a
    // non-directory in this disposable home to simulate an unreadable journal.
    fn refuse_invalid_migration(&self, service: &str) {
        let path = self.root.join("home/.hack/env-migrations");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::File::create_new(&path).unwrap();

        let reason = if self.standard {
            "Cannot determine whether this project has existing Compose data"
        } else {
            "environment could not be resolved"
        };
        for action in ["exec", "run"] {
            let output = self
                .command(&[action, service, "--", "/bin/sh", "-c", "exit 37"])
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(1), "{action}");
            assert!(output.stdout.is_empty());
            assert!(String::from_utf8_lossy(&output.stderr).contains(reason));
        }
        let mut session = self.terminal(&["exec", service, "--", "/bin/sh", "-c", "exit 37"]);
        session.expect_exit(1);
        assert!(session.sent(reason));
        std::fs::remove_file(path).unwrap();
    }

    fn refuse_authored_reference(&self, service: &str) {
        use std::{fs, os::unix::fs::PermissionsExt};
        let provider = self.root.join("inventory/op");
        fs::File::create_new(&provider)
            .unwrap()
            .write_all(b"#!/bin/sh\ntouch \"$HOME/provider-called\"\nexit 77\n")
            .unwrap();
        fs::set_permissions(&provider, fs::Permissions::from_mode(0o700)).unwrap();
        let path = self.root.join("project/.hack/hack.env.qa.local.yaml");
        fs::File::create_new(&path).unwrap().write_all(
            b"version: 1\nsecretsprovider: project_key\nvalues:\n  web: {SOURCE: {ref: 'op://fixture/private-path/field'}}\n",
        ).unwrap();
        let script = "touch /data/unexpected-exec; exit 37";
        for action in ["exec", "run"] {
            let args = [action, service, "--", "/bin/sh", "-ec", script];
            let output = self.command(&args).output().unwrap();
            assert_eq!(output.status.code(), Some(1));
            assert!(output.stdout.is_empty());
            let reason = String::from_utf8_lossy(&output.stderr);
            assert!(reason.contains("SOURCE (op)") && !reason.contains("private-path"));
            let mut tty = self.terminal(&args);
            tty.expect_exit(1);
            assert!(tty.sent("SOURCE (op)") && !tty.sent("private-path"));
        }
        assert!(!self.root.join("home/provider-called").try_exists().unwrap());
        fs::remove_file(path).unwrap();
        self.run(&[
            "exec",
            service,
            "--",
            "/bin/sh",
            "-ec",
            "test ! -e /data/unexpected-exec",
        ]);
    }

    pub(super) fn check_stream(&self, service: &str, authored: bool) {
        let id = self.observe()["data"]["run"].clone();
        if authored {
            self.refuse_authored_reference(service);
        } else {
            self.refuse_invalid_migration(service);
        }
        let mut exec = self.terminal(&[
            "exec",
            service,
            "--",
            "/bin/sh",
            "-ec",
            r#"
            test -t 0; test -t 1; test -t 2
            printf 'guest-attached\n'
            IFS= read -r line
            test "$line" = 'two words'
            printf 'input-accepted\n'
            exit 27
        "#,
        ]);
        exec.until_within(Duration::from_secs(20), "interactive guest", |p| {
            p.sent("guest-attached")
        });
        exec.send(b"two words\r");
        exec.expect_exit(27);
        assert!(exec.sent("input-accepted"));
        let mut live = self.terminal(&[
            "exec",
            service,
            "--",
            "/bin/sh",
            "-ec",
            "echo wait-for-cancel; exec sleep 30",
        ]);
        live.until_within(Duration::from_secs(20), "cancellable guest", |p| {
            p.sent("wait-for-cancel")
        });
        // Only this live test child receives the signal. Check terminal state on exit.
        assert_eq!(
            unsafe { libc::kill(live.child.id() as i32, libc::SIGTERM) },
            0
        );
        live.expect_exit(143);

        let mut args = vec!["run"];
        if authored {
            args.extend(["--env", "qa", "--profile", "ui"])
        } else {
            args.extend(["--env", "DeFaUlt"])
        }
        args.extend(["--workdir", "/tmp", service, "--", "/bin/sh", "-ec"]);
        let script = if authored {
            r#"
            test "$PWD" = /tmp
            test "$DEST" = beta; test "$SECOND" = beta; test -z "${SOURCE+x}"
            test ! -e /tmp/alpha
            test -e /data/keep
            echo one >> /data/oneoff
            touch /tmp/disposable
            cat
            printf 'err-side' >&2
            exit 31
        "#
        } else {
            r#"
            test "$PWD" = /tmp
            touch /tmp/disposable
            cat
            printf 'err-side' >&2
            exit 31
        "#
        };
        args.push(script);
        let mut job = self
            .command(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let input = b"command-input\0\xff\n";
        job.stdin.take().unwrap().write_all(input).unwrap();
        let result = job.wait_with_output().unwrap();
        assert_eq!(result.status.code(), Some(31), "one-off completion");
        assert!(result.stdout == input);
        assert!(result.stderr.ends_with(b"err-side"));
        if authored {
            for (flag, bad) in [("--env", "base"), ("--profile", "other")] {
                let refused = self
                    .command(&[
                        "run",
                        flag,
                        bad,
                        service,
                        "--",
                        "/bin/sh",
                        "-ec",
                        "echo twice >> /data/oneoff",
                    ])
                    .output()
                    .unwrap();
                assert!(!refused.status.success());
            }
            self.run(&["exec",service,"--","/bin/sh","-ec",r#"test ! -e /tmp/disposable; test -e /tmp/alpha; test "$(cat /data/oneoff)" = one"#]);
        } else {
            self.run(&[
                "exec",
                service,
                "--",
                "/bin/sh",
                "-ec",
                "test ! -e /tmp/disposable",
            ]);
        }
        assert_eq!(self.observe()["data"]["run"], id);
        assert!(!self.root.join("n/.hack-local/pool").exists());
    }
}
