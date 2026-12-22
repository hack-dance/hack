use super::Project;
use serde_json::{Value, json};
use std::{env, fs, path::Path, time::Duration};

impl Project {
    // Event markers live outside the project so observing a hook cannot
    // change the source inventory bound to the VM request.
    fn hooks(&self, before: &str, after: &str) {
        let config = json!({"name":"lab","dev_host":"lab.hack.local","lifecycle":{"up":{
           "before":[{"name":"prepare","command":format!("echo before >> ../events; {before}")}],
           "after":[{"name":"verify","command":format!("echo after >> ../events; {after}")}],
        }}});
        fs::write(
            self.root.join("project/.hack/hack.config.json"),
            config.to_string(),
        )
        .unwrap();
        fs::write(self.root.join("events"), b"").unwrap();
    }

    fn expect_events(&self, events: &str) {
        assert!(
            fs::read(self.root.join("events")).unwrap() == events.as_bytes(),
            "unexpected startup hook count or order"
        );
    }

    pub(super) fn hook_start(&self, binary: &Path, args: &[&str], success: bool) -> Value {
        let output = self.command_at(binary, args).output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(if success { 0 } else { 1 }),
            "{} lifecycle result for {}",
            args[0],
            if binary == self.hack {
                "Rust"
            } else {
                "reference"
            }
        );
        serde_json::from_slice(&output.stdout).expect("one lifecycle JSON response")
    }

    fn compare_hooks(&self, reference: &Path) {
        for (before, after, events, code) in [
            (
                "echo 'hack_hint: finish setup' >&2; exit 80",
                "true",
                "before\n",
                "E_LIFECYCLE_HUMAN_REQUIRED",
            ),
            ("true", "exit 19", "before\nafter\n", "E_LIFECYCLE_FAILED"),
        ] {
            let check = |binary: &Path| {
                self.hooks(before, after);
                let refusal = self.hook_start(binary, &["up", "-d", "--json"], false);
                self.quiet();
                self.expect_events(events);
                assert_eq!(refusal["ok"], false);
                refusal
            };
            let rust = check(&self.hack);
            assert_eq!(rust["error"]["code"], code);
            if code == "E_LIFECYCLE_FAILED" {
                assert_eq!(
                    rust,
                    json!({"ok":false,"error":{"code":code,"message":"Native up lifecycle readiness hook failed; values omitted."}})
                );
                for binary in [&*self.hack, reference] {
                    self.hooks(before, after);
                    // --json implies a detached start. Exercise a real foreground
                    // failure too and check both frontends surface its category.
                    let out = self.command_at(binary, &["up"]).output().unwrap();
                    assert_eq!(out.status.code(), Some(1));
                    let output = String::from_utf8_lossy(&out.stderr);
                    assert!(
                        output.contains(code)
                            && output.contains(rust["error"]["message"].as_str().unwrap()),
                        "expected a foreground readiness failure from {}, got {} diagnostic bytes",
                        if binary == self.hack {
                            "Rust"
                        } else {
                            "reference"
                        },
                        out.stderr.len()
                    );
                    self.quiet();
                    self.expect_events(events);
                    if reference == self.hack {
                        break;
                    }
                }
            }
            if reference != self.hack {
                // Only the legacy detached worker may save an owner stderr
                // tail. Validate that private file and compare the entire
                // public response apart from its per-attempt filename.
                let mut legacy = check(reference);
                let message = legacy["error"]["message"].as_str().unwrap();
                if let Some((summary, path)) = message.split_once("\nOwner stderr: ") {
                    use std::os::unix::fs::MetadataExt;
                    let file = Path::new(path);
                    let dir = file.parent().unwrap();
                    let root = self.root.join("project/.hack/.internal/native-runs");
                    assert!(dir.parent() == Some(root.as_path()));
                    assert!(
                        dir.file_name()
                            .unwrap()
                            .to_str()
                            .unwrap()
                            .starts_with("failed-start-")
                    );
                    assert!(file.file_name().unwrap() == "owner.stderr");
                    assert_eq!(file.canonicalize().unwrap(), file);
                    let saved = file.metadata().unwrap();
                    assert!(saved.is_file() && saved.len() > 0 && saved.mode() & 0o077 == 0);
                    legacy["error"]["message"] = Value::from(summary.to_owned());
                }
                // The legacy post-boot IPC protocol cannot report this
                // readiness error. The Rust caller ran the hook itself and
                // confirmed shutdown before returning the foreground error.
                if code == "E_LIFECYCLE_FAILED" && legacy["error"]["code"] == "E_STARTUP_INCOMPLETE"
                {
                    assert_eq!(
                        legacy,
                        json!({"ok":false,"error":{"code":"E_STARTUP_INCOMPLETE","message":"Native detached startup was not confirmed: the start ended without reporting a result. Run hack ps to see what it left. If hack ps shows a run or retained state of this project, run hack down first, then start again."}})
                    );
                } else {
                    assert!(rust == legacy, "lifecycle response mismatch for {code}");
                }
            }
        }
        let cycle = |binary: &Path| {
            self.hooks("true", "true");
            for args in [
                &["up", "-d", "--json"][..],
                &["up", "-d", "--json"],
                &["restart", "--json"],
            ] {
                let report = self.hook_start(binary, args, true);
                assert_eq!(report["data"]["readiness"], "ready");
                assert_eq!(report["data"]["services"]["started"], json!(["app"]));
                self.expect_events("before\nafter\n");
            }
            self.hook_start(binary, &["down", "--json"], true);
            self.expect_events("before\nafter\n");
            self.quiet();
        };
        cycle(&self.hack);
        if reference != self.hack {
            cycle(reference);
        }
    }

    fn shutdown_hooks(&self) {
        let file = self.root.join("project/.hack/hack.config.json");
        let mut config: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        config["lifecycle"] = json!({"down":{
            "before":["echo stopping >> ../events; if test -f ../hold-stop; then exit 17; fi"],
            "after":["echo stopped >> ../events; if test -f ../fail-after; then exit 23; fi"],
        }});
        fs::write(file, config.to_string()).unwrap();
        fs::write(self.root.join("events"), b"").unwrap();
    }

    fn shutdown_cycle(&self, start: &Path, stop: &Path) {
        self.shutdown_hooks();
        self.hook_start(start, &["up", "-d", "--json"], true);
        self.expect_events("");
        self.listing("running");
        self.hook_start(stop, &["down", "--json"], true);
        self.expect_events("stopping\nstopped\n");
        self.nothing_running();
        self.expect_events("stopping\nstopped\n");
    }

    fn compare_shutdown(&self, reference: Option<&Path>) {
        self.shutdown_cycle(&self.hack, &self.hack);
        if let Some(path) = reference {
            self.shutdown_cycle(path, &self.hack);
            self.shutdown_cycle(&self.hack, path);
        }
        self.shutdown_hooks();
        self.run(&["up", "-d", "--json"]);
        let marker = self.root.join("hold-stop");
        fs::write(&marker, b"").unwrap();
        let before = self.hook_start(&self.hack, &["down", "--json"], false);
        assert_eq!(before["ok"], false);
        self.expect_events("stopping\n");
        self.send_event();
        fs::remove_file(marker).unwrap();
        let marker = self.root.join("fail-after");
        fs::write(&marker, b"").unwrap();
        let after = self.hook_start(&self.hack, &["down", "--json"], false);
        assert_eq!(after["ok"], false);
        self.quiet();
        fs::remove_file(marker).unwrap();
        self.nothing_running();
        self.expect_events("stopping\nstopping\nstopped\n");
        self.shutdown_hooks();
        let mut owner = self.terminal(&["up"]);
        owner.until_within(
            Duration::from_secs(90),
            "project with shutdown hooks",
            |p| p.sent("up in ") && p.sent("native"),
        );
        owner.send(&[3]);
        owner.expect_exit(130);
        self.expect_events("stopping\nstopped\n");
        self.nothing_running();
    }

    pub(super) fn verify_hooks(&self) {
        let path = self.root.join("project/.hack/hack.config.json");
        let original = fs::read(&path).unwrap();
        let reference =
            env::var_os("HACK_TEST_DIRECT_REFERENCE").map(|path| fs::canonicalize(path).unwrap());
        self.compare_hooks(reference.as_deref().unwrap_or(&self.hack));
        self.hooks("echo awaiting-interrupt; exec sleep 60", "true");
        let mut pending = self.terminal(&["up"]);
        pending.until_within(Duration::from_secs(25), "finite host command", |p| {
            p.sent("awaiting-interrupt")
        });
        pending.send(&[3]);
        pending.expect_exit(130);
        self.expect_events("before\n");
        self.nothing_running();
        self.compare_shutdown(reference.as_deref());
        self.verify_processes(reference.as_deref());
        self.verify_helpers(reference.as_deref());
        fs::write(path, original).unwrap();
    }
}
