//! The ordinary doctor for an explicitly Native Compose-file project on a
//! Linux host with a Direct VM bundle. Every program beside the CLI and on
//! PATH leaves a marker, so a report proves that it ran none of them.
#![cfg(target_os = "linux")]
mod common;
use common::Fixture;
use hack_vmm::host::{DirectHost, GuestArch};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

const CONFIG: &str = r#"{"name":"preview","runtime":{"engine":"native"}}"#;

fn guest() -> GuestArch {
    DirectHost::current().unwrap().guest
}

fn other() -> GuestArch {
    match guest() {
        GuestArch::X86_64 => GuestArch::Aarch64,
        GuestArch::Aarch64 => GuestArch::X86_64,
    }
}

/// Hosted runners can lack KVM. The report must then say so and fail.
fn kvm() -> bool {
    DirectHost::current().unwrap().check_access().is_ok()
}

fn agent(f: &Fixture, arch: GuestArch) {
    let mut header = [0_u8; 64];
    header[..6].copy_from_slice(b"\x7fELF\x02\x01");
    header[18] = match arch {
        GuestArch::X86_64 => 62,
        GuestArch::Aarch64 => 183,
    };
    let path = f.path.join("hack-vm-agent");
    fs::write(&path, header).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn compose(f: &Fixture, text: &str) {
    fs::write(f.path.join("app/.hack/docker-compose.yml"), text).unwrap();
}

fn image(extra: &str) -> String {
    format!(
        "services:\n  web:\n    image: busybox:1.37\n    platform: {}\n    ports: [\"41080:8080\"]\n{extra}",
        guest().platform()
    )
}

fn fixture() -> Fixture {
    let f = Fixture::new();
    fs::create_dir_all(f.path.join("app/.hack")).unwrap();
    fs::create_dir(f.path.join("tools")).unwrap();
    fs::write(f.path.join("app/.hack/hack.config.json"), CONFIG).unwrap();
    fs::write(f.path.join("app/.hack/Dockerfile"), "FROM scratch\n").unwrap();
    compose(&f, &image(""));
    let mark = format!("touch {}/forbidden; exit 90", f.path.display());
    for name in ["hack-native", "hack-vmm", "hack-image-store"] {
        f.script(name, &mark);
    }
    for name in ["docker", "sudo", "systemctl", "caddy", "security"] {
        f.script(&format!("tools/{name}"), &mark);
    }
    agent(&f, guest());
    f
}

/// A home that no test creates.
fn absent_home() -> PathBuf {
    format!("/tmp/hcli-absent-{}", std::process::id()).into()
}

fn command(f: &Fixture, args: &[&str]) -> Command {
    let mut cmd = f.cmd();
    cmd.current_dir(f.path.join("app"))
        .env("PATH", format!("{}/tools:/usr/bin:/bin", f.path.display()))
        .env("HACK_NATIVE_HOME", absent_home())
        .env("HACK_NATIVE_SHARED_SOURCE", "1")
        .arg("doctor")
        .args(args);
    cmd
}

fn files(dir: &Path) -> Vec<(PathBuf, u32, i64, i64)> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let meta = path.symlink_metadata().unwrap();
        found.push((path.clone(), meta.mode(), meta.mtime(), meta.mtime_nsec()));
        if meta.is_dir() {
            found.extend(files(&path));
        }
    }
    found.sort();
    found
}

/// The companion is absent, no other program ran and no file changed.
fn audited(f: &Fixture, cmd: &mut Command) -> Output {
    assert!(!f.path.join("hack-cli-compat").exists());
    let before = files(&f.path);
    let out = cmd.output().unwrap();
    assert!(out.stderr.is_empty(), "{out:?}");
    assert_eq!(files(&f.path), before);
    out
}

fn report(f: &Fixture, cmd: &mut Command) -> Value {
    let out = audited(f, cmd);
    let mut reply: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(reply["ok"], true, "{out:?}");
    let data = reply["data"].take();
    assert_eq!(data["schema"], 1);
    assert_eq!(data["engine"], "native");
    let rows = data["checks"].as_array().unwrap();
    for status in ["ok", "warn", "error"] {
        let count = rows.iter().filter(|row| row["status"] == status).count();
        assert_eq!(data["counts"][status], count, "{status}");
    }
    let failed = data["counts"]["error"] != 0;
    assert_eq!(out.status.code(), Some(i32::from(failed)), "{out:?}");
    data
}

fn row<'a>(data: &'a Value, id: &str) -> &'a Value {
    let mut rows = data["checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["id"] == id);
    let found = rows.next().unwrap_or_else(|| panic!("no {id}"));
    assert!(rows.next().is_none(), "{id}");
    found
}

fn detail<'a>(data: &'a Value, id: &str) -> &'a str {
    row(data, id)["detail"].as_str().unwrap()
}

#[test]
fn a_direct_project_gets_a_report_without_the_companion() {
    let f = fixture();
    let data = report(&f, &mut command(&f, &["--json"]));
    assert_eq!(data["engine_source"], "project");
    let ids = data["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        [
            "install-path",
            "install-capabilities",
            "install-daemon-version",
            "install-shared-home",
            "install-leftovers",
            "install-home-version",
            "install-global-stack",
            "native runtime setup",
            "native start capacity",
            "compose backend features",
            "native settings",
            "hack binaries",
            "mcp config",
            "project registry",
        ]
    );
    let setup = row(&data, "native runtime setup");
    assert_eq!(setup["scope"], "machine");
    if kvm() {
        assert_eq!(setup["status"], "ok");
        assert!(detail(&data, "native runtime setup").starts_with("Nothing to set up."));
    } else {
        assert_eq!(setup["status"], "error");
        assert!(detail(&data, "native runtime setup").contains("/dev/kvm"));
    }
    // Unmeasured capacity is never reported as room to start.
    let capacity = row(&data, "native start capacity");
    assert_eq!(capacity["status"], "warn");
    assert_eq!(capacity["nativeStartCapacity"]["state"], "unknown");
    for text in [
        "memory",
        "libkrun",
        "environment key",
        "stored secrets",
        "already running",
    ] {
        assert!(detail(&data, "native start capacity").contains(text));
    }
    let features = row(&data, "compose backend features");
    assert_eq!(features["status"], "ok", "{features}");
    assert_eq!(
        features["composeBackend"],
        json!({"features":[],"reviewed":true})
    );
    assert!(
        detail(&data, "compose backend features").contains("hack up checks every other option")
    );
    let text = data.to_string();
    for wrong in ["Apple", "hack native setup", "Rosetta", "ready to start"] {
        assert!(!text.contains(wrong), "{wrong}: {text}");
    }
    assert!(!absent_home().exists());
}

#[test]
fn text_and_each_explicit_selection_give_the_same_report() {
    let f = fixture();
    let out = audited(&f, &mut command(&f, &["--path", "."]));
    assert_eq!(out.status.code(), Some(i32::from(!kvm())));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.starts_with("Engine: Native (preview) (project)\n"));
    assert!(text.contains("\nDoctor summary\n"));
    assert!(text.contains("warn  native start capacity  Not checked for a Direct VM"));

    let config = f.path.join("app/.hack/hack.config.json");
    fs::write(&config, r#"{"name":"preview"}"#).unwrap();
    let data = report(
        &f,
        command(&f, &["--json"]).env("HACK_RUNTIME_BACKEND", "native"),
    );
    assert_eq!(data["engine_source"], "environment");
    let global = f.path.join("global.json");
    fs::write(&global, r#"{"runtime":{"engine":"native"}}"#).unwrap();
    let data = report(
        &f,
        command(&f, &["--json"]).env("HACK_GLOBAL_CONFIG_PATH", &global),
    );
    assert_eq!(data["engine_source"], "global");
}

#[test]
fn features_that_linux_refuses_are_named_without_their_values() {
    let f = fixture();
    let foreign = other().platform();
    compose(
        &f,
        &image(&format!(
            "  api:\n    build: {{context: ., args: {{TOKEN: VALUE_CANARY}}}}\n    environment: {{TOKEN: VALUE_CANARY}}\n    labels: {{caddy: api.hack}}\n  db:\n    image: postgres:17\n    volumes: [data:/VALUE_CANARY]\n  old:\n    image: example/old:1\n    platform: {foreign}\n  tools:\n    image: example/tools:1\n    platform: {foreign}\n    volumes: [../:/src]\n    profiles: [tools]\nvolumes:\n  data: {{}}\n"
        )),
    );
    let data = report(&f, &mut command(&f, &["--json"]));
    assert!(!data.to_string().contains("VALUE_CANARY"));
    let features = row(&data, "compose backend features");
    assert_eq!(features["status"], "warn");
    assert_eq!(
        features["composeBackend"],
        json!({
            "features":["foreign_platform"],
            "nativeUpRefusals":["basic_build","service_volumes"],
            "reviewed":true,
            "profiled":[
                {"service":"tools","feature":"foreign_platform"},
                {"service":"tools","feature":"service_volumes"}
            ]
        })
    );
    let text = detail(&data, "compose backend features");
    for part in [
        "service api: The service builds an image.",
        "service db: The service mounts",
        "service old: The service asks for a platform",
        "HACK_RUNTIME_BACKEND=compose",
        "1 service(s) declare Hack routes",
        "Refused when a profile starts it: service tools",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
}

#[test]
fn a_missing_grant_and_pool_settings_are_reported() {
    let f = fixture();
    fs::create_dir(f.path.join("app/.hack/native")).unwrap();
    let data = report(
        &f,
        command(&f, &["--json"]).env_remove("HACK_NATIVE_SHARED_SOURCE"),
    );
    let warnings = &row(&data, "native settings")["nativeSettings"]["warnings"];
    assert_eq!(warnings[0], "shared_source_not_granted");
    assert_eq!(
        row(&data, "compose backend features")["composeBackend"]["nativeUpRefusals"],
        json!(["native_adaptation"])
    );
}

#[test]
fn direct_watchers_do_not_require_the_pool() {
    let f = fixture();
    for mode in ["on", "off", "auto"] {
        let data = report(
            &f,
            command(&f, &["--json"])
                .env("HACK_NATIVE_HOT_RELOAD", mode)
                .env("HACK_NATIVE_HOT_RELOAD_SKIP", "dist,/src/generated"),
        );
        let features = row(&data, "compose backend features");
        assert_eq!(features["status"], "ok", "{mode}: {features}");
        assert_eq!(
            features["composeBackend"],
            json!({"features":[],"reviewed":true})
        );
    }
}

#[test]
fn invalid_watchers_and_settings_that_need_the_pool_or_https_are_refusals() {
    let f = fixture();
    let refusals = |key: &str, value: &str| {
        let data = report(&f, command(&f, &["--json"]).env(key, value));
        let features = row(&data, "compose backend features");
        assert_eq!(features["status"], "warn", "{key}: {features}");
        assert!(!data.to_string().contains("canary"), "{key}");
        features["composeBackend"].clone()
    };
    for (key, value) in [
        ("HACK_NATIVE_HOT_RELOAD", "canary"),
        ("HACK_NATIVE_HOT_RELOAD_SKIP", "../canary"),
    ] {
        let data = report(&f, command(&f, &["--json"]).env(key, value));
        let features = row(&data, "compose backend features");
        assert_eq!(features["status"], "warn", "{key}");
        assert_eq!(features["composeBackend"]["reviewed"], false, "{key}");
        assert_eq!(
            features["composeBackend"]["nativeUpRefusals"],
            json!(["native_settings_invalid"]),
            "{key}"
        );
        assert!(detail(&data, "compose backend features").contains(key));
        assert!(!data.to_string().contains("canary"), "{key}");
    }
    assert_eq!(
        refusals("HACK_NATIVE_ALLOW_HOSTS", "canary.example.com")["nativeUpRefusals"],
        json!(["native_settings"])
    );
    // An unreadable setting hides the per-service rules. The pool's findings
    // for the same declarations must not take their place.
    compose(
        &f,
        &image(&format!(
            "    extra_hosts: []\n  old:\n    image: a:1\n    platform: {}\n    profiles: [old]\n",
            other().platform()
        )),
    );
    let backend = refusals("HACK_NATIVE_HTTPS_PORT", "18443");
    assert_eq!(backend["reviewed"], false);
    assert_eq!(backend["features"], json!([]), "{backend}");
}

#[test]
fn a_managed_home_beyond_the_socket_limit_keeps_the_same_host_checks() {
    let f = fixture();
    let normal = report(&f, &mut command(&f, &["--json"]));
    let long = f.path.join("versions/5.0.0-next.1/native-home");
    assert!(long.as_os_str().len() > 40);
    let managed = report(&f, command(&f, &["--json"]).env("HACK_NATIVE_HOME", &long));
    let check = "native runtime setup";
    assert_eq!(
        row(&managed, check)["status"],
        row(&normal, check)["status"]
    );
    assert_eq!(detail(&managed, check), detail(&normal, check));
    assert!(!long.exists());
}

#[test]
fn a_host_that_cannot_start_a_vm_is_an_error() {
    let f = fixture();
    let setup = |cmd: &mut Command| {
        let data = report(&f, cmd);
        assert_eq!(row(&data, "native runtime setup")["status"], "error");
        detail(&data, "native runtime setup").to_owned()
    };
    let text = setup(command(&f, &["--json"]).env("HACK_NATIVE_HOME", "relative"));
    assert!(text.contains("must be an absolute path"), "{text}");

    std::os::unix::fs::symlink(f.path.join("tools"), f.path.join("l")).unwrap();
    let text = setup(command(&f, &["--json"]).env("HACK_NATIVE_HOME", f.path.join("l/n")));
    assert!(text.contains("home is unsafe"), "{text}");

    let home = f.path.join("n");
    fs::create_dir(&home).unwrap();
    fs::set_permissions(&home, fs::Permissions::from_mode(0o755)).unwrap();
    let text = setup(command(&f, &["--json"]).env("HACK_NATIVE_HOME", &home));
    assert!(text.contains("home is unsafe"), "{text}");

    // A home that is not a directory says nothing about HTTPS or settings.
    let file = f.path.join("docker-compose.yml");
    fs::write(&file, "").unwrap();
    let data = report(&f, command(&f, &["--json"]).env("HACK_NATIVE_HOME", &file));
    assert!(detail(&data, "native runtime setup").contains("home is unsafe"));
    assert_eq!(row(&data, "compose backend features")["status"], "ok");

    agent(&f, other());
    let text = setup(&mut command(&f, &["--json"]));
    assert!(text.contains(guest().platform()), "{text}");
    fs::remove_file(f.path.join("hack-vmm")).unwrap();
    let text = setup(&mut command(&f, &["--json"]));
    assert!(text.contains("bundle is incomplete"), "{text}");
}

#[test]
fn unreadable_project_files_leave_an_incomplete_report() {
    let f = fixture();
    for text in [
        "services: [VALUE_CANARY",
        "services:\n  web: &a\n    image: b\n",
    ] {
        compose(&f, text);
        let data = report(&f, &mut command(&f, &["--json"]));
        let features = row(&data, "compose backend features");
        assert_eq!(features["status"], "warn");
        assert_eq!(features["composeBackend"]["reviewed"], false, "{features}");
        assert!(!data.to_string().contains("VALUE_CANARY"));
        assert!(!detail(&data, "compose backend features").contains("found nothing"));
    }
}

/// Inputs that stop the shared file checks do not hide the other findings, and
/// neither keys, stored values nor a client's program are opened or run.
#[test]
fn private_inputs_and_client_programs_are_left_alone() {
    let f = fixture();
    let dir = f.path.join("app/.hack");
    fs::write(dir.join("web.env"), "TOKEN=VALUE_CANARY\n").unwrap();
    // A key that cannot be read would be an error in the environment key check.
    fs::create_dir(f.path.join("app/.hack.secret.key")).unwrap();
    fs::write(
        f.path.join(".claude.json"),
        format!(
            r#"{{"mcpServers":{{"hack":{{"command":"{}/tools/docker","args":["run"]}}}}}}"#,
            f.path.display()
        ),
    )
    .unwrap();
    compose(
        &f,
        &image("    env_file: web.env\n    volumes: [../:/src]\n"),
    );
    let data = report(
        &f,
        command(&f, &["--json"])
            .env_remove("HACK_NATIVE_SHARED_SOURCE")
            .env("HACK_ENV_SECRET_KEY", "KEY_CANARY"),
    );
    let text = data.to_string();
    assert!(
        !text.contains("CANARY") && !text.contains("env-key"),
        "{text}"
    );
    assert_eq!(
        row(&data, "compose backend features")["composeBackend"],
        json!({"features":[],"nativeUpRefusals":["service_volumes"],"reviewed":false})
    );
    assert_eq!(
        row(&data, "native settings")["nativeSettings"]["warnings"][0],
        "shared_source_not_granted"
    );
    let entries = row(&data, "mcp config")["mcpConfig"]["entries"]
        .as_array()
        .unwrap();
    assert_eq!(entries.len(), 1, "{entries:?}");
    let entry = entries[0].as_object().unwrap();
    assert_eq!(entry["client"], "claude");
    assert_eq!(entry["command"], "~/tools/docker");
    assert_eq!(entry["resolvedPath"], "~/tools/docker");
    assert_eq!(entry["resolvedVersion"], Value::Null);
}

#[test]
fn only_real_refusals_depend_on_a_profile() {
    let f = fixture();
    let features = |cmd: &mut Command| {
        let data = report(&f, cmd);
        let found = row(&data, "compose backend features").clone();
        (found["status"].clone(), found["composeBackend"].clone())
    };
    compose(&f, &image("    extra_hosts: []\n    volumes: []\n"));
    let (status, _) = features(&mut command(&f, &["--json"]));
    assert_eq!(status, "ok");

    // The runtime refuses an invalid declaration on an inactive service too.
    for (service, code) in [
        ("image: a:1\n    build: .", "unsupported_build"),
        ("build: {dockerfile: absent}", "unsupported_build"),
        ("image: a:1\n    platform: linux/s390x", "foreign_platform"),
    ] {
        compose(
            &f,
            &image(&format!("  old:\n    {service}\n    profiles: [old]\n")),
        );
        let (status, backend) = features(&mut command(&f, &["--json"]));
        assert_eq!(status, "warn");
        assert_eq!(
            backend,
            json!({"features":[code],"reviewed":true}),
            "{service}"
        );
    }

    // The runtime also needs every declared env_file, whatever is selected.
    compose(
        &f,
        &image("  old:\n    image: a:1\n    env_file: absent.env\n    profiles: [old]\n"),
    );
    for selection in ["", "old"] {
        let (status, backend) =
            features(command(&f, &["--json"]).env("COMPOSE_PROFILES", selection));
        assert_eq!(status, "warn");
        assert_eq!(
            backend["nativeUpRefusals"],
            json!(["environment_file_input"])
        );
    }

    // Turning builds off does not refuse a build that never starts. A shell
    // selection can lose to a managed layer, so it decides nothing here.
    compose(
        &f,
        &image(
            "  old:\n    build: {context: ., dockerfile: unused/../Dockerfile, args: {MODE: dev}}\n    profiles: [old]\n",
        ),
    );
    let profiled = json!({
        "features":[],"reviewed":true,"profiled":[{"service":"old","feature":"basic_build"}]
    });
    for (key, value) in [
        ("HACK_NATIVE_BUILDS", "0"),
        ("HACK_NATIVE_BUILDS", "1"),
        ("COMPOSE_PROFILES", "old"),
    ] {
        let (status, backend) = features(command(&f, &["--json"]).env(key, value));
        assert_eq!(status, "warn");
        assert_eq!(backend, profiled, "{key}={value}");
    }
}

#[test]
fn an_invalid_service_name_never_reaches_the_terminal() {
    let f = fixture();
    for input in ["env_file: absent.env", "environment: [A=one, A=two]"] {
        compose(
            &f,
            &format!("services:\n  \"bad\\e[2Jname\":\n    image: example/web:1\n    {input}\n"),
        );
        let out = audited(&f, &mut command(&f, &[]));
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(
            !text.contains('\u{1b}') && !text.contains("2Jname"),
            "{text}"
        );
        assert!(text.contains("This review is incomplete"), "{text}");
        assert!(text.contains("problem(s) that they cannot name"), "{text}");
    }
}

/// A signal during the version probe of another installation ends the report
/// without partial output. The companion must not repeat it.
#[test]
fn a_signal_ends_the_report_without_output_or_transfer() {
    let f = fixture();
    f.script(
        "hack-cli-compat",
        &format!("touch {}/transfer; exit 42", f.path.display()),
    );
    f.script("tools/hack", ": >\"$HOME/probing\"; exec sleep 20");
    for signal in [libc::SIGINT, libc::SIGTERM] {
        let child = command(&f, &["--json"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let marker = f.path.join("probing");
        let until = Instant::now() + Duration::from_secs(10);
        while !marker.exists() {
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(5));
        }
        // SAFETY: the child has not been waited for, so its PID is still ours.
        assert_eq!(unsafe { libc::kill(child.id() as i32, signal) }, 0);
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(128 + signal), "{out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
        assert!(!f.path.join("transfer").exists());
        fs::remove_file(marker).unwrap();
    }
}

/// Everything outside the one supported case keeps its previous owner.
#[test]
fn other_selections_keep_their_owner() {
    let f = fixture();
    let transfer = format!("touch {}/transfer; exit 42", f.path.display());
    f.script("hack-cli-compat", &transfer);
    let transferred = |cmd: &mut Command| {
        let out = cmd.output().unwrap();
        let marker = f.path.join("transfer");
        assert_eq!(out.status.code(), Some(42), "{out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
        fs::remove_file(marker).unwrap();
    };
    transferred(command(&f, &["--json"]).env("HACK_VMM_BINARY", f.path.join("hack-vmm")));
    transferred(&mut command(&f, &["--fix"]));
    // A named runtime still answers the pool's questions itself.
    let out = command(&f, &["--json"])
        .env("HACK_NATIVE_BINARY", f.path.join("hack-native"))
        .output()
        .unwrap();
    assert!(!String::from_utf8_lossy(&out.stdout).contains("Not checked for a Direct VM"));
    assert!(f.path.join("forbidden").exists());
    fs::remove_file(f.path.join("forbidden")).unwrap();
    // Without a bundle there is nothing to report about.
    fs::rename(f.path.join("hack-native"), f.path.join("elsewhere")).unwrap();
    transferred(&mut command(&f, &["--json"]));
    fs::rename(f.path.join("elsewhere"), f.path.join("hack-native")).unwrap();
    // Neither a bundle nor a Direct host selects Native by itself.
    fs::write(
        f.path.join("app/.hack/hack.config.json"),
        r#"{"name":"preview"}"#,
    )
    .unwrap();
    let out = command(&f, &["--json"]).output().unwrap();
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(reply["data"]["engine"], "compose");
}
