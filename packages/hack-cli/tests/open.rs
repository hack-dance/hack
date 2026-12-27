//! No real DNS, daemon, proxy or browser. Each helper is inside the fixture.
#![cfg(target_os = "linux")]
mod common;
use common::Fixture;
use serde_json::{Value, json};
use std::fs;

fn fixture() -> Fixture {
    let f = Fixture::new();
    fs::write(
        f.path.join(".hack/hack.config.json"),
        r#"{"name":"app","dev_host":"app.hack"}"#,
    )
    .unwrap();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        r#"services:
  api:
    image: app
    labels:
      caddy: api.app.hack
      caddy.reverse_proxy: "{{upstreams https 8081}}"
"#,
    )
    .unwrap();
    f.script("docker",r#"
test -z "${HACK_ENV_SECRET_KEY+x}"
case "$1 $2" in
 "ps -a") echo '{"ID":"aabbccddeeff","State":"running","Ports":"127.0.0.1:9191->8081/tcp, 0.0.0.0:81->9090/tcp"}';;
 "inspect --format") echo '{"Id":"aabbccddeeff","Config":{"Labels":{"com.docker.compose.project":"app","com.docker.compose.service":"api"}}}';;
 "ps -q") exit 0;;
 *) exit 7;;
esac"#);
    f.script("getent", "exit 2");
    f.script("xdg-open", "echo \"$1\" >> \"$HOME/opened\"; exit 7");
    f
}

#[test]
fn json_preserves_service_route_diagnostics_without_opening() {
    let f = fixture();
    let report = || {
        let output = f
            .cmd()
            .args(["open", "api", "--json"])
            .env("HACK_ENV_SECRET_KEY", "fixture")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(output.stderr.is_empty());
        assert!(!f.path.join("opened").exists());
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let missing = report();
    assert_eq!(missing["url"], "https://api.app.hack");
    assert_eq!(missing["serving"], true);
    assert_eq!(missing["dns"], "unconfigured");
    assert_eq!(missing["loopback_url"], "https://127.0.0.1:9191");
    f.script(
        "getent",
        "echo '192.0.2.22 STREAM api'; echo '192.0.2.22 DGRAM'",
    );
    let bad = report();
    assert_eq!(bad["dns"], "wrong_address");
    assert_eq!(bad["resolved_addresses"], json!(["192.0.2.22"]));
    f.script("getent", "exit 1");
    f.script("docker", "exit 1");
    let unknown = report();
    assert_eq!(unknown["serving"], "unknown");
    assert_eq!(unknown["dns"], "unknown");
    assert!(unknown.get("hint").is_none());
}

#[test]
fn dns_ignores_an_empty_search_entry_before_the_resolver() {
    let f = fixture();
    let tools = f.path.join("tools");
    fs::create_dir(&tools).unwrap();
    f.script("getent", r#": >"$HOME/unexpected"; exit 2"#);
    f.script("tools/getent", "echo '192.0.2.22 STREAM api'");
    let out = f
        .cmd()
        .args(["open", "api", "--json"])
        .env(
            "PATH",
            format!(":{}:{}:/usr/bin:/bin", tools.display(), f.path.display()),
        )
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(!f.path.join("unexpected").exists());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["resolved_addresses"], json!(["192.0.2.22"]));
}

#[test]
fn loopback_warning_ignores_a_docker_executable_in_an_empty_path_entry() {
    let f = fixture();
    let tools = f.path.join("tools");
    fs::create_dir(&tools).unwrap();
    fs::rename(f.path.join("docker"), tools.join("engine")).unwrap();
    f.script(
        "tools/docker",
        r#"if [ "$1 $2" = "ps -q" ]; then
    : >"$HOME/checked-caddy"
    exit 0
fi
if [ "$1 $2" = "ps --quiet" ]; then
    : >"$HOME/checked-proxy"
    exit 0
fi
exec "$HOME/tools/engine" "$@""#,
    );
    f.script("docker", r#": >"$HOME/unexpected"; exit 7"#);
    f.script("tools/getent", "echo '127.0.0.1 STREAM api'");
    let out = f
        .cmd()
        .args(["open", "api", "--json"])
        .env("PATH", format!(":{}:/usr/bin:/bin", tools.display()))
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(!f.path.join("unexpected").exists());
    assert!(f.path.join("checked-caddy").is_file());
    assert!(f.path.join("checked-proxy").is_file());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["serving"], true);
    assert_eq!(report["dns"], "resolves");
    assert!(report.get("resolved_addresses").is_none());
}

#[test]
fn opens_once_only_for_an_eligible_route() {
    let f = fixture();
    let run = |args: &[&str]| f.cmd().arg("open").args(args).output().unwrap();
    let branch = run(&["--branch", "Feature/login", "api"]);
    assert!(branch.status.success(), "{branch:?}");
    assert!(String::from_utf8_lossy(&branch.stdout).contains("https://api.feature-login.app.hack"));
    assert!(!f.path.join("opened").exists());
    let live = run(&["api"]);
    assert_eq!(live.status.code(), Some(7), "{live:?}");
    f.script("docker",r#"echo '{"State":"running","Labels":"com.docker.compose.oneoff=True,com.docker.compose.service=api,com.docker.compose.project=app"}'"#);
    let stopped = run(&["api"]);
    assert!(stopped.status.success());
    assert!(String::from_utf8_lossy(&stopped.stdout).contains("not serving"));
    assert_eq!(
        fs::read_to_string(f.path.join("opened")).unwrap(),
        "https://api.app.hack\n"
    );
    assert!(!f.path.join(".hack/projects.json").exists());
    assert!(!f.path.join(".hack/.internal/branch-usage.json").exists());
}

#[test]
fn authored_origin_is_compiled_and_never_taken_from_a_saved_container() {
    let f = Fixture::new();
    let path = f.path.join(".hack/hack.config.json");
    let doc = json!({"schema_version":1,"name":"example",
  "services":{"web":{"image":"example/web:1"}},
  "routes":{"http":{"app":{"hostname":"project","service":"web","port":8080}}}});
    fs::write(&path, doc.to_string()).unwrap();
    f.script("getent", "echo '127.0.0.1 STREAM'");
    for name in ["docker", "open", "xdg-open", "hack-native"] {
        f.script(name, "touch unexpected;exit 2");
    }
    let invoke = |args: &[&str]| {
        let out = f
            .cmd()
            .env("HACK_RUNTIME_BACKEND", "native")
            .env("HACK_NATIVE_HOME", f.path.join("uninitialized"))
            .env("HACK_NATIVE_CADDY_BINARY", f.path.join("caddy"))
            .env("HACK_NATIVE_CADDY_SHA256", "b".repeat(64))
            .env("HACK_NATIVE_HTTPS_PORT", "18443")
            .args(["open", "--json"])
            .args(args)
            .output()
            .unwrap();
        let result: Value =
            serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{out:?}"));
        assert_eq!(out.status.success(), result.get("url").is_some());
        result
    };
    let r = invoke(&["app", "--branch", "topic"]);
    assert_eq!(r["url"], "https://topic.example.hack.local:18443");
    assert_eq!(r["dns"], "resolves");
    assert_eq!(r["serving"], "unknown");
    assert_eq!(
        invoke(&["web"])["error"]["code"],
        "E_NATIVE_PROJECT_UNSUPPORTED"
    );
    assert_eq!(invoke(&["--prefer", "alias"])["error"]["code"], "E_USAGE");
    let mut aliased = doc;
    aliased["oauth"] = json!({"enabled":true});
    fs::write(&path, aliased.to_string()).unwrap();
    assert_eq!(
        invoke(&["--prefer", "alias"])["url"],
        "https://example.hack.gy:18443"
    );
    assert_eq!(
        invoke(&["--prefer", "dev"])["url"],
        "https://example.hack.local:18443"
    );
    assert!(!f.path.join("unexpected").exists());
    assert!(!f.path.join("uninitialized").exists());
}

#[test]
fn grafana_requires_a_declared_route_and_uses_only_its_own_publication() {
    let f = fixture();
    let run = || f.cmd().args(["open", "logs", "--json"]).output().unwrap();
    let error = |output: std::process::Output| {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        serde_json::from_slice::<Value>(&output.stdout).unwrap()["error"]["code"].clone()
    };
    assert_eq!(error(run()), "E_LOGGING_OFF");
    let dir = f.path.join(".hack/logging");
    fs::create_dir(&dir).unwrap();
    let file = dir.join("docker-compose.yml");
    fs::write(&file, "services: {grafana: {labels: {caddy: custom.test}}}").unwrap();
    assert_eq!(error(run()), "E_USAGE");
    fs::write(&file, "services: {grafana: {labels: [caddy=logs.hack]}}").unwrap();
    f.script("docker",r#"
case "$1 $2" in
  "ps -a") printf '{"State":"running","Ports":"127.0.0.1:8191->8080/tcp,127.0.0.1:9300->3000/tcp","Labels":"com.docker.compose.service=grafana,com.docker.compose.project=hack-logging,com.docker.compose.project.working_dir=%s/.hack/logging"}\n' "$HOME";;
  "ps -q") exit 0;;
  *) exit 6;;
esac"#);
    let response = run();
    assert!(response.status.success(), "{response:?}");
    let status: Value = serde_json::from_slice(&response.stdout).unwrap();
    assert_eq!(status["url"], "https://logs.hack");
    assert_eq!(status["serving"], true);
    assert_eq!(status["loopback_url"], "http://127.0.0.1:9300");
    assert!(!f.path.join("opened").exists());
}

#[test]
fn external_url_has_dns_advice_but_no_project_status_or_json_opener() {
    let f = fixture();
    let request = |url: &str| {
        let out = f.cmd().args(["open", url, "--json"]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let url = "https://outside.invalid/a?b=c";
    let absent = request(url);
    assert_eq!(absent["url"], url);
    assert!(absent.get("serving").is_none());
    assert_eq!(absent["dns"], "unresolved");
    assert!(
        absent["hint"]
            .as_str()
            .unwrap()
            .contains("outside.invalid:443:<address>")
    );
    let caddy = f.path.join(".hack/caddy");
    fs::create_dir_all(&caddy).unwrap();
    fs::write(
        caddy.join("docker-compose.yml"),
        r#"services: {caddy: {ports: ["127.0.0.1:443:443"]}}"#,
    )
    .unwrap();
    assert!(
        request(url)["hint"]
            .as_str()
            .unwrap()
            .contains("outside.invalid:443:127.0.0.1")
    );
    assert!(
        !request("http://outside.invalid:7777")["hint"]
            .as_str()
            .unwrap()
            .contains("curl")
    );
    f.script("getent", "exit 1");
    assert_eq!(request(url), json!({"url":url}));
    assert!(!f.path.join("opened").exists());
    let run = f.cmd().args(["open", url]).output().unwrap();
    assert_eq!(run.status.code(), Some(7));
    assert_eq!(
        fs::read_to_string(f.path.join("opened")).unwrap(),
        format!("{url}\n")
    );
}

#[test]
fn saved_compose_route_requires_a_start_even_when_the_source_declares_an_address() {
    let f = Fixture::new();
    let config = json!({"schema_version":1,"name":"example",
        "services":{"web":{"image":"example/web:1"}},
        "routes":{"http":{"app":{"hostname":"project","service":"web","port":8080}}}});
    fs::write(f.path.join(".hack/hack.config.json"), config.to_string()).unwrap();
    for name in [
        "getent",
        "docker",
        "open",
        "xdg-open",
        "hack-native",
        "hack-cli-compat",
    ] {
        f.script(name, "touch unexpected;exit 2");
    }
    for args in [&[][..], &["app", "--branch", "topic", "--prefer", "alias"]] {
        let out = f
            .cmd()
            .env("HACK_RUNTIME_BACKEND", "compose")
            .args(["open", "--json"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(result["error"]["code"], "E_CONFIG_INVALID");
        assert_eq!(result["error"]["detail"]["reason"], "not_started");
        assert!(out.stderr.is_empty());
    }
    assert!(!f.path.join("unexpected").exists());
    let path = f.path.join(".hack/hack.project.json");
    fs::rename(f.path.join(".hack/hack.config.json"), &path).unwrap();
    fs::write(path, "malformed after the last launch").unwrap();
    let out = f
        .cmd()
        .env("HACK_RUNTIME_BACKEND", "compose")
        .args(["open", "--json"])
        .output()
        .unwrap();
    let result: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{out:?}"));
    assert_eq!(result["error"]["detail"]["reason"], "not_started");
    assert!(!f.path.join("unexpected").exists());
}

#[test]
fn open_explains_unsafe_saved_permissions_but_never_repairs_them() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let store = f.path.join(".hack/.internal/native-compose");
    fs::create_dir_all(&store).unwrap();
    fs::set_permissions(&store, fs::Permissions::from_mode(0o755)).unwrap();
    fs::rename(
        f.path.join(".hack/hack.config.json"),
        f.path.join(".hack/hack.project.json"),
    )
    .unwrap();
    fs::write(
        f.path.join(".hack/hack.project.json"),
        "invalid after publication",
    )
    .unwrap();
    let out = f
        .cmd()
        .env("HACK_RUNTIME_BACKEND", "compose")
        .args(["open", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let result: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{out:?}"));
    assert_eq!(result["error"]["code"], "E_CONFIG_INVALID");
    assert!(
        result["error"]["message"]
            .as_str()
            .unwrap()
            .contains("chmod 700")
    );
    assert_eq!(
        fs::metadata(&store).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert!(fs::read_dir(store).unwrap().next().is_none());
}
