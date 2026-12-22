//! Never collect host diagnostics. Every external transport, process
//! inventory and service manager is a fixture. macOS unified logging uses
//! an absolute tool path and is tested at the argv boundary instead.
#![cfg(target_os = "linux")]
mod common;
use common::Fixture;
use serde_json::Value;
use std::{
    fs,
    os::unix::fs::{MetadataExt, symlink},
    path::Path,
};

fn doc(file: &Path) -> Value {
    serde_json::from_slice(&fs::read(file).unwrap()).unwrap()
}
fn fixture() -> Fixture {
    let f = Fixture::new();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "name: sample\nservices:\n  web:\n    image: scratch\n",
    )
    .unwrap();
    fs::write(
        f.path.join(".hack/hack.config.json"),
        r#"{"name":"sample","runtime":{"engine":"compose"}}"#,
    )
    .unwrap();
    f.script("docker",r#"
if test -n "${HACK_ENV_SECRET_KEY+x}${HACK_SECRETS_FILE_KEY+x}";then touch "$HOME/leak";exit 66;fi
case "$1" in
   info) echo "unreachable" >&2; exit 47;;
   version) printf '%s\n' '"aarch64"';;
   compose) echo '[]';;
   ps) case "$*" in *label=com.docker.compose.project=sample*) printf '%s\n' 'web_1' 'web-1' 'web_1' '--invalid';; esac;;
   inspect) test "$2" = --type && test "$4" = --format || exit 68;echo '{"State":{"Status":"running"}}';;
   logs) printf '%s\n' "safe output" "DB_PASSWORD=sample-marker";;
   *) exit 0;;
esac
"#);
    f.script("ps", "printf '%s\\n' '123 1 4 docker' '999 1 5 other'");
    for name in [
        "systemctl",
        "journalctl",
        "launchctl",
        "open",
        "xdg-open",
        "ss",
        "netstat",
        "lsof",
        "brew",
        "systemd-detect-virt",
        "getent",
        "ping",
        "curl",
        "dig",
        "git",
    ] {
        f.script(name, "exit 1");
    }
    f.script("hack-cli-compat", r#"touch "$HOME/companion";exit 78"#);
    f
}

#[test]
fn failures_stay_in_the_manifest_and_colliding_container_logs_are_distinct() {
    let f = fixture();
    let result = f
        .cmd()
        .env("HACK_ENV_SECRET_KEY", "fixture")
        .env("HACK_HOME", f.path.join("state"))
        .args(["crash-capture", "--no-interactive", "--since", "1h"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0));
    assert!(!f.path.join("leak").exists());
    let root = fs::read_dir(f.path.join(".tmp"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(root.metadata().unwrap().mode() & 0o777, 0o700);
    let summary = doc(&root.join("summary.json"));
    let meta = doc(&root.join("metadata.json"));
    assert_eq!(meta["logWindow"], "1h");
    assert_eq!(meta["projectName"], "sample");
    assert_eq!(meta["composeProject"], "sample");
    assert_eq!(summary["commandCount"], 19);
    assert!(
        summary["failedCommands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s == "docker_info")
    );
    assert_eq!(
        doc(&root.join("containers.json"))["containers"],
        serde_json::json!(["web_1", "web-1"])
    );
    let manifest = doc(&root.join("commands.json"));
    for item in manifest["results"].as_array().unwrap() {
        let path = Path::new(item["file"].as_str().unwrap());
        assert_eq!(path.parent(), Some(root.as_path()));
        let meta = path.metadata().unwrap();
        assert_eq!(meta.mode() & 0o777, 0o600);
        assert_eq!(item["bytes"], meta.len());
        if item["name"] == "docker_info" {
            assert_eq!(item["exitCode"], 47)
        }
    }
    for name in ["docker-logs-web-1.log", "docker-logs-web-1-2.log"] {
        let text = fs::read_to_string(root.join(name)).unwrap();
        assert!(
            text.contains("safe output")
                && text.contains("[REDACTED]")
                && !text.contains("sample-marker")
        );
    }
    let processes = fs::read_to_string(root.join("ps-orbstack-processes.log")).unwrap();
    assert!(processes.contains("123 1 4 docker") && !processes.contains("999 1 5 other"));
    let readme = fs::read_to_string(root.join("README.txt")).unwrap();
    assert!(
        readme.contains("summary.json")
            && readme.contains("hack doctor --path ")
            && readme.contains("docker_info")
    );
}

#[test]
fn a_symlinked_capture_root_is_not_followed_or_replayed() {
    let f = fixture();
    let other = f.path.join("other");
    fs::create_dir(&other).unwrap();
    symlink(&other, f.path.join(".tmp")).unwrap();
    let result = f.cmd().arg("crash-capture").output().unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert_eq!(fs::read_dir(&other).unwrap().count(), 0);
    assert!(!f.path.join("companion").exists());
    let result = f
        .cmd()
        .arg("crash-capture")
        .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
        .env("HACK_CANDIDATE_DEFAULT", "native")
        .env("HACK_CANDIDATE_CLI_HOME", f.path.join("candidate"))
        .env("HACK_CANDIDATE_NATIVE_HOME", f.path.join("managed"))
        .env("HACK_NATIVE_BINARY", f.path.join("not-installed"))
        .env("HACK_DEBUG", "on")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert_eq!(fs::read_dir(other).unwrap().count(), 0);
    assert!(!f.path.join("companion").exists());
}
