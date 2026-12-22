mod common;
#[path = "common/pty.rs"]
mod pty;
#[path = "init/terminal.rs"]
mod terminal;

use common::Fixture;
use serde_json::Value;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::Command,
};

fn project() -> Fixture {
    let f = Fixture::new();
    fs::create_dir(f.path.join("app")).unwrap();
    f
}

fn init(f: &Fixture) -> Command {
    let mut cmd = f.cmd();
    cmd.current_dir(f.path.join("app"))
        .env("HACK_HOME", f.path.join("state"))
        .args(["init", "--auto"]);
    cmd
}
fn json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[test]
fn manual_init_selects_format_and_engine_independently_and_never_replaces_a_checkout() {
    for native in [true, false] {
        for engine in ["compose", "native"] {
            let f = project();
            let form = if native { "--native" } else { "--compose" };
            let mut cmd = init(&f);
            cmd.env("HACK_RUNTIME_BACKEND", engine).args([
                "--manual",
                form,
                "--name",
                "Sample API",
                "--oauth",
            ]);
            let out = cmd.output().unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            let root = f.path.join("app/.hack");
            let file = root.join("hack.config.json");
            let config = json(&file);
            assert_eq!(config["name"], "sample-api");
            assert_eq!(config["dev_host"], "sample-api.hack.local");
            assert!(
                fs::read_to_string(root.join("README.md"))
                    .unwrap()
                    .contains("sample-api.hack.gy")
            );
            assert!(root.join("hack.env.default.yaml").is_file());
            assert_eq!(
                root.join(".hack-staging")
                    .metadata()
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
            let compose = root.join("docker-compose.yml");
            if native {
                assert!(!compose.exists());
                assert_eq!(config["schema_version"], 1);
                let manual = fs::read_to_string(root.join("README.md")).unwrap();
                let next = String::from_utf8_lossy(&out.stdout);
                let share = "HACK_NATIVE_SHARED_SOURCE=1";
                assert_eq!(manual.contains(share), engine == "native");
                assert_eq!(manual.contains("global install"), engine == "compose");
                assert_eq!(next.contains(share), engine == "native");
                if engine == "native" {
                    assert!(next.contains("including ignored files"));
                    assert!(manual.contains("Native HTTPS frontend"));
                    assert!(!next.contains("global install"));
                }
                assert_eq!(
                    config["services"]["app"]["mounts"][0]["access"],
                    if engine == "native" {
                        "read-only"
                    } else {
                        "read-write"
                    }
                );
                let checked = f
                    .cmd()
                    .current_dir(f.path.join("app"))
                    .env("HACK_HOME", f.path.join("state"))
                    .env("HACK_RUNTIME_BACKEND", engine)
                    .args(["config", "validate", "--json"])
                    .output()
                    .unwrap();
                assert!(
                    checked.status.success(),
                    "{}",
                    String::from_utf8_lossy(&checked.stderr)
                );
            } else {
                let yaml: Value =
                    serde_yaml_ng::from_str(&fs::read_to_string(compose).unwrap()).unwrap();
                assert_eq!(
                    yaml["services"]["app"]["healthcheck"].is_object(),
                    engine == "native"
                );
                assert_eq!(
                    yaml["services"]["app"]["labels"]["caddy"],
                    "sample-api.hack.local, sample-api.hack.gy"
                );
            }
            let reg = f.path.join("state/projects.json");
            assert_eq!(
                json(&reg)["projects"][0]["projectDir"],
                root.to_str().unwrap()
            );
            fs::write(root.join("README.md"), "user edits").unwrap();
            let again = cmd.output().unwrap();
            assert_eq!(again.status.code(), Some(1));
            assert!(String::from_utf8_lossy(&again.stderr).contains("E_PROJECT_EXISTS"));
            assert_eq!(
                fs::read_to_string(root.join("README.md")).unwrap(),
                "user edits"
            );
            assert_eq!(json(&reg)["projects"].as_array().unwrap().len(), 1);
        }
    }
}

#[test]
fn failed_compile_incompatible_compose_or_existing_link_precedes_all_writes() {
    let f = project();
    let root = f.path.join("app");
    let bad = init(&f).args(["--dev-host", "invalid"]).output().unwrap();
    assert_eq!(bad.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&bad.stderr).contains("E_CONFIG_INVALID"));
    let yml = root.join("compose.yml");
    fs::write(
        &yml,
        "default: &service\n  env_file: .env\nservices: {web: {<<: *service}}\n",
    )
    .unwrap();
    let rejected = init(&f).output().unwrap();
    assert_eq!(rejected.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("services.web.env_file"));
    assert!(!root.join(".hack").exists());
    symlink(f.path.join(".hack"), root.join(".hack")).unwrap();
    let refused = init(&f).output().unwrap();
    assert!(!refused.status.success());
    assert_eq!(
        json(&f.path.join(".hack/hack.config.json"))["name"],
        "dashboard"
    );
    assert!(!f.path.join("state/projects.json").exists());
}

#[test]
fn a_competing_initializer_cannot_claim_the_same_directory_or_registered_name() {
    let f = project();
    let root = f.path.join("app");
    fs::create_dir(root.join("nested")).unwrap();
    fs::write(root.join("package.json"), "{}").unwrap();
    let start = || {
        init(&f)
            .current_dir(root.join("nested"))
            .args(["--manual", "--name", "demo"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap()
    };
    let mut children = [start(), start(), start(), start()];
    assert_eq!(
        children
            .iter_mut()
            .map(|c| c.wait().unwrap())
            .filter(|code| code.success())
            .count(),
        1
    );
    assert_eq!(json(&root.join(".hack/hack.config.json"))["name"], "demo");
    assert!(!root.join("nested/.hack").exists());
    let other = f.path.join("other");
    fs::create_dir(&other).unwrap();
    let result = init(&f)
        .current_dir(&other)
        .args(["--name", "demo"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stderr).contains("already registered"));
    assert!(!other.join(".hack").exists());
    assert_eq!(
        json(&f.path.join("state/projects.json"))["projects"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(fs::read_dir(&root).unwrap().flatten().all(|entry| {
        !entry
            .file_name()
            .to_string_lossy()
            .starts_with(".hack.init.")
    }));
}

#[test]
fn a_competing_checkout_during_compiler_verification_is_preserved_without_replay() {
    let f = project();
    f.script("hack-cli-compat", "echo invoked > replayed; exit 88");
    f.script("hack-config-compiler",&format!("test \"$1\" = --protocol\nmkdir .hack\necho owned > .hack/README.md\nprintf '%s\\n' '{}'",hack_config_compiler::protocol()));
    let result = init(&f).arg("--manual").output().unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stderr).contains("E_PATH_CONFLICT"));
    let app = f.path.join("app");
    assert_eq!(
        fs::read_to_string(app.join(".hack/README.md")).unwrap(),
        "owned\n"
    );
    assert!(!app.join(".hack/hack.config.json").exists());
    assert!(!app.join("replayed").exists());
    assert!(!f.path.join("state/projects.json").exists());
}

#[test]
fn discovery_keeps_one_owner_for_each_script_port_and_route_without_exposing_env() {
    let f = project();
    let app = f.path.join("app");
    fs::write(
        app.join("package.json"),
        r#"{"workspaces":["apps/*"],"scripts":{"dev:api":"bun --filter @workspace/api dev"}}"#,
    )
    .unwrap();
    for (dir, json) in [
        (
            "api",
            r#"{"name":"@workspace/api","scripts":{"dev":"next dev --port 3000","start":"node app"},"dependencies":{"pg":"1"}}"#,
        ),
        ("other", r#"{"scripts":{"dev":"vite"}}"#),
        ("www", r#"{"scripts":{"dev":"serve"}}"#),
        ("tasks", r#"{"scripts":{"dev":"cargo run --worker"}}"#),
    ] {
        let root = app.join("apps").join(dir);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("package.json"), json).unwrap();
    }
    let notice = "fixture-do-not-disclose";
    fs::write(app.join(".env"), format!("DATABASE_URL={notice}\n")).unwrap();
    f.script("bun", "echo called > unexpected; exit 71");
    let output = init(&f).output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success());
    assert!(stdout.contains("dev:api") && stdout.contains("dropped duplicate"));
    assert!(stderr.contains("backing service") && stderr.contains("DATABASE_URL"));
    assert!(!stdout.contains(notice) && !stderr.contains(notice));
    let data = json(&app.join(".hack/hack.config.json"));
    assert_eq!(data["services"].as_object().unwrap().len(), 4);
    assert_eq!(data["services"]["tasks"]["image"], "alpine:3");
    assert_eq!(
        data["services"]["other"]["working_directory"],
        "/app/apps/other"
    );
    assert_eq!(
        data["services"]["api"]["command"]["shell"],
        "bun run dev -- -p 3000 -H 0.0.0.0"
    );
    let routes = &data["routes"]["http"];
    assert_eq!(routes["www"]["hostname"], "project");
    assert_eq!(routes["api"]["port"], 3000);
    assert_eq!(routes["other"]["port"], 3001);
    assert_eq!(routes["www"]["port"], 3002);
    assert!(routes.get("tasks").is_none());
    for name in [
        ".hack/hack.config.json",
        ".hack/README.md",
        ".hack/hack.env.default.yaml",
        "../state/projects.json",
    ] {
        assert!(!fs::read_to_string(app.join(name)).unwrap().contains(notice));
    }
    assert!(!app.join("unexpected").exists());
}

#[test]
fn a_workspace_change_after_discovery_refuses_the_old_plan() {
    let f = project();
    let app = f.path.join("app");
    fs::write(
        app.join("package.json"),
        r#"{"scripts":{"dev":"next dev"}}"#,
    )
    .unwrap();
    f.script("hack-cli-compat", "echo invoked > replayed; exit 88");
    f.script("hack-config-compiler",&format!("test \"$1\" = --protocol\necho '{{\"scripts\":{{\"dev\":\"worker\"}}}}' > package.json\nprintf '%s\\n' '{}'",hack_config_compiler::protocol()));
    let result = init(&f).output().unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stderr).contains("E_PATH_CONFLICT"));
    assert!(!app.join(".hack").exists());
    assert!(!f.path.join("state/projects.json").exists());
    assert!(!app.join("replayed").exists());
}
