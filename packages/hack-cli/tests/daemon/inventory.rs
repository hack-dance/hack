//! Talk to a real foreground Rust server. Docker and tmux are inert fixtures.
//! A healthy socket alone does not prove that Desktop can read the registry.
use super::{Fixture, Home, Value, fs, json, listing_setup};
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    process::{Child, Stdio},
    thread,
    time::{Duration, Instant},
};

#[path = "../common/repository.rs"]
mod repository;

struct Server(Child);

impl Server {
    fn start(f: &Fixture, h: &Home, backend: &str) -> Self {
        f.script("tmux", "exit 1");
        f.script(
            "native-probe",
            r#"echo called >> "$HACK_HOME/probe"; exit 9"#,
        );
        Self::launch(
            h,
            h.command(f, &f.binary, &["start", "--foreground"])
                .env("HACK_RUNTIME_BACKEND", backend)
                .env("HACK_NATIVE_BINARY", f.path.join("native-probe")),
        )
    }

    fn launch(h: &Home, command: &mut std::process::Command) -> Self {
        let child = command
            .env("HACK_LAUNCHD_DISABLE", "1")
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let mut server = Self(child);
        let until = Instant::now() + Duration::from_secs(10);
        while !h.socket().exists() {
            assert!(server.0.try_wait().unwrap().is_none(), "hackd exited");
            assert!(Instant::now() < until, "no socket");
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(server.get(h, "/v1/status", 200)["pid"], server.0.id());
        server
    }

    fn get(&self, h: &Home, path: &str, code: u16) -> Value {
        let mut socket = UnixStream::connect(h.socket()).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        write!(
            socket,
            "GET {path} HTTP/1.1\r\nHost: hackd\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut raw = String::new();
        socket.read_to_string(&mut raw).unwrap();
        let (headers, body) = raw.split_once("\r\n\r\n").unwrap();
        assert!(
            headers.starts_with(&format!("HTTP/1.1 {code} ")),
            "{path}: {raw}"
        );
        serde_json::from_str(body).unwrap()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            // Only this test's unreaped, foreground child.
            unsafe { libc::kill(self.0.id() as i32, libc::SIGTERM) };
            let until = Instant::now() + Duration::from_secs(5);
            while Instant::now() < until {
                if !matches!(self.0.try_wait(), Ok(None)) {
                    return;
                }
                thread::sleep(Duration::from_millis(20));
            }
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

#[test]
fn foreground_candidate_reads_the_registry_that_owns_its_socket() {
    let (f, channel, _) = listing_setup();
    let caller = Home::new();
    let registry = channel.0.join("projects.json");
    let saved = fs::read(&registry).unwrap();
    let other = caller.0.join("projects.json");
    let empty = br#"{"version":1,"projects":[]}"#;
    fs::write(&other, empty).unwrap();
    let native = channel.0.join("native");
    fs::create_dir(&native).unwrap();
    f.script("tmux", "exit 1");
    f.script("native-probe", "exit 9");
    let server = Server::launch(
        &channel,
        caller
            .command(&f, &f.binary, &["start", "--foreground"])
            .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
            .env("HACK_CANDIDATE_DEFAULT", "native")
            .env("HACK_CANDIDATE_CLI_HOME", &channel.0)
            .env("HACK_CANDIDATE_NATIVE_HOME", &native)
            .env("HACK_NATIVE_BINARY", f.path.join("native-probe"))
            .env("HACK_GLOBAL_CONFIG_PATH", caller.0.join("hack.config.json"))
            .env("HACK_DAEMON_DISABLE_DOCKER_EVENTS", "1"),
    );
    for route in ["/v1/projects", "/v1/projects?summary=true"] {
        let response = server.get(&channel, route, 200);
        let rows = response["projects"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{route}");
        assert_eq!(rows[0]["name"], "dashboard");
        assert_eq!(rows[0]["backend"], "native");
    }
    assert!(!caller.dir().exists());
    assert_eq!(fs::read(&registry).unwrap(), saved);
    assert_eq!(fs::read(&other).unwrap(), empty);
    assert!(!f.path.join("transfers").exists());
}

#[test]
fn native_inventory_survives_registration_without_borrowing_docker_health() {
    let (f, h, _) = listing_setup();
    let registry = h.0.join("projects.json");
    let saved = fs::read(&registry).unwrap();
    fs::write(&registry, br#"{"version":1,"projects":[]}"#).unwrap();
    let server = Server::start(&f, &h, "native");
    let before = server.get(&h, "/v1/projects", 200);
    assert_eq!(before["projects"], json!([]));
    fs::write(&registry, &saved).unwrap();
    for route in ["/v1/projects", "/v1/projects?summary=true&filter=dashboard"] {
        let after = server.get(&h, route, 200);
        assert_eq!(after["runtime_ok"], true);
        assert_ne!(after["state_token"], before["state_token"]);
        let row = &after["projects"][0];
        assert_eq!(row["backend"], "native");
        assert_eq!(row["status"], "unknown");
        assert_eq!(row["state"], "unknown");
        assert_eq!(row["name"], "dashboard");
    }
    assert!(!h.0.join("probe").exists());
    assert_eq!(fs::read(&registry).unwrap(), saved);
    fs::rename(f.path.join(".hack"), f.path.join("moved")).unwrap();
    let missing = server.get(&h, "/v1/projects", 200);
    assert_eq!(missing["projects"][0]["status"], "missing");
    assert!(!f.path.join("transfers").exists());
}

#[test]
fn an_unobserved_native_row_needs_the_invoking_clis_own_observation() {
    let (f, h, mut doc) = listing_setup();
    let row = &mut doc["projects"][0];
    row["backend"] = json!("native");
    row["engine"] = json!("native");
    row["status"] = json!("unknown");
    row["runtime_status"] = json!("unknown");
    row["runtime"] = Value::Null;
    let data = super::projects_reply_with_env(
        &f,
        &h,
        &f.binary,
        env!("HACK_CLI_VERSION"),
        &["projects", "--timings"],
        &doc,
        &[("HACK_RUNTIME_BACKEND", "native")],
    );
    assert_ne!(data["generated_at"], "cached");
    assert_eq!(data["projects"][0]["engine"], "native");
    assert_eq!(data["projects"][0]["status"], "unknown");
    assert!(!f.path.join("transfers").exists());
}

fn linked_pair(f: &Fixture) -> (std::path::PathBuf, std::path::PathBuf) {
    let primary = f.path.join("primary");
    let linked = f.path.join("linked");
    fs::create_dir(&primary).unwrap();
    repository::git(&primary, &["init", "-q", "-b", "main"]);
    repository::git(
        &primary,
        &["commit", "-q", "--allow-empty", "-m", "initial"],
    );
    repository::git(
        &primary,
        &["worktree", "add", "-q", "-b", "dev", "../linked"],
    );
    for root in [&primary, &linked] {
        let dir = root.join(".hack");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("hack.config.json"), r#"{"name":"second"}"#).unwrap();
        fs::write(
            dir.join("docker-compose.yml"),
            "name: second\nservices:\n  app: {image: scratch}\n",
        )
        .unwrap();
    }
    (primary, linked)
}

#[test]
fn linked_root_keeps_the_main_address_separate_from_its_automatic_branch() {
    let (f, h, _) = listing_setup();
    let (primary, linked) = linked_pair(&f);
    let registry = h.0.join("projects.json");
    let mut data: Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
    data["projects"].as_array_mut().unwrap().push(json!({
        "name":"second","id":"p2","createdAt":"2026-01-01T00:00:00Z",
        "repoRoot":linked,"projectDir":linked.join(".hack"),"projectDirName":".hack"
    }));
    let saved = data.to_string();
    fs::write(&registry, &saved).unwrap();
    let server = Server::start(&f, &h, "compose");
    let get = || server.get(&h, "/v1/projects", 200)["projects"][1].clone();
    let row = get();
    assert_eq!(row["repo_root"], json!(linked));
    assert_eq!(row["compose_project"], "second");
    assert_eq!(row["compose_auto_branch"], "dev");
    let copies = row["branch_copies"].as_array().unwrap();
    assert_eq!(copies.len(), 1);
    assert_eq!(copies[0]["compose_project"], "second--dev");
    assert_eq!(copies[0]["branch"], "dev");
    assert_eq!(copies[0]["checkout"]["root"], json!(linked));
    assert_ne!(copies[0]["checkout"]["root"], json!(primary));
    repository::git(&linked, &["branch", "-m", "new-target"]);
    let moved = get();
    assert_eq!(moved["compose_auto_branch"], "new-target");
    assert_eq!(
        moved["branch_copies"][0]["compose_project"],
        "second--new-target"
    );
    // Two different branch names can map to the same Compose suffix.
    repository::git(&primary, &["branch", "-m", "new/target"]);
    let ambiguous = get();
    assert_eq!(ambiguous["compose_project_unresolved"], true);
    assert!(ambiguous.get("compose_auto_branch").is_none());
    assert_eq!(ambiguous["branch_copies"], json!([]));
    repository::git(&primary, &["branch", "-m", "main"]);
    assert_eq!(get()["compose_auto_branch"], "new-target");
    repository::git(&linked, &["checkout", "-q", "--detach"]);
    let detached = server.get(&h, "/v1/projects", 200);
    assert_eq!(detached["projects"][0]["name"], "dashboard");
    let detached = &detached["projects"][1];
    assert_eq!(detached["compose_project_unresolved"], true);
    assert!(detached.get("compose_auto_branch").is_none());
    assert_eq!(detached["branch_copies"], json!([]));
    fs::write(
        linked.join(".hack/hack.config.json"),
        r#"{"name":"second","worktree":{"auto_branch":false}}"#,
    )
    .unwrap();
    let manual = get();
    assert!(manual.get("compose_auto_branch").is_none());
    assert_eq!(manual["branch_copies"], json!([]));
    assert_eq!(manual["compose_project"], "second");
    fs::write(linked.join(".git"), "gitdir: ../other\n").unwrap();
    assert_eq!(
        server.get(&h, "/v1/projects", 503)["error"],
        "inventory_unavailable"
    );
    assert_eq!(fs::read_to_string(&registry).unwrap(), saved);
    assert!(!f.path.join("transfers").exists());
}

#[test]
fn linked_registry_entries_do_not_hide_unrelated_projects_or_relax_ownership() {
    let (f, h, _) = listing_setup();
    let registry = h.0.join("projects.json");
    let mut data: Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
    let (primary, linked) = linked_pair(&f);
    data["projects"].as_array_mut().unwrap().push(json!({
        "name":"second","id":"p2","createdAt":"2026-01-01T00:00:00Z",
        "repoRoot":primary,"projectDir":primary.join(".hack"),"projectDirName":".hack",
        "worktrees":[{"path":linked,"branch":"dev","lastSeenAt":"2026-01-02T00:00:00Z"}]
    }));
    fs::write(&registry, data.to_string()).unwrap();
    let server = Server::start(&f, &h, "compose");
    let after = server.get(&h, "/v1/projects", 200);
    let rows = after["projects"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["name"], "dashboard");
    assert_eq!(rows[1]["worktrees"][0]["path"], json!(linked));
    assert_eq!(rows[1]["backend"], "compose");
    data["projects"][1]["projectDir"] = json!(f.path.join(".hack"));
    fs::write(&registry, data.to_string()).unwrap();
    let unavailable = server.get(&h, "/v1/projects", 503);
    assert_eq!(unavailable["error"], "inventory_unavailable");
    assert_eq!(
        server.get(&h, "/v1/projects?filter=dashboard", 200)["projects"][0]["name"],
        "dashboard"
    );
    assert!(!f.path.join("transfers").exists());
}
