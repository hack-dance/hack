//! A persistent host process outlives the launcher. A repeat start or an
//! in-place restart must not duplicate it. The readiness rollback must
//! also stop the process, without admitting the normal down commands.
use super::Project;
use serde_json::{Value, json};
use std::{fs, path::Path};

impl Project {
    fn process_events(&self, expected: &str) {
        assert!(
            fs::read(self.root.join("process-events")).unwrap() == expected.as_bytes(),
            "unexpected host process events"
        );
    }

    fn process_cycle(&self, start: &Path, stop: &Path, reject: bool) {
        let external = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        external.set_nonblocking(true).unwrap();
        let port = external.local_addr().unwrap().port();
        let hook = r#"test -z "$HACK_ENV_SECRET_KEY" && test -z "$SVC_ONLY" && test "${#HOST_ONLY}" = 8 || exit 99
trap 'echo terminated >> ../process-events; exit 0' HUP INT TERM
echo worker >> ../process-events
i=0
while test "$i" -lt 90; do i=$((i+1)); sleep 1; done"#;
        let ready = if reject {
            "exit 19"
        } else {
            "echo ready >> ../process-events"
        };
        let config = json!({"name":"lab","dev_host":"lab.hack.local","lifecycle":{
            "runner":"supervisor",
            "processes":[
               {"name":"outside","command":"echo duplicate >> ../process-events; exit 99",
                 "singleton":{"ports":[port],"onConflict":"adopt"}},
               {"name":"watch","command":hook}
            ],
            "up":{"before":["echo started >> ../process-events"],"after":[format!("grep -q worker ../process-events && {ready}")]},
            "down":{"before":["echo stopping >> ../process-events"],"after":["echo stopped >> ../process-events"]}
        }});
        fs::write(
            self.root.join("project/.hack/hack.config.json"),
            config.to_string(),
        )
        .unwrap();
        fs::write(self.root.join("process-events"), b"").unwrap();
        if reject {
            let fresh = self.root.join("unregistered");
            fs::create_dir(&fresh).unwrap();
            let output = self
                .command_at(start, &["up", "-d", "--json"])
                .env("HOME", &fresh)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(1));
            assert!(fresh.join(".hack/lifecycle-supervisors").is_dir());
            let result: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(result["error"]["code"], "E_LIFECYCLE_FAILED");
            self.process_events("started\nworker\nterminated\n");
        } else {
            for args in [
                &["up", "-d", "--json"][..],
                &["up", "-d", "--json"],
                &["restart", "--json"],
            ] {
                let result = self.hook_start(start, args, true);
                assert_eq!(result["data"]["readiness"], "ready");
                self.process_events("started\nworker\nready\n");
            }
            self.hook_start(stop, &["down", "--json"], true);
            self.process_events("started\nworker\nready\nstopping\nterminated\nstopped\n");
        }
        self.nothing_running();
        assert_eq!(
            external.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        let log = fs::read_to_string(self.root.join("project/.hack/.internal/lifecycle/lab.log"))
            .unwrap();
        assert!(log.contains(&format!("adopted existing listeners on :{port}.")));
        let path = self
            .root
            .join("project/.hack/.internal/lifecycle/state.json");
        if path.try_exists().unwrap() {
            let saved: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            assert!(saved["entries"].as_array().unwrap().is_empty());
        }
    }

    pub(super) fn verify_processes(&self, reference: Option<&Path>) {
        let file = self.root.join("project/.hack/hack.env.default.yaml");
        assert!(!file.try_exists().unwrap());
        let values = json!({"version":1,"environment":"default","secretsprovider":"project_key",
            "values":{"global":{"HOST_ONLY":"host-value"},"host":{"HOST_ONLY":"override"},"app":{"SVC_ONLY":"app-value"}}});
        fs::write(&file, values.to_string()).unwrap();
        self.process_cycle(&self.hack, &self.hack, true);
        self.process_cycle(&self.hack, &self.hack, false);
        if let Some(other) = reference {
            self.process_cycle(&self.hack, other, false);
            self.process_cycle(other, &self.hack, false);
        }
        fs::remove_file(&file).unwrap();
    }
}
