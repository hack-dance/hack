//! Copy status is a read-only snapshot. Neither a stale registration nor
//! a shared Compose project name is enough to attribute a running service.
mod common;

use common::Fixture;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Output,
};

struct Copies {
    f: Fixture,
    main: PathBuf,
    peer: PathBuf,
    registry: Vec<u8>,
}
impl Copies {
    fn new() -> Self {
        let f = Fixture::new();
        let main = f.path.join("primary");
        let peer = f.path.join("linked");
        for root in [&main, &peer] {
            fs::create_dir_all(root.join(".hack")).unwrap();
            fs::write(
                root.join(".hack/hack.config.json"),
                br#"{"name":"sample","dev_host":"sample.hack.local"}"#,
            )
            .unwrap();
            fs::write(root.join(".hack/docker-compose.yml"),"name: shared\nservices:\n  web:\n    image: example\n    labels: {caddy: sample.hack.local}\n").unwrap();
        }
        f.script("git",r#"
printf 'worktree %s\nbranch refs/heads/main\n\nworktree %s\nbranch refs/heads/fix/ui\n\n' "$HOME/primary" "$HOME/linked"
"#);
        f.script(
            "docker",
            r#"
echo "$*" >> "$HOME/inventory.calls"
test "$*" = "ps -a --no-trunc --filter label=com.docker.compose.project --format json"
cat "$HOME/rows"
"#,
        );
        f.script(
            "hack-cli-compat",
            r#"echo transfer >> "$HOME/unexpected";exit 64"#,
        );
        f.script(
            "unavailable-native",
            r#"echo native >> "$HOME/unexpected";exit 17"#,
        );
        let time = "2026-01-01T00:00:00.000Z";
        let registry=serde_json::to_vec(&json!({"version":1,"projects":[{
            "id":"sample-id","name":"sample","repoRoot":main,"projectDir":main.join(".hack"),"projectDirName":".hack","createdAt":time,
            "worktrees":[{"path":peer,"branch":"stale","lastSeenAt":time}]
        }]})).unwrap();
        fs::write(f.path.join(".hack/projects.json"), &registry).unwrap();
        Self {
            f,
            main,
            peer,
            registry,
        }
    }
    fn run(&self, binary: &Path, engine: &str, options: &[&str]) -> Output {
        let mut command = if binary == self.f.binary {
            self.f.cmd()
        } else {
            self.f.command_at(binary)
        };
        let out = command
            .env("HACK_RUNTIME_BACKEND", engine)
            .env(
                "DOCKER_HOST",
                format!("unix://{}/missing.sock", self.f.path.display()),
            )
            .env("HACK_NATIVE_HOME", self.f.path.join("candidate"))
            .env("HACK_NATIVE_BINARY", self.f.path.join("unavailable-native"))
            .env("HACK_NO_INTERACTIVE", "1")
            .args(["ps", "--copies", "--project=sample"])
            .args(options)
            .output()
            .unwrap();
        assert!(!self.f.path.join("unexpected").exists());
        assert_eq!(
            self.registry,
            fs::read(self.f.path.join(".hack/projects.json")).unwrap()
        );
        out
    }
}
fn document(out: Output) -> Value {
    assert!(out.status.success(), "{out:?}");
    assert!(out.stderr.is_empty());
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["ok"], true);
    doc["data"].clone()
}
fn service(root: &Path, name: &str, state: &str, status: &str) -> Value {
    json!({"ID":"a".repeat(64),"State":state,"Status":status,
        "Labels":format!("com.docker.compose.project={name},com.docker.compose.service=web,com.docker.compose.project.working_dir={}/.hack",root.display())})
}
fn compare(reference: Option<&Path>) {
    let c = Copies::new();
    let members = [
        service(&c.main, "shared", "running", "Up 5 seconds (healthy)"),
        service(
            &c.main,
            "shared--fix-ui",
            "exited",
            "Exited (7) 2 seconds ago",
        ),
        service(
            &c.peer,
            "shared--fix-ui",
            "running",
            "Up 2 seconds (health: starting)",
        ),
        service(&c.f.path, "shared", "exited", "Exited (8) 2 seconds ago"),
    ];
    fs::write(
        c.f.path.join("rows"),
        members
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n",
    )
    .unwrap();
    let run = |bin: &Path| document(c.run(bin, "compose", &["--json"]));
    let data = run(&c.f.binary);
    assert_eq!(data["project"], "sample");
    assert_eq!(data["observation"], json!({"ok":true,"code":null}));
    let copies = data["copies"].as_array().unwrap();
    assert_eq!(copies.len(), 3);
    assert_eq!(copies[0]["state"], "healthy");
    assert_eq!(copies[1]["checkout"]["root"], c.main.to_str().unwrap());
    assert_eq!(copies[1]["state"], "exited (7)");
    assert_eq!(copies[2]["checkout"]["root"], c.peer.to_str().unwrap());
    assert_eq!(copies[2]["branch"], "fix/ui");
    assert_eq!(copies[2]["state"], "starting");
    assert_eq!(copies[2]["address"], "https://fix-ui.sample.hack.local");
    assert_eq!(
        fs::read_to_string(c.f.path.join("inventory.calls"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    if let Some(binary) = reference {
        assert_eq!(data, run(binary));
        let actual = c.run(&c.f.binary, "compose", &[]);
        let reference = c.run(binary, "compose", &[]);
        assert_eq!(actual.status.code(), reference.status.code());
        assert_eq!(
            String::from_utf8(actual.stdout).unwrap(),
            String::from_utf8(reference.stdout).unwrap()
        );
        assert_eq!(actual.stderr, reference.stderr);
        for option in ["--branch=red", "--profile=x", "--wide", "--timings"] {
            let args = ["--json", option];
            let actual = c.run(&c.f.binary, "compose", &args);
            let reference = c.run(binary, "compose", &args);
            assert_eq!(actual.status.code(), reference.status.code());
            assert_eq!(actual.stdout, reference.stdout);
            assert_eq!(actual.stderr, reference.stderr);
        }
    }
}
#[test]
fn a_single_inventory_keeps_worktrees_and_services_separate() {
    compare(None)
}
#[test]
#[ignore = "requires a compiled TypeScript CLI"]
fn copies_agree_with_the_reference_for_shared_project_names() {
    compare(Some(Path::new(
        &std::env::var_os("HACK_CLI_REFERENCE").unwrap(),
    )))
}
#[test]
fn incomplete_status_keeps_the_rows_and_never_probes_a_second_backend() {
    let c = Copies::new();
    c.f.script(
        "docker",
        r#"echo docker >> "$HOME/inventory.calls";exit 124"#,
    );
    let data = document(c.run(&c.f.binary, "compose", &["--json"]));
    assert_eq!(data["observation"], json!({"ok":false,"code":"E_TIMEOUT"}));
    assert_eq!(data["copies"].as_array().unwrap().len(), 2);
    let native = document(c.run(&c.f.binary, "native", &["--json"]));
    assert_eq!(native["copies"][1]["instance"], "fix-ui");
    assert_eq!(native["copies"][1]["state"], "unknown");
    assert_eq!(
        fs::read_to_string(c.f.path.join("inventory.calls")).unwrap(),
        "docker\n"
    );
    for flag in ["--wide", "--profile=web", "--branch=feature"] {
        let out = c.run(&c.f.binary, "compose", &["--json", flag]);
        assert!(!out.status.success());
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(doc.to_string().contains("--copies cannot be combined"));
    }
    assert_eq!(
        fs::read_to_string(c.f.path.join("inventory.calls")).unwrap(),
        "docker\n"
    );
}
