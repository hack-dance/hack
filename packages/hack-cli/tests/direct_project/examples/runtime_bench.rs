//! The API answers GET / with 404. The web service depends on it starting.
use super::*;

const NAME: &str = "hack-runtime-bench";
const WEB: &str = "hack-runtime-bench.hack";
const API: &str = "api.hack-runtime-bench.hack";

fn probe(project: &Project, phase: &str, marker: &str, write: bool) -> String {
    let client = project.frontend.as_ref().unwrap();
    // Only one attempt. A retry here could hide a premature readiness report.
    let started = std::time::Instant::now();
    assert_eq!(client.request(project, WEB, "/token", None), b"initial");
    eprintln!(
        "{NAME} {phase} first_https_ms={}",
        started.elapsed().as_millis()
    );
    let json = |host, path, body| {
        serde_json::from_slice::<Value>(&client.request(project, host, path, body)).unwrap()
    };
    assert_eq!(json(API, "/health", None)["ok"], true);
    assert_eq!(json(WEB, "/api-health", None)["ok"], true);
    if write {
        assert_eq!(json(API, "/mark", Some(marker))["hits"], 1);
    }
    assert_eq!(
        json(API, "/marks", None)["marks"],
        serde_json::json!([marker])
    );
    confirmed_boot(project, NAME)
}

#[test]
#[ignore = "requires an isolated Apple Silicon installation, registry access and pinned Caddy"]
fn installed_inferred_route() {
    assert_eq!((env::consts::OS, env::consts::ARCH), ("macos", "aarch64"));
    let mut project = Project::configured(NAME, |root| {
        fixture::copy_files(
            "scripts/fixtures/runtime-bench",
            root,
            &[
                ".hack/docker-compose.yml",
                ".hack/hack.config.json",
                "api/server.ts",
                "web/dev.ts",
                "web/src/token.ts",
                "web/watched/token.txt",
                "web/package.json",
                "web/bun.lock",
            ],
        );
    });
    project.frontend = Some(authored::Frontend::selected().expect("verified Caddy"));
    let marker = format!("{:032x}", std::process::id());
    timed(&project, NAME, "cold", &["up", "-d", "--wait", "--json"]);
    let boot = probe(&project, "cold", &marker, true);
    timed(&project, NAME, "repeat", &["up", "-d", "--json"]);
    assert!(probe(&project, "repeat", &marker, false) == boot);
    // PING can succeed even when Redis cannot save to its image-owned
    // working directory. Require the shutdown snapshot without forcing SAVE.
    let redis = |args: &[&str]| {
        let mut cmd = vec!["exec", "cache", "--", "redis-cli", "--raw"];
        cmd.extend_from_slice(args);
        project.run(&cmd)
    };
    assert!(redis(&["SET", "shutdown-marker", &marker]) == b"OK\n");
    timed(&project, NAME, "restart", &["restart", "--json"]);
    assert!(probe(&project, "restart", &marker, false) == boot);
    assert!(redis(&["GET", "shutdown-marker"]) == format!("{marker}\n").as_bytes());
    timed(&project, NAME, "stop", &["down", "--json"]);
    project.quiet();
    timed(
        &project,
        NAME,
        "offline",
        &["up", "-d", "--offline", "--wait", "--json"],
    );
    assert!(probe(&project, "offline", &marker, false) != boot);
    timed(&project, NAME, "down", &["down", "--json"]);
    project.quiet();
    project.frontend.as_ref().unwrap().check_released();
}
