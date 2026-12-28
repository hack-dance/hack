//! A real entry point and disposable user home. The executable standing
//! in for the runtime accepts only the read-only requests below.
mod common;
#[path = "common/compiler.rs"]
mod compiler;
use common::Fixture;
use serde_json::{Value, json};
use std::{
    env, fs,
    os::unix::fs::{PermissionsExt, symlink},
    process::Command,
};

fn fixture() -> Fixture {
    let f = Fixture::new();
    for dir in ["project/.hack", "tools", "state", "runtime", "tmp"] {
        fs::create_dir_all(f.path.join(dir)).unwrap();
    }
    for name in ["hack.project.json", "hack.config.json"] {
        fs::write(
            f.path.join("project/.hack").join(name),
            "{invalid PROJECT_CANARY",
        )
        .unwrap();
    }
    for name in ["docker", "sudo", "hackd", "security", "systemctl", "git"] {
        f.script(
            &format!("tools/{name}"),
            "touch \"$HOME/forbidden\"; exit 90",
        );
    }
    f.script("tools/runtime",r#"
fail(){ touch "$HOME/forbidden";exit 1; }
[ "$1" = --candidate-root ] && [ "$2" = "$HOME/runtime" ] || fail
shift 2
printf '%s\n' "$*" >>"$HOME/calls"
case "$*" in
  'runtime setup inspect --json')
    if [ -f "$HOME/inspection" ];then cat "$HOME/inspection"; exit 0; fi
    printf '{"protocol_version":1,"state":"not_set_up","installation_state":"not_set_up","code":"E_NATIVE_SETUP_REQUIRED","supported_host":true,"setup_only":true,"pins":[{"url":"https://example.invalid/provider.tgz","size_bytes":5,"archive_sha256":"%064d"}]}\n' 0;;
  'runtime status --json')
    if [ -f "$HOME/live" ];then
        echo '{"phase":"running","process_alive":true,"pool_idle":true,"guest_memory_mib":512}'
    else
        echo '{"phase":"stopped","process_alive":false}'
    fi ;;
  'runtime probe --profile development --json')
    echo '{"admitted":false,"refusal":{"version":1,"reasons":[{"kind":"load"}]},"message":"HIDDEN_PROBE"}';;
  'runtime admit-image --reference web:1 --json')
    [ "$PWD" = "$HOME/project" ] || fail
    echo '{"kind":"docker_hub","reference":"docker.io/library/web:1"}';;
  'runtime temp-aliases --json')
    echo '{"uncertain_volume":["hkl-111111111111"],"dangling":[],"removed":[],"incomplete":false}';;
  "project source-size --project $HOME/project --json")
    [ "$PWD" = "$HOME/runtime" ] || fail
    if [ -f "$HOME/invalid-source" ]; then
        echo '{"kind":"native_source_size","largest_files":[{"path":"PROJECT_CANARY"}]}'
    else
        echo '{"schema_version":1,"kind":"native_source_size","file_count":3,"total_bytes":1310720,"limit_bytes":1048576,"maximum_limit_bytes":536870912,"limit_origin":"project","within_limit":false,"largest_files":[{"path":"assets/movie","bytes":786432}],"largest_directories":[{"path":"assets","bytes":786432}]}'
    fi ;;
  *)fail;;
esac"#);
    f
}

fn command(f: &Fixture) -> Command {
    let mut cmd = base(f);
    cmd.args(["--machine", "--json"]);
    cmd
}
fn base(f: &Fixture) -> Command {
    let mut cmd = f.cmd();
    cmd.current_dir(f.path.join("project"))
        .env("PATH", format!("{}/tools:/usr/bin:/bin", f.path.display()))
        .env("TMPDIR", f.path.join("tmp"))
        .env("HACK_HOME", f.path.join("state"))
        .env(
            "HACK_GLOBAL_CONFIG_PATH",
            f.path.join("state/hack.config.json"),
        )
        .env("HACK_NO_INTERACTIVE", "1")
        .env("HACK_LOGGER", "console")
        .env("HACK_RUNTIME_BACKEND", "native")
        .env("HACK_NATIVE_BINARY", f.path.join("tools/runtime"))
        .env("HACK_NATIVE_HOME", f.path.join("runtime"));
    cmd.arg("doctor");
    cmd
}
fn report(f: &Fixture, cmd: &mut Command, code: i32) -> Value {
    let result = cmd.output().unwrap();
    assert_eq!(result.status.code(), Some(code), "{result:?}");
    for v in [&result.stdout, &result.stderr] {
        let text = String::from_utf8_lossy(v);
        for hidden in [
            "PROJECT_CANARY",
            "HIDDEN_PROBE",
            "ARG_CANARY",
            "VALUE_CANARY",
            "STORE_CANARY",
        ] {
            assert!(!text.contains(hidden));
        }
    }
    assert!(!f.path.join("forbidden").exists());
    let mut reply: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(reply["ok"], true);
    let mut data = reply["data"].take();
    let machine = cmd.get_args().any(|v| v == "--machine");
    assert_eq!(
        data["schema"],
        if machine {
            json!("hack.doctor.machine.v1")
        } else {
            json!(1)
        }
    );
    assert_eq!(data["engine"], "native");
    for check in data["checks"].as_array_mut().unwrap() {
        let project = !machine
            && matches!(
                check["id"].as_str(),
                Some(
                    "native config"
                        | "env key"
                        | "native source size"
                        | "secret integrity"
                        | "compose backend features"
                        | "native data services"
                        | "amd64 emulation"
                        | "native settings"
                        | "native process wrappers"
                        | "native image builder"
                )
            );
        assert_eq!(check["scope"], if project { "project" } else { "machine" });
        assert!(
            check
                .as_object_mut()
                .unwrap()
                .remove("durationMs")
                .is_some()
        );
    }
    data
}
fn check<'a>(report: &'a Value, id: &str) -> &'a Value {
    let mut matched = report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["id"] == id);
    let one = matched.next().unwrap();
    assert!(matched.next().is_none());
    one
}
#[test]
fn ordinary_native_audit_outside_a_checkout_keeps_the_old_schema() {
    let f = fixture();
    for path in [false, true] {
        let mut cmd = base(&f);
        if path {
            cmd.arg("--path").arg(&f.path);
        } else {
            cmd.current_dir(&f.path);
        }
        let data = report(&f, cmd.arg("--json"), 0);
        assert_eq!(data["schema"], 1);
        assert!(
            data["checks"]
                .as_array()
                .unwrap()
                .iter()
                .all(|v| v["id"] != "secrets hygiene")
        );
        if cfg!(target_os = "macos") {
            assert_eq!(
                check(&data, "native temporary aliases")["detail"],
                "1 temporary alias cannot be attributed · hack native temp-aliases"
            );
        }
    }
    let out = base(&f).current_dir(&f.path).output().unwrap();
    assert!(out.status.success());
    let plain = String::from_utf8(out.stdout).unwrap();
    assert!(plain.contains("Doctor summary"));
    assert!(!plain.contains("HIDDEN_PROBE"));
    assert!(!f.path.join("forbidden").exists());
}

#[test]
#[ignore = "requires the compiled TypeScript reference"]
fn compare_ordinary_outside_report_with_reference() {
    let f = fixture();
    let inspect = || report(&f, base(&f).current_dir(&f.path).arg("--json"), 0);
    let rust = inspect();
    fs::rename(&f.binary, f.path.join("rust-cli")).unwrap();
    fs::copy(env::var_os("HACK_CLI_REFERENCE").unwrap(), &f.binary).unwrap();
    let ts = inspect();
    assert_eq!(rust, ts);
}

fn authored(f: &Fixture) {
    fs::remove_file(f.path.join("tools/git")).unwrap();
    let dir = f.path.join("project/.hack");
    fs::remove_file(dir.join("hack.config.json")).unwrap();
    fs::write(
        dir.join("hack.project.json"),
        br#"{"schema_version":1,"name":"fixture","services":{"web":{"image":"web:1"}}}"#,
    )
    .unwrap();
    fs::write(
        dir.join("hot-reload-ignore"),
        "cache\n!cache/keep\n!node_modules/library\n*.tmp\nfoo # skip\n",
    )
    .unwrap();
}

#[test]
fn authored_project_reports_validation_key_and_source_without_launching() {
    let f = fixture();
    authored(&f);
    // Versioned CLI builds also check the sibling compiler protocol.
    compiler::protocol(&f);
    let data = report(&f, base(&f).arg("--json"), 0);
    assert_eq!(check(&data, "native config")["status"], "ok");
    assert_eq!(
        check(&data, "env key")["envKey"]["findings"][0]["code"],
        "env-key-absent"
    );
    let source = check(&data, "native source size");
    assert_eq!(source["status"], "warn");
    assert_eq!(source["nativeSource"]["fileCount"], 3);
    let detail = source["detail"].as_str().unwrap();
    for text in [
        "1.3 MiB",
        "1 MiB",
        "assets (768 KiB)",
        "line 2",
        "line 3",
        "invalid rule",
        "inline #",
    ] {
        assert!(detail.contains(text), "{detail}");
    }
    assert_eq!(
        fs::read_to_string(f.path.join("calls"))
            .unwrap()
            .matches("source-size")
            .count(),
        1
    );
    fs::write(f.path.join("invalid-source"), []).unwrap();
    let data = report(&f, base(&f).arg("--json"), 0);
    let source = check(&data, "native source size");
    assert!(source.get("nativeSource").is_none());
    assert!(
        source["detail"]
            .as_str()
            .unwrap()
            .contains("invalid receipt")
    );
    fs::remove_dir(f.path.join("runtime")).unwrap();
    let data = report(&f, base(&f).arg("--json"), 0);
    assert!(
        check(&data, "native source size")["detail"]
            .as_str()
            .unwrap()
            .contains("not set up yet")
    );
    assert_eq!(
        fs::read_to_string(f.path.join("calls"))
            .unwrap()
            .matches("source-size")
            .count(),
        2
    );
}

#[test]
#[ignore = "requires the compiled TypeScript reference and sibling compiler"]
fn compare_project_report_with_reference() {
    let f = fixture();
    authored(&f);
    compare_project(&f, &[]);
}

#[test]
fn route_detection_uses_the_key_even_for_an_empty_label() {
    let f = fixture();
    legacy(
        &f,
        "services:\n  front:\n    image: web:1\n    labels: [caddy.tls]\n    healthcheck: {test: [NONE]}\n  other:\n    image: web:2\n    labels: {caddy: null}\n    healthcheck: {interval: 1s}\n",
    );
    let data = report(&f, base(&f).arg("--json"), 0);
    assert_eq!(
        check(&data, "native settings")["nativeSettings"]["routesWithoutProbes"],
        2
    );
}
const LEGACY: &str = r#"services:
  db:
    image: postgres:latest
    cap_drop: [ALL]
    environment: [REQUIRED]
    stop_signal: BROKEN
    volumes: [data:/var/lib/db, scratch:/run]
  web:
    platform: linux/amd64
    build: {context: ., cache_from: []}
    labels: {caddy: w.hack}
    healthcheck: {disable: true}
    profiles: [misc]
    environment: {REQUIRED: null}
    entrypoint: []
    user: bad/name
volumes:
  data: {}
  scratch: {external: true}
networks:
  testnet: {external: true}
"#;
fn legacy(f: &Fixture, doc: &str) {
    fs::remove_file(f.path.join("tools/git")).unwrap();
    let dir = f.path.join("project/.hack");
    fs::remove_file(dir.join("hack.project.json")).unwrap();
    fs::write(dir.join("hack.config.json"), r#"{"name":"fixture"}"#).unwrap();
    fs::write(dir.join("docker-compose.yml"), doc).unwrap();
}

#[test]
fn native_legacy_report_separates_profile_refusals_and_never_probes_compose() {
    let f = fixture();
    legacy(&f, LEGACY);
    let data = report(
        &f,
        base(&f).env("HACK_NATIVE_SHARED_SOURCE", "1").arg("--json"),
        0,
    );
    assert_eq!(
        check(&data, "compose backend features")["composeBackend"]["features"],
        json!([
            "external_network",
            "external_volume",
            "unsupported_build",
            "foreign_platform"
        ])
    );
    assert_eq!(
        check(&data, "native data services")["nativeData"]["advisories"][1]["services"],
        json!(["db"])
    );
    let wrappers = &check(&data, "native process wrappers")["nativeProcess"];
    assert_eq!(
        wrappers["refusals"],
        json!([{"service":"db","field":"stop_signal"},{"service":"db","field":"mounts"}])
    );
    assert_eq!(wrappers["profiled"][0]["field"], "entrypoint");
    assert_eq!(
        check(&data, "native settings")["nativeSettings"]["routesWithoutProbes"],
        1
    );
    assert_eq!(
        check(&data, "native image builder")["nativeBuilder"]["builder"],
        "unknown"
    );
    assert_eq!(
        fs::read_to_string(f.path.join("calls"))
            .unwrap()
            .lines()
            .filter(|s| s.starts_with("runtime setup"))
            .count(),
        1
    );
    for hidden in [
        "postgres:latest",
        "REQUIRED",
        "bad/name",
        "testnet",
        "BROKEN",
    ] {
        assert!(!data.to_string().contains(hidden));
    }
}

#[test]
#[ignore = "requires the compiled TypeScript reference and sibling compiler"]
fn compare_native_legacy_report_with_reference() {
    for (doc, env) in [
        ("services:\n  web:\n    image: web:1\n", &[][..]),
        (LEGACY, &[("HACK_NATIVE_SHARED_SOURCE", "1")][..]),
        (
            LEGACY,
            &[
                ("HACK_NATIVE_ALLOW_HOSTS", "z.example.org,a.example.org"),
                ("HACK_NATIVE_PREPARED_BASE", "prefer"),
                ("HACK_NATIVE_PREPARED_BASE_STORE", "/settings-canary"),
                ("HACK_NATIVE_GCLOUD_ADC", ""),
                ("HACK_NATIVE_AWS_PROFILE", ""),
            ][..],
        ),
        (LEGACY, &[("HACK_NATIVE_PREPARED_BASE_STORE", "")][..]),
        (
            "services:\n  worker:\n    build: .\n",
            &[("HACK_NATIVE_BUILDS", "0")][..],
        ),
    ] {
        let f = fixture();
        legacy(&f, doc);
        compare_project(&f, env);
    }
}

fn adapted(f: &Fixture) {
    legacy(
        f,
        r#"services:
  db:
    image: postgres:16
    platform: linux/amd64
    volumes:
      - {type: volume, target: /data}
  api:
    image: api:2
    labels: {caddy: main.hack}
  worker:
    image: worker:1
networks:
  special: {external: true}
"#,
    );
    let dir = f.path.join("project/.hack");
    fs::write(
        dir.join("hack.config.json"),
        r#"{"name":"fixture","internal":{"tls":false,"dns":false}}"#,
    )
    .unwrap();
    fs::create_dir(dir.join("native")).unwrap();
    fs::write(dir.join("native/adaptation.json"),r#"{"version":1,"isolatedNetworks":["special"],"amd64Emulation":{"services":{"db":"amd64","worker":"prefer-native"}},"httpProbes":{"api":{"path":"/health","port":8080}}}"#).unwrap();
    let machine = f.path.join(".config/hack/native/fixture");
    fs::create_dir_all(&machine).unwrap();
    fs::set_permissions(&machine, fs::Permissions::from_mode(0o700)).unwrap();
    let file = machine.join("settings.json");
    fs::write(
        &file,
        json!({"version":1,"projectRoots":[f.path.join("project")],"sharedSource":true,
            "allowHosts":["settings-canary.example.org"],"preparedBase":{"mode":"off"}})
        .to_string(),
    )
    .unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(0o600)).unwrap();
}

fn builder(f: &Fixture, state: &str) {
    legacy(f, "services:\n  web:\n    build: .\n");
    fs::write(f.path.join("inspection"),json!({
        "protocol_version":1,"state":"not_set_up","installation_state":"not_set_up",
        "code":"E_NATIVE_SETUP_REQUIRED","supported_host":true,"setup_only":true,
        "pins":[{"url":"https://example.invalid/provider.tgz","size_bytes":5,"archive_sha256":"0".repeat(64)}],
        "builder":{"file":"provider.tgz","state":state,"directory":".hack-local/providers/fixture","record":".hack-local/providers/fixture.json"}
    }).to_string()).unwrap();
}

#[test]
fn adapted_report_uses_only_validated_machine_roots_and_separates_emulation_modes() {
    let f = fixture();
    adapted(&f);
    let data = report(&f, base(&f).arg("--json"), 0);
    let settings = check(&data, "native settings");
    assert_eq!(settings["status"], "ok");
    assert_eq!(
        settings["nativeSettings"]["origins"]["sharedSource"],
        "machine"
    );
    for key in ["allowHosts", "preparedBase"] {
        assert_eq!(settings["nativeSettings"]["origins"][key], "machine");
    }
    assert!(!data.to_string().contains("settings-canary"));
    assert_eq!(
        settings["nativeSettings"]["adaptationFiles"],
        json!([".hack/native/adaptation.json"])
    );
    assert_eq!(
        check(&data, "compose backend features")["composeBackend"]["features"],
        json!([])
    );
    let platform = &check(&data, "amd64 emulation")["amd64Emulation"];
    assert_eq!(platform["amd64"], 1);
    assert_eq!(platform["preferNative"], 1);
    let overridden = report(
        &f,
        base(&f).env("HACK_NATIVE_SHARED_SOURCE", "0").arg("--json"),
        0,
    );
    let settings = &check(&overridden, "native settings")["nativeSettings"];
    assert_eq!(settings["origins"]["sharedSource"], "env");
    assert_eq!(settings["warnings"], json!(["shared_source_not_granted"]));
}

#[test]
fn builder_diagnostics_use_the_original_setup_inspection_and_reject_unknown_states() {
    for (state, expected) in [
        ("prepared", "prepared"),
        ("not_prepared", "not_prepared"),
        ("changed", "changed"),
        ("VALUE_CANARY", "unknown"),
    ] {
        let f = fixture();
        builder(&f, state);
        let data = report(&f, base(&f).arg("--json"), 0);
        let row = check(&data, "native image builder");
        assert_eq!(
            row["nativeBuilder"],
            json!({"buildServices":1,"builder":expected})
        );
        assert_eq!(
            row["status"],
            if state == "prepared" { "ok" } else { "warn" }
        );
        assert_eq!(
            fs::read_to_string(f.path.join("calls"))
                .unwrap()
                .matches("runtime setup inspect --json")
                .count(),
            1
        );
    }
}

#[test]
#[ignore = "requires the compiled TypeScript reference and sibling compiler"]
fn compare_share_and_emulation_with_reference() {
    let f = fixture();
    adapted(&f);
    compare_project(&f, &[]);
}

#[test]
#[ignore = "requires the compiled TypeScript reference and sibling compiler"]
fn compare_builder_diagnostics_with_reference() {
    for state in ["prepared", "not_prepared", "changed"] {
        let f = fixture();
        builder(&f, state);
        compare_project(&f, &[]);
    }
}

fn compare_project(f: &Fixture, vars: &[(&str, &str)]) {
    let inspect = || report(f, base(f).envs(vars.iter().copied()).arg("--json"), 0);
    let exe = std::path::PathBuf::from(env::var_os("HACK_CLI_REFERENCE").unwrap());
    fs::copy(
        exe.with_file_name("hack-config-compiler"),
        f.path.join("hack-config-compiler"),
    )
    .unwrap();
    let rust = inspect();
    fs::rename(&f.binary, f.path.join("rust-cli")).unwrap();
    fs::copy(&exe, &f.binary).unwrap();
    let ts = inspect();
    for row in ts["checks"].as_array().unwrap() {
        assert_eq!(check(&rust, row["id"].as_str().unwrap()), row);
    }
    assert_eq!(rust["summary"], ts["summary"]);
    assert_eq!(rust, ts);
}

#[test]
fn project_server_settings_are_read_without_probing_their_executables() {
    let f = fixture();
    authored(&f);
    let root = f.path.join("project");
    f.script("project/hack", "touch \"$HOME/forbidden\"; exit 92");
    let config = json!({"mcpServers":{"hack":{"command":root.join("hack"),"args":["ARG_CANARY"]}}});
    fs::write(root.join(".mcp.json"), config.to_string()).unwrap();
    fs::create_dir(root.join(".cursor")).unwrap();
    fs::write(
        root.join(".cursor/mcp.json"),
        json!({"mcpServers":{"hack":{"command":"hack","env":{"PATH":root}}}}).to_string(),
    )
    .unwrap();
    fs::create_dir(root.join(".codex")).unwrap();
    fs::write(
        root.join(".codex/config.toml"),
        "[mcp_servers.hack]\ncommand = 'hack'\n",
    )
    .unwrap();
    fs::write(
        f.path.join(".claude.json"),
        json!({"projects":{(root.to_str().unwrap()):config}}).to_string(),
    )
    .unwrap();
    let data = report(&f, base(&f).arg("--json"), 0);
    let entries = check(&data, "mcp config")["mcpConfig"]["entries"]
        .as_array()
        .unwrap();
    assert_eq!(entries.len(), 4);
    assert!(
        entries
            .iter()
            .all(|entry| entry["scope"] == "project" && entry["resolvedVersion"].is_null())
    );
    let machine = report(&f, &mut command(&f), 0);
    assert_eq!(
        check(&machine, "mcp config")["mcpConfig"]["entries"],
        json!([])
    );
}

fn stale_registry(f: &Fixture) {
    let rows=["project","gone","also-gone"].map(|n|json!({"id":n,"name":n,"repoRoot":f.path.join(n),"projectDir":f.path.join(n).join(".hack"),"projectDirName":".hack","createdAt":"2026-01-01T00:00:00.000Z"}));
    fs::write(
        f.path.join("state/projects.json"),
        json!({"version":1,"projects":rows}).to_string(),
    )
    .unwrap();
}

#[test]
fn preview_doctor_checks_the_registry_used_by_projects() {
    let f = fixture();
    stale_registry(&f);
    let caller = f.path.join("state/projects.json");
    let before = fs::read(&caller).unwrap();
    let preview = f.path.join("preview");
    fs::create_dir(&preview).unwrap();
    let selected = preview.join("projects.json");
    let inspect = |machine| {
        let mut cmd = base(&f);
        cmd.current_dir(&f.path)
            .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
            .env("HACK_CANDIDATE_DEFAULT", "native")
            .env("HACK_CANDIDATE_CLI_HOME", &preview)
            .env("HACK_CANDIDATE_NATIVE_HOME", f.path.join("runtime"));
        if machine {
            cmd.arg("--machine");
        }
        let data = report(&f, cmd.arg("--json"), 0);
        check(&data, "project registry").clone()
    };
    for machine in [false, true] {
        assert_eq!(inspect(machine)["status"], "ok");
    }
    assert!(!selected.exists());
    let mut saved: Value = serde_json::from_slice(&before).unwrap();
    saved["projects"].as_array_mut().unwrap().pop();
    let body = saved.to_string();
    fs::write(&selected, &body).unwrap();
    for machine in [false, true] {
        let warning = inspect(machine);
        assert_eq!(warning["status"], "warn");
        assert!(
            warning["detail"]
                .as_str()
                .unwrap()
                .contains("1 stale project entry.")
        );
    }
    assert_eq!(fs::read_to_string(&selected).unwrap(), body);
    assert_eq!(fs::read(&caller).unwrap(), before);
}

#[test]
fn machine_never_opens_the_checkout_starts_the_pool_or_repairs_state() {
    let f = fixture();
    stale_registry(&f);
    let file = f.path.join("state/projects.json");
    let before = fs::read(&file).unwrap();
    let doc = report(&f, &mut command(&f), 0);
    assert_eq!(doc["engine_source"], "environment");
    assert_eq!(check(&doc, "native runtime setup")["status"], "warn");
    assert_eq!(
        check(&doc, "native pool idle")["nativePool"]["state"],
        "stopped"
    );
    let capacity = check(&doc, "native start capacity");
    assert_eq!(capacity["nativeStartCapacity"]["state"], "refused");
    assert!(
        capacity["detail"]
            .as_str()
            .unwrap()
            .contains("This check does not cover Direct VMs.")
    );
    let registry = check(&doc, "project registry");
    assert!(
        registry["detail"]
            .as_str()
            .unwrap()
            .contains("2 stale project entries")
    );
    assert_eq!(
        registry["fix"]["args"],
        json!(["projects", "prune", "--dry-run"])
    );
    assert_eq!(
        fs::read_to_string(f.path.join("calls")).unwrap(),
        "runtime setup inspect --json\nruntime status --json\nruntime status --json\nruntime probe --profile development --json\n"
    );
    assert_eq!(fs::read(file).unwrap(), before);
    assert_eq!(
        fs::read_to_string(f.path.join("project/.hack/hack.config.json")).unwrap(),
        "{invalid PROJECT_CANARY"
    );
    assert_eq!(fs::read_dir(f.path.join("runtime")).unwrap().count(), 0);
}
#[test]
fn global_selection_and_live_pool_skip_the_start_probe() {
    let f = fixture();
    fs::write(
        f.path.join("state/hack.config.json"),
        r#"{"runtime":{"engine":"native"}}"#,
    )
    .unwrap();
    fs::write(f.path.join("live"), "").unwrap();
    let doc = report(&f, command(&f).env_remove("HACK_RUNTIME_BACKEND"), 0);
    assert_eq!(doc["engine_source"], "global");
    assert_eq!(
        check(&doc, "native pool idle")["nativePool"]["state"],
        "idle"
    );
    assert_eq!(
        check(&doc, "native start capacity")["nativeStartCapacity"]["state"],
        "running"
    );
    assert_eq!(
        fs::read_to_string(f.path.join("calls")).unwrap(),
        "runtime setup inspect --json\nruntime status --json\nruntime status --json\n"
    );
}
fn old_mcp(f: &Fixture) {
    f.script("tools/hack",r#"
[ "$#" = 1 ] && [ "$1" = --version ] && [ -z "${PRIVATE_FLAG:-}" ] || { touch "$HOME/forbidden";exit 2; }
printf 'Hack 1.2.3\n'
"#);
    fs::create_dir(f.path.join(".cursor")).unwrap();
    fs::write(f.path.join(".cursor/mcp.json"),json!({"mcpServers":{"hack":{"command":"env","args":["PRIVATE_FLAG=ARG_CANARY","hack","mcp","ARG_CANARY"],"env":{"PRIVATE_FLAG":"VALUE_CANARY"}}}}).to_string()).unwrap();
    fs::write(
        f.path.join(".claude.json"),
        json!({"projects":{"ignored":{"mcpServers":{"hack":{"command":"ARG_CANARY"}}}}})
            .to_string(),
    )
    .unwrap();
}
#[test]
fn checks_binary_versions_without_using_mcp_arguments_or_client_environment() {
    let f = fixture();
    old_mcp(&f);
    let doc = report(&f, command(&f).env("PRIVATE_FLAG", "VALUE_CANARY"), 0);
    assert_eq!(
        check(&doc, "hack binaries")["hackBinaries"]["olderCount"],
        1
    );
    let mcp = check(&doc, "mcp config");
    assert_eq!(mcp["status"], "warn");
    let entries = mcp["mcpConfig"]["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["client"], "cursor");
    assert_eq!(entries[0]["resolvedVersion"], "1.2.3");
}
#[test]
fn missing_and_linked_store_keys_are_reported_without_repairs() {
    let f = fixture();
    let file = f.path.join("state/secrets.enc.json");
    fs::write(&file, "STORE_CANARY").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    let data = report(&f, &mut command(&f), 1);
    let hygiene = check(&data, "secrets hygiene");
    assert_eq!(hygiene["status"], "error");
    assert!(
        hygiene["detail"]
            .as_str()
            .unwrap()
            .contains("store present, key missing")
    );
    assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o644);
    let link = f.path.join("state/secrets-file.key");
    symlink(&file, &link).unwrap();
    let linked = report(&f, &mut command(&f), 1);
    assert!(
        check(&linked, "secrets hygiene")["detail"]
            .as_str()
            .unwrap()
            .contains("symbolic link")
    );
    assert!(link.is_symlink());
}
#[test]
fn invalid_options_fail_before_any_observations() {
    let f = fixture();
    for args in [
        &["--fix"][..],
        &["--path", "."][..],
        &["--only", "project"][..],
    ] {
        let out = command(&f).args(args).output().unwrap();
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stdout).contains("E_USAGE"));
    }
    assert!(!f.path.join("calls").exists());
    assert!(!f.path.join("forbidden").exists());
}
#[test]
fn an_untrusted_binary_and_a_project_override_are_never_executed() {
    let f = fixture();
    f.script("tools/hack", "touch \"$HOME/forbidden\";exit 92");
    fs::set_permissions(f.path.join("tools/hack"), fs::Permissions::from_mode(0o777)).unwrap();
    f.script("project/wrapper", "touch \"$HOME/forbidden\";exit 93");
    fs::write(
        f.path.join("project/.mcp.json"),
        json!({"mcpServers":{"hack":{"command":f.path.join("project/wrapper")}}}).to_string(),
    )
    .unwrap();
    let doc = report(&f, &mut command(&f), 0);
    assert!(check(&doc, "hack binaries")["hackBinaries"]["pathBinaries"][0]["version"].is_null());
    assert_eq!(check(&doc, "mcp config")["mcpConfig"]["entries"], json!([]));
}

#[test]
fn a_user_path_override_resolves_the_wrapper_without_inheriting_credentials() {
    let f = fixture();
    fs::create_dir(f.path.join("client")).unwrap();
    f.script("client/hack",r#"
[ "$#" = 1 ] && [ "$1" = --version ] && [ -z "${PRIVATE_FLAG:-}" ] && [ "$PATH" = "$HOME/client:/usr/bin:/bin" ] || { /usr/bin/touch "$HOME/forbidden";exit 2; }
echo 'Hack v1.2.1'
"#);
    fs::create_dir(f.path.join(".codex")).unwrap();
    let conf = format!(
        r#"[mcp_servers.hack]
command = "/usr/bin/env"
args = ["PATH={}/client:/usr/bin:/bin", "hack", "mcp", "ARG_CANARY"]
[mcp_servers.hack.env]
PRIVATE_FLAG = "VALUE_CANARY"
PATH = "/ignored"
"#,
        f.path.display()
    );
    fs::write(f.path.join(".codex/config.toml"), conf).unwrap();
    let doc = report(&f, &mut command(&f), 0);
    let check = check(&doc, "mcp config");
    let item = &check["mcpConfig"]["entries"][0];
    assert_eq!(check["status"], "warn");
    assert_eq!(item["client"], "codex");
    assert_eq!(item["resolvedPath"], "~/client/hack");
    assert_eq!(item["resolvedVersion"], "1.2.1");
    assert_eq!(item["older"], true);
}

#[test]
fn only_old_staging_files_appear_and_the_audit_preserves_them() {
    use std::time::{Duration, SystemTime};
    let f = fixture();
    let old = SystemTime::now() - Duration::from_secs(660);
    let staging = f.path.join("state/.hack-staging");
    fs::create_dir(&staging).unwrap();
    let file = staging.join(".interrupted.00000000-0000-0000-0000-000000000000.tmp");
    let fresh = staging.join(".fresh.00000000-0000-0000-0000-000000000000.tmp");
    let unrelated = staging.join(".unrelated.tmp");
    let session = f.path.join("tmp/hack-mux-env-expired");
    fs::create_dir(&session).unwrap();
    fs::set_permissions(&session, fs::Permissions::from_mode(0o700)).unwrap();
    for path in [&file, &fresh, &unrelated] {
        fs::write(path, "STORE_CANARY").unwrap();
    }
    for path in [&file, &unrelated, &session] {
        fs::File::open(path).unwrap().set_modified(old).unwrap();
    }
    let data = report(&f, &mut command(&f), 0);
    let row = check(&data, "secrets hygiene");
    assert_eq!(row["status"], "warn");
    let detail = row["detail"].as_str().unwrap();
    assert!(detail.contains(".interrupted."));
    assert!(detail.contains("hack-mux-env-expired"));
    assert!(!detail.contains(".fresh."));
    assert!(!detail.contains(".unrelated."));
    assert!(file.exists() && fresh.exists() && session.is_dir());
}

#[test]
fn inspect_the_inactive_store_only_in_its_own_worktree() {
    let f = fixture();
    let root = f.path.join("state");
    let git = |args: &[&str]| {
        let result = Command::new("git")
            .env_clear()
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("HOME", &f.path)
            .current_dir(&root)
            .args(args)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
    };
    git(&["init", "-q"]);
    let cfg = json!({"controlPlane":{"secrets":{"backend":"keychain","encryptedFile":{"path":"~/.hack/test-store","keyPath":"~/.hack/test-key"}}}});
    fs::write(root.join("hack.config.json"), cfg.to_string()).unwrap();
    for name in ["test-store", "test-key"] {
        let path = root.join(name);
        fs::write(&path, []).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let inspect = |code| report(&f, command(&f).env("PATH", "/usr/bin:/bin"), code);
    assert_eq!(check(&inspect(0), "secrets hygiene")["status"], "warn");
    fs::write(root.join(".gitignore"), "/test-key\n/test-store\n").unwrap();
    assert_eq!(check(&inspect(0), "secrets hygiene")["status"], "ok");
    git(&["add", "-f", "--", "test-key"]);
    let index = fs::read(root.join(".git/index")).unwrap();
    let tracked = inspect(1);
    let row = check(&tracked, "secrets hygiene");
    assert_eq!(row["status"], "error");
    assert!(row["detail"].as_str().unwrap().contains("git tracks"));
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
}

#[test]
#[ignore = "requires the compiled TypeScript reference"]
fn compare_machine_report_with_reference() {
    let reference = env::var_os("HACK_CLI_REFERENCE").unwrap();
    for live in [false, true] {
        let f = fixture();
        if live {
            fs::write(f.path.join("live"), "").unwrap();
            stale_registry(&f);
            old_mcp(&f);
        }
        let rust = report(&f, &mut command(&f), 0);
        // Both clients see the exact same install location in this private fixture.
        fs::rename(&f.binary, f.path.join("rust-cli")).unwrap();
        fs::copy(&reference, &f.binary).unwrap();
        let reference = report(&f, &mut command(&f), 0);
        for row in reference["checks"].as_array().unwrap() {
            let id = row["id"].as_str().unwrap();
            assert_eq!(check(&rust, id), row, "{id}");
        }
        assert_eq!(rust, reference);
    }
}
