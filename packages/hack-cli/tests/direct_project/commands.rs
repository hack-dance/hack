use super::Project;
use std::path::Path;

impl Project {
    pub(super) fn refuses_targeted_start(&self, service: &str, code: &str) {
        let before = self.observe();
        for args in [
            &["up", service, "--json"][..],
            &["up", "-d", service, "--json"],
        ] {
            let reply = self.command(args).output().unwrap();
            assert_eq!(reply.status.code(), Some(1));
            assert!(reply.stderr.is_empty());
            let error: serde_json::Value = serde_json::from_slice(&reply.stdout).unwrap();
            assert_eq!(error["error"]["code"], code);
            let after = self.observe();
            assert_eq!(after["data"]["status"], before["data"]["status"]);
            assert_eq!(after["data"]["run"], before["data"]["run"]);
        }
    }

    /// No output from either executable belongs in a failed assertion.
    pub(super) fn compare_exec(&self, reference: &Path, running: bool) {
        let compare = |case: &str, args: &[&str], code: i32| {
            let actual = self.command(args).output().unwrap();
            let expected = self.command_at(reference, args).output().unwrap();
            assert_eq!(actual.status.code(), Some(code), "Rust {case}");
            assert_eq!(expected.status.code(), Some(code), "reference {case}");
            assert!(
                actual.stdout == expected.stdout,
                "stdout differs for {case}"
            );
            assert!(
                actual.stderr == expected.stderr,
                "stderr differs for {case}"
            );
        };
        // A rejected Direct stream must not emit a response document
        // on the channel reserved for log records.
        for flags in [
            &["--since", "5m"][..],
            &["--timestamps"],
            &["--tail", "1001"],
        ] {
            let reply = self
                .command(&["logs", "app", "--follow", "--json"])
                .args(flags)
                .output()
                .unwrap();
            assert_eq!(reply.status.code(), Some(1));
            assert!(reply.stdout.is_empty());
            let diagnostic: serde_json::Value = serde_json::from_slice(&reply.stderr).unwrap();
            assert_eq!(diagnostic["error"]["code"], "E_USAGE");
        }
        // Check the same errors on a running project and a stopped
        // project with retained data. Neither client should reach a guest.
        for args in [
            &["exec", "--workdir", "relative", "app", "--", "true"][..],
            &["run", "--workdir", "relative", "app", "--", "true"],
            &["exec", "bad:name", "--", "true"],
            &["run", "bad:name", "--", "true"],
        ] {
            compare("invalid service invocation", args, 1);
        }
        compare(
            "remove-unconfirmed",
            &["down", "--remove-data", "--json"],
            1,
        );
        if !running {
            // Only this test's idle, disposable image project. No volume is declared.
            compare(
                "direct-retention",
                &["down", "--remove-data", "--yes", "--json"],
                1,
            );
            self.quiet();
        } else {
            for (case, args) in [
                (
                    "status-profile",
                    &["ps", "--profile", "other", "--json"][..],
                ),
                (
                    "log-service",
                    &["logs", "--services", "app", "--no-follow", "--json"],
                ),
                ("log-follow", &["logs", "--follow", "--pretty", "--json"]),
                (
                    "log-zero",
                    &["logs", "--no-follow", "--tail", "0", "--json"],
                ),
                (
                    "log-fraction",
                    &["logs", "app", "--no-follow", "--tail", "1.5", "--json"],
                ),
                (
                    "log-limit",
                    &["logs", "app", "--no-follow", "--tail", "1001", "--json"],
                ),
                (
                    "log-since",
                    &["logs", "--since", "5m", "--no-follow", "--json"],
                ),
                ("up-target", &["up", "--target", "local", "--json"]),
                ("up-use", &["up", "--use", "db=remote", "--json"]),
                ("up-progress", &["up", "--progress", "--json"]),
                (
                    "restart-target",
                    &["restart", "--target", "local", "--json"],
                ),
                ("restart-service", &["restart", "app", "--json"]),
                ("down-service", &["down", "--service", "app", "--json"]),
                ("down-timeout", &["down", "--timeout", "2", "--json"]),
                ("down-profile", &["down", "--profile", "other", "--json"]),
                ("down-yes", &["down", "--yes", "--json"]),
                (
                    "down-conflict",
                    &["down", "--recover", "--remove-data", "--json"],
                ),
            ] {
                compare(case, args, 1);
            }
            assert_eq!(self.observe()["data"]["status"], "observed");
        }
        // The paired stream runtime accepts a one-off on a live boot.
        // The archived TypeScript client refuses it even on that boot.
        if cfg!(direct_stream) {
            let args = ["run", "app", "--", "true"];
            let reference = self.command_at(reference, &args).output().unwrap();
            assert!(!reference.status.success());
            let result = self.command(&args).output().unwrap();
            assert_eq!(result.status.success(), running);
        } else {
            compare("one-off", &["run", "app", "--", "true"], 1);
        }
        if !running {
            compare("idle", &["exec", "app", "--", "true"], 1);
            return;
        }

        // A build added after startup cannot replace a running service or
        // redirect an exec to a different backend. Do not start this input.
        let file = self.root.join("project/.hack/docker-compose.yml");
        let original = std::fs::read_to_string(&file).unwrap();
        let changed = original.replacen("\n  app:\n", "\n  app:\n    build: ./missing\n", 1);
        assert_ne!(changed, original);
        std::fs::write(&file, changed).unwrap();
        compare(
            "late-build",
            &["exec", "app", "--", "/bin/sh", "-c", "exit 37"],
            37,
        );
        std::fs::write(&file, original).unwrap();

        compare(
            "streams",
            &[
                "exec",
                "app",
                "--",
                "bun",
                "-e",
                "console.log('first'); console.error('second'); process.exit(37)",
            ],
            37,
        );
        compare(
            "binary",
            &[
                "exec",
                "app",
                "--",
                "bun",
                "-e",
                "process.stdout.write(Buffer.from([0,77,5,255])); process.stderr.write(Buffer.from([255,66]))",
            ],
            0,
        );
        compare(
            "cwd",
            &[
                "exec",
                "--workdir",
                "/tmp",
                "app",
                "--",
                "bun",
                "-e",
                "console.log(process.cwd())",
            ],
            0,
        );
        compare(
            "literal arguments",
            &[
                "exec",
                "app",
                "--",
                "bun",
                "-e",
                "console.log(JSON.stringify(process.argv.slice(1)))",
                "--",
                "",
                "--env",
                "demo",
                "--profile",
                "two words",
            ],
            0,
        );
        compare("missing service", &["exec", "missing", "--", "true"], 1);
        for (flag, value) in [
            ("--env", "other"),
            ("--env", ""),
            ("--profile", "app"),
            ("--profile", ", "),
        ] {
            compare(flag, &["exec", flag, value, "app", "--", "true"], 1);
            let args = ["run", flag, value, "app", "--", "true"];
            if cfg!(direct_stream) && matches!(value, "other" | "app") {
                let result = self.command(&args).output().unwrap();
                assert!(!result.status.success());
                assert!(String::from_utf8_lossy(&result.stderr).contains("No command ran."));
                assert!(
                    !self
                        .command_at(reference, &args)
                        .output()
                        .unwrap()
                        .status
                        .success()
                );
            } else {
                compare(flag, &args, 1);
            }
        }

        // The reference prints the pool limit here. Verify the bytes against
        // the actual Direct VM frame and require the native warning to match it.
        let limit = 30_207;
        let args = [
            "exec",
            "app",
            "--",
            "bun",
            "-e",
            "process.stdout.write('a'.repeat(34000));process.stderr.write('b'.repeat(33000))",
        ];
        for binary in [self.hack.as_path(), reference] {
            let result = self.command_at(binary, &args).output().unwrap();
            assert!(result.status.success());
            assert!(result.stdout == vec![b'a'; limit]);
            assert!(result.stderr.starts_with(&vec![b'b'; limit]));
            let warning = std::str::from_utf8(&result.stderr[limit..]).unwrap();
            assert!(warning.starts_with("hack exec output is incomplete"));
            if binary == self.hack {
                assert!(warning.contains("30,207 bytes per stream"));
            }
        }
    }
}
