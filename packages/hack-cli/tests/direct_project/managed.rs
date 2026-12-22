//! Installed regressions for the detached worker's restricted environment.
use super::Project;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::json;
use std::{fs, io::Write, process::Stdio};
use zeroize::Zeroizing;

impl Project {
    pub(super) fn managed_shutdown(&self) {
        let synthetic = || {
            let mut bytes = Zeroizing::new([0; 32]);
            getrandom::fill(bytes.as_mut()).unwrap();
            Zeroizing::new(URL_SAFE_NO_PAD.encode(bytes.as_slice()))
        };
        let key = Zeroizing::new(format!("hack-env-key-v2:{}", synthetic().as_str()));
        let service = synthetic();
        let global = synthetic();
        let host = Zeroizing::new(format!("{}x", synthetic().as_str()));
        let sealed = |args: &[&str]| {
            let mut cmd = self.command(args);
            cmd.env("HACK_ENV_SECRET_KEY", key.as_str());
            cmd
        };
        let check = |out: &std::process::Output| {
            for marker in [&key, &service, &global, &host] {
                for stream in [&out.stdout, &out.stderr] {
                    assert!(
                        !stream
                            .windows(marker.len())
                            .any(|part| part == marker.as_bytes()),
                        "unexpected managed output"
                    );
                }
            }
        };
        for scope in ["app", "global", "host"] {
            let from_service = scope == "app";
            let add = if from_service {
                "DEMO_SERVICE"
            } else {
                "DEMO_GLOBAL"
            };
            let input = match scope {
                "app" => &service,
                "host" => &host,
                _ => &global,
            };
            let mut add = sealed(&[
                "env",
                "add",
                add,
                "--secret",
                "--value-stdin",
                "--key-env",
                "HACK_ENV_SECRET_KEY",
                "--env",
                "default",
            ]);
            if scope != "global" {
                add.args(["--service", scope]);
            }
            let mut child = add
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            writeln!(child.stdin.take().unwrap(), "{}", input.as_str()).unwrap();
            let saved = child.wait_with_output().unwrap();
            check(&saved);
            assert!(saved.status.success(), "could not create encrypted fixture");
            let length = if from_service { 0 } else { input.len() };
            let hook = |phase: &str| {
                format!(
                    r#"test -z "${{HACK_ENV_SECRET_KEY+x}}" && test -z "${{DEMO_SERVICE+x}}" && test "${{#DEMO_GLOBAL}}" -eq {length} && echo {phase} >> ../events"#
                )
            };
            let config = json!({"name":"lab","dev_host":"lab.hack.local","lifecycle":{
              "up":{"before":[hook("starting")]},
              "down":{"before":[hook("stopping")],"after":[hook("stopped")]}
            }});
            fs::write(
                self.root.join("project/.hack/hack.config.json"),
                config.to_string(),
            )
            .unwrap();
            let events = self.root.join("events");
            fs::write(&events, b"").unwrap();
            let started = sealed(&["up", "-d", "--json"]).output().unwrap();
            let observed = started.status.success().then(|| {
                sealed(&[
                    "exec",
                    "app",
                    "--",
                    "sh",
                    "-c",
                    r#"test -n "$DEMO_SERVICE" && test -z "${HACK_ENV_SECRET_KEY+x}""#,
                ])
                .output()
            });
            let unkeyed = self.command(&["down", "--json"]).output().unwrap();
            let unchanged = fs::read(&events);
            let needs_key = self.standard || !from_service;
            let live = needs_key.then(|| sealed(&["ps", "--json"]).output());
            let stopped = sealed(&["down", "--json"]).output().unwrap();
            check(&unkeyed);
            assert_eq!(unkeyed.status.code(), Some(i32::from(needs_key)));
            if needs_key {
                let reply: serde_json::Value = serde_json::from_slice(&unkeyed.stdout).unwrap();
                assert!(
                    reply["error"]["code"]
                        == if self.standard {
                            "E_COMPOSE_FAILED"
                        } else {
                            "E_UNEXPECTED"
                        }
                );
            }
            if let Some(live) = live {
                assert!(unchanged.unwrap() == b"starting\n");
                let live = live.unwrap();
                check(&live);
                assert!(live.status.success());
                let report: serde_json::Value = serde_json::from_slice(&live.stdout).unwrap();
                assert!(
                    report["data"]["status"] == "observed"
                        && report["data"]["readiness"] == "ready"
                );
            }
            check(&started);
            check(&stopped);
            self.quiet();
            assert!(
                started.status.success(),
                "encrypted launch, service only = {from_service}"
            );
            assert!(
                stopped.status.success(),
                "encrypted shutdown, service only = {from_service}"
            );
            let observed = observed.unwrap().unwrap();
            check(&observed);
            assert!(observed.status.success());
            assert!(fs::read(events).unwrap() == b"starting\nstopping\nstopped\n");
        }
    }
}
