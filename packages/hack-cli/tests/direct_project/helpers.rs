//! An actual helper process with a private identity and a bounded lifetime.
use super::{Project, helper::respond, installed_assets};
use serde_json::{Value, json};
use std::{
    env, fs,
    net::{Ipv4Addr, TcpListener},
    os::unix::fs::MetadataExt,
    path::Path,
    thread::sleep,
    time::{Duration, Instant},
};

const HELPER: &str = "direct-preview";
const ORIGIN: &str = "preview-host-marker";

#[test]
fn serve() {
    if env::var("PREVIEW_SOURCE").as_deref() != Ok(ORIGIN) {
        return;
    }
    let port: u16 = env::var("PREVIEW_PORT").unwrap().parse().unwrap();
    assert!(env::var_os("SVC_ONLY").is_none());
    assert!(env::var_os("HACK_ENV_SECRET_KEY").is_none());
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap();
    listener.set_nonblocking(true).unwrap();
    use std::io::Write;
    writeln!(
        fs::OpenOptions::new()
            .append(true)
            .open("../helper-events")
            .unwrap(),
        "helper"
    )
    .unwrap();
    let until = Instant::now() + Duration::from_secs(80);
    while Instant::now() < until && Path::new(".hack").is_dir() {
        if let Ok((mut socket, _)) = listener.accept() {
            respond(&mut socket, HELPER, ORIGIN, std::process::id());
        }
        sleep(Duration::from_millis(10));
    }
}

#[derive(Debug, PartialEq)]
enum Cycle {
    Rollback,
    Active,
    Candidate,
    Retry,
    Handoff,
}

#[test]
#[ignore = "requires distinct installed Direct VM frontends and a lifecycle supervisor"]
fn installed_helper_recovery() {
    assert_eq!((env::consts::OS, env::consts::ARCH), ("macos", "aarch64"));
    let project = Project::create();
    let reference = project.reference().expect("TypeScript CLI path");
    // Warm the image cache before starting the bounded helper process.
    project.run(&["pull", "--json"]);
    project.quiet();
    project.helper_cycle(&project.hack, &reference, Cycle::Handoff);
    project.helper_cycle(&reference, &project.hack, Cycle::Handoff);
}

#[test]
#[ignore = "requires an isolated Apple Silicon installation and access to the fixture registry"]
fn installed_shared_helper_lifecycle() {
    assert_eq!((env::consts::OS, env::consts::ARCH), ("macos", "aarch64"));
    let project = Project::create();
    project.run(&["pull", "--json"]);
    project.quiet();
    project.verify_helpers(None);
}

impl Project {
    fn helper_cycle(&self, start: &Path, stop: &Path, kind: Cycle) {
        let reject = kind == Cycle::Rollback;
        let candidate = kind == Cycle::Candidate;
        let home = if candidate {
            use std::os::unix::fs::DirBuilderExt;
            let home = self.root.join("next");
            fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
            home
        } else {
            self.root.join("home/.hack")
        };
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let claim = home.join(format!(
            "shared-helpers/{HELPER}-{port}/{HELPER}.claim.json"
        ));
        assert!(!claim.try_exists().unwrap());
        let file = self.root.join("project/.hack/hack.env.default.yaml");
        assert!(!file.try_exists().unwrap());
        let values = json!({"version":1,"environment":"default","secretsprovider":"project_key",
            "values":{"global":{"PREVIEW_SOURCE":"preview-base"},"host":{"PREVIEW_SOURCE":ORIGIN,"PREVIEW_PORT":port.to_string()},"app":{"SVC_ONLY":"app-value"}}});
        fs::write(&file, values.to_string()).unwrap();
        let ready = if reject {
            "exit 19"
        } else {
            "echo ready >> ../helper-events"
        };
        let config = json!({"name":"lab","dev_host":"lab.hack.local","lifecycle":{
           "runner":"supervisor",
           "sharedHelpers":[{"name":HELPER,"port":port,"upstreamEnv":"PREVIEW_SOURCE",
               "command":[env::current_exe().unwrap(),"--exact","helpers::serve","--nocapture"],
               "env":["PREVIEW_PORT","PREVIEW_SOURCE"],"identityPath":"/ready","readyTimeoutMs":8000}],
           "up":{"before":["echo preparing >> ../helper-events"],"after":[ready]},
           "down":{"before":["echo stopping >> ../helper-events"],"after":["echo stopped >> ../helper-events"]}
        }});
        fs::write(
            self.root.join("project/.hack/hack.config.json"),
            config.to_string(),
        )
        .unwrap();
        let events = self.root.join("helper-events");
        fs::write(&events, b"").unwrap();
        let assert_events = |expected: &str| {
            assert!(
                fs::read(&events).unwrap() == expected.as_bytes(),
                "unexpected helper order"
            )
        };
        let run = |binary: &Path, args: &[&str], ok: bool| {
            let mut command = self.command_at(binary, args);
            if candidate {
                command
                    .env_remove("HACK_NATIVE_HOME")
                    .env_remove("HACK_RUNTIME_BACKEND")
                    .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
                    .env("HACK_CANDIDATE_DEFAULT", "native")
                    .env("HACK_CANDIDATE_CLI_HOME", &home)
                    .env("HACK_CANDIDATE_NATIVE_HOME", self.root.join("n"))
                    .env(
                        "HACK_NATIVE_BINARY",
                        installed_assets(binary).join("native/hack-native"),
                    );
            }
            let out = command.output().unwrap();
            // Keep failure evidence specific without echoing the response,
            // which can contain project input or helper diagnostics.
            if out.status.code() != Some(if ok { 0 } else { 1 }) {
                let data = serde_json::from_slice::<Value>(&out.stdout).unwrap_or(Value::Null);
                let message = data["error"]["message"].as_str().unwrap_or("");
                let phase = [
                    "shared helper",
                    "lifecycle process",
                    "after hook",
                    "before hook",
                    "inputs changed",
                    "hook completion",
                ]
                .into_iter()
                .find(|s| message.contains(s))
                .unwrap_or("other");
                let instances = home.join("shared-helpers/.instances");
                panic!(
                    "helper {} {kind:?} failed ({:?}, {phase}, reference={}, claim={}, ledger={}, operation={})",
                    args[0],
                    out.status.code(),
                    binary != self.hack,
                    claim.is_file(),
                    instances.join("lab.acquired.json").is_file(),
                    instances.join("lab.operation").is_file()
                );
            }
            for bytes in [&out.stdout, &out.stderr] {
                let text = String::from_utf8_lossy(bytes);
                assert!(
                    !text.contains(ORIGIN)
                        && !text.contains("preview-base")
                        && !text.contains("app-value")
                );
            }
            serde_json::from_slice::<Value>(&out.stdout).unwrap()
        };
        if candidate {
            for marker in ["offline", "conflict"] {
                let path = self.root.join("home").join(marker);
                assert!(!path.try_exists().unwrap());
                fs::write(&path, b"").unwrap();
                let refused = run(start, &["up", "-d", "--json"], false);
                fs::remove_file(path).unwrap();
                assert_eq!(refused["error"]["code"], "E_COMPOSE_FAILED");
                assert_events("");
                assert!(!claim.try_exists().unwrap());
                self.quiet();
            }
        }
        let response = run(start, &["up", "-d", "--json"], !reject);
        if reject {
            assert_eq!(response["error"]["code"], "E_LIFECYCLE_FAILED");
            assert_events("preparing\nhelper\n");
        } else {
            assert_eq!(response["data"]["readiness"], "ready");
            assert!(claim.is_file());
            assert_events("preparing\nhelper\nready\n");
            run(start, &["restart", "--json"], true);
            assert!(claim.is_file());
            assert_events("preparing\nhelper\nready\n");
            if matches!(kind, Cycle::Retry | Cycle::Handoff) {
                // A second link makes the test claim unsafe to change. The
                // guest must stop before this release error is reported.
                let instance = home.join("shared-helpers/.instances");
                let marker = instance.join("lab.operation");
                let ledger = instance.join("lab.acquired.json");
                let claims = fs::read(&ledger).unwrap();
                let original = fs::File::open(&claim).unwrap();
                let identity = original.metadata().unwrap();
                let contents = fs::read(&claim).unwrap();
                let link = self.root.join("ambiguous-claim");
                fs::hard_link(&claim, &link).unwrap();
                let out = self.command_at(stop, &["down", "--json"]).output().unwrap();
                fs::remove_file(link).unwrap();
                assert_eq!(out.status.code(), Some(1));
                let result: Value = serde_json::from_slice(&out.stdout).unwrap();
                assert_eq!(result["error"]["code"], "E_LIFECYCLE_FAILED");
                self.quiet();
                let retained = claim.metadata().unwrap();
                assert_eq!(
                    (retained.dev(), retained.ino()),
                    (identity.dev(), identity.ino())
                );
                assert!(
                    fs::read(&claim).unwrap() == contents,
                    "helper claim changed"
                );
                drop(original);
                assert!(TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_err());
                assert_events("preparing\nhelper\nready\nstopping\n");

                assert!(
                    fs::read_to_string(&marker)
                        .unwrap()
                        .starts_with("stopping:direct-v1:")
                );
                assert!(
                    fs::read(&ledger).unwrap() == claims,
                    "acquired helpers changed"
                );
                assert_eq!(self.observe()["data"]["status"], "not_started");
                let retry = if kind == Cycle::Handoff { start } else { stop };
                let released = run(retry, &["down", "--json"], true);
                assert_eq!(released["status"], "not_started");
                assert!(!marker.try_exists().unwrap() && !ledger.try_exists().unwrap());
                assert_events("preparing\nhelper\nready\nstopping\n");
            } else {
                run(stop, &["down", "--json"], true);
                assert_events("preparing\nhelper\nready\nstopping\nstopped\n");
            }
        }
        assert!(!claim.try_exists().unwrap());
        assert!(TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok());
        self.nothing_running();
        if matches!(kind, Cycle::Retry | Cycle::Handoff) {
            assert_events("preparing\nhelper\nready\nstopping\n");
        }
        fs::remove_file(file).unwrap();
    }

    pub(super) fn verify_helpers(&self, reference: Option<&Path>) {
        self.helper_cycle(&self.hack, &self.hack, Cycle::Rollback);
        self.helper_cycle(&self.hack, &self.hack, Cycle::Active);
        self.helper_cycle(&self.hack, &self.hack, Cycle::Candidate);
        self.helper_cycle(&self.hack, &self.hack, Cycle::Retry);
        if let Some(other) = reference {
            self.helper_cycle(&self.hack, other, Cycle::Active);
            self.helper_cycle(other, &self.hack, Cycle::Active);
            self.helper_cycle(other, &self.hack, Cycle::Retry);
        }
    }
}
