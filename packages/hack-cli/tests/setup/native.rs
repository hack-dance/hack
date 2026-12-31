//! Real CLI and terminal. The adjacent installer records requests without
//! downloading assets, inspecting the user home or running a VM.
use super::{Fixture, PathBuf, PermissionsExt, Pty, fs, symlink};
use std::process::Command;
#[path = "../common/offline_setup.rs"]
mod offline_setup;

const DOWNLOAD: &str = "Download and prepare these pinned files?";
const SHARE: &str = "including ignored files?";
const GOOD: &str = r#"echo "$*" >> "$HOME/calls"
printf '%s\n' '{"status":"installed","builder":"installed"}'"#;

fn fixture() -> Fixture {
    let f = project_fixture();
    f.script("hack-native", GOOD);
    f
}

fn project_fixture() -> Fixture {
    let f = Fixture::new();
    let dir = f.path.join("checkout/.hack");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("hack.config.json"), br#"{"name":"other"}"#).unwrap();
    fs::write(
        dir.join("docker-compose.yml"),
        "name: local_app\nservices: {}\n",
    )
    .unwrap();
    f
}

fn command(f: &Fixture) -> Command {
    let mut command = f.cmd();
    command
        .current_dir(f.path.join("checkout"))
        .env("HACK_NATIVE_BINARY", f.path.join("hack-native"))
        .env("HACK_NATIVE_HOME", f.path.join("uninitialized"))
        .args(["native", "setup"]);
    command
}

fn grant(f: &Fixture) -> PathBuf {
    f.path.join(".config/hack/native/local-app/settings.json")
}

fn offline(f: &Fixture) -> Command {
    let mut c = command(f);
    c.args([
        "--engine-archive",
        "engine",
        "--network-tools-directory",
        "tools",
    ]);
    c
}

#[test]
fn separate_download_and_checkout_decisions_with_private_publication() {
    let f = fixture();
    let mut tty = Pty::spawn(&mut command(&f));
    tty.until(|p| p.sent(DOWNLOAD) && p.sent("SHA-256"));
    assert!(!f.path.join("calls").exists());
    tty.send(b"y");
    tty.until(|p| p.sent(SHARE));
    assert!(tty.sent("Native runtime is set up."));
    assert!(tty.sent(grant(&f).to_str().unwrap()));
    assert!(!f.path.join(".config").exists());
    tty.send(b"y");
    tty.expect_exit(0);
    let calls = fs::read_to_string(f.path.join("calls")).unwrap();
    assert_eq!(calls.lines().count(), 1);
    assert!(calls.contains("--accept-downloads"));
    let path = grant(&f);
    let value: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        value,
        serde_json::json!({
            "version":1,"sharedSource":true,"projectRoots":[f.path.join("checkout")]
        })
    );
    assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(
        path.parent()
            .unwrap()
            .metadata()
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    let mut again = Pty::spawn(&mut offline(&f));
    again.expect_exit(0);
    assert!(!again.sent(SHARE));
}

const AUTHORED: &[u8] = br#"{"schema_version":1,"name":"local_app","services":{"web":{"image":"example/web:1","mounts":[{"source":".","target":"/app","access":"read-only"}]}}}"#;

/// Replace the Compose project with the format a default `hack init` writes.
fn author(f: &Fixture) {
    let dir = f.path.join("checkout/.hack");
    fs::remove_file(dir.join("docker-compose.yml")).unwrap();
    fs::write(dir.join("hack.config.json"), AUTHORED).unwrap();
}

fn check_grant(f: &Fixture) {
    let path = grant(f);
    let value: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        value,
        serde_json::json!({
            "version":1,"sharedSource":true,"projectRoots":[f.path.join("checkout")]
        })
    );
    assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
}

#[test]
fn setup_offers_a_native_format_checkout_and_ignores_an_invalid_one() {
    let f = fixture();
    author(&f);
    let mut tty = Pty::spawn(&mut offline(&f));
    tty.until(|p| p.sent(SHARE));
    assert!(tty.sent(grant(&f).to_str().unwrap()));
    tty.send(b"y");
    tty.expect_exit(0);
    check_grant(&f);
    fs::remove_dir_all(f.path.join(".config")).unwrap();
    fs::write(
        f.path.join("checkout/.hack/hack.config.json"),
        br#"{"schema_version":1}"#,
    )
    .unwrap();
    let mut tty = Pty::spawn(&mut offline(&f));
    tty.expect_exit(0);
    assert!(!tty.sent(SHARE));
    assert!(!f.path.join(".config").exists());
}

/// The first request a start makes prepares the home. Record it and wait, so
/// the test ends there. Any other engine leaves a marker.
fn start_fixture() -> Fixture {
    let f = project_fixture();
    fs::write(
        f.path.join("checkout/.hack/docker-compose.yml"),
        "name: local_app\nservices:\n  web:\n    image: example/web:1\n",
    )
    .unwrap();
    f.script(
        "hack-native",
        "echo \"$*\" >> \"$HOME/calls\"\nexec sleep 5",
    );
    for name in ["hack-vmm", "hack-image-store", "hack-vm-agent"] {
        f.script(name, "exit 2");
    }
    for name in ["docker", "hack-cli-compat"] {
        f.script(name, "touch \"$HOME/other\"; exit 75");
    }
    f
}

fn start(f: &Fixture, args: &[&str]) -> Command {
    let mut command = f.cmd();
    command
        .current_dir(f.path.join("checkout"))
        .env("HACK_RUNTIME_BACKEND", "native")
        .env("HACK_NATIVE_HOME", f.path.join("uninitialized"))
        .arg("up")
        .args(args);
    command
}

#[test]
fn first_up_asks_once_before_any_runtime_request() {
    for authored in [false, true] {
        let f = start_fixture();
        if authored {
            author(&f);
        }
        let untouched = || {
            for name in [".config", "calls", "other", "uninitialized"] {
                assert!(!f.path.join(name).exists(), "{name}, authored {authored}");
            }
        };
        for (key, refused) in [(b"\r", true), (b"n", true), (b"\x03", false)] {
            let mut tty = Pty::spawn(&mut start(&f, &["--detach"]));
            tty.until(|p| p.sent(SHARE));
            assert!(tty.sent(grant(&f).to_str().unwrap()));
            untouched();
            tty.send(key);
            tty.expect_exit(1);
            assert_eq!(tty.sent("HACK_NATIVE_SHARED_SOURCE=1"), refused);
            untouched();
        }
        let mut tty = Pty::spawn(&mut start(&f, &["--detach"]));
        tty.until(|p| p.sent(SHARE));
        untouched();
        tty.send(b"y");
        let calls = f.path.join("calls");
        tty.until(|_| fs::read_to_string(&calls).is_ok_and(|s| s.contains("prepare-home")));
        check_grant(&f);
        assert!(!f.path.join("other").exists());
        drop(tty);
        // The saved grant answers the next start.
        fs::remove_file(&calls).unwrap();
        let mut tty = Pty::spawn(&mut start(&f, &["--detach"]));
        tty.until(|_| fs::read_to_string(&calls).is_ok_and(|s| s.contains("prepare-home")));
        assert!(!tty.sent(SHARE));
    }
}

#[test]
fn up_never_asks_when_it_cannot_or_when_settings_already_decide() {
    let f = start_fixture();
    author(&f);
    let refuse = |command: &mut Command| {
        let mut tty = Pty::spawn(command);
        tty.expect_exit(1);
        assert!(!tty.sent(SHARE));
        assert!(tty.sent("HACK_NATIVE_SHARED_SOURCE=1"));
        assert!(!f.path.join("calls").exists());
    };
    refuse(&mut start(&f, &["--json"]));
    refuse(&mut start(&f, &["--no-interactive"]));
    refuse(start(&f, &[]).env("HACK_NATIVE_SHARED_SOURCE", "0"));
    assert!(!f.path.join(".config").exists());
    let path = grant(&f);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::set_permissions(path.parent().unwrap(), fs::Permissions::from_mode(0o700)).unwrap();
    let declined = serde_json::json!({
        "version":1,"sharedSource":false,"projectRoots":[f.path.join("checkout")]
    })
    .to_string();
    fs::write(&path, &declined).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    refuse(&mut start(&f, &[]));
    assert_eq!(fs::read_to_string(&path).unwrap(), declined);
}

#[test]
fn a_checkout_edited_at_the_up_prompt_receives_no_grant() {
    let f = start_fixture();
    author(&f);
    let mut tty = Pty::spawn(&mut start(&f, &["--detach"]));
    tty.until(|p| p.sent(SHARE));
    let file = f.path.join("checkout/.hack/hack.config.json");
    let other = String::from_utf8(AUTHORED.to_vec()).unwrap();
    fs::write(file, other.replace("local_app", "someone_else")).unwrap();
    tty.send(b"y");
    tty.expect_exit(1);
    assert!(tty.sent("Nothing was started."));
    for name in [".config", "calls", "other"] {
        assert!(!f.path.join(name).exists());
    }
}

#[test]
fn decline_or_cancel_cannot_run_the_installer() {
    let f = fixture();
    for key in [b"\r", b"n", b"\x03"] {
        let mut tty = Pty::spawn(&mut command(&f));
        tty.until(|p| p.sent(DOWNLOAD));
        tty.send(key);
        tty.expect_exit(1);
        if key != b"\x03" {
            assert!(tty.sent("Pinned downloads declined"));
        }
        assert!(!tty.sent(SHARE));
        assert!(!f.path.join("calls").exists());
        assert!(!f.path.join(".config").exists());
    }
}

#[test]
fn no_grant_after_cancel_late_checkout_change_or_existing_grant() {
    let f = fixture();
    for (choice, code) in [(b"\r", 0), (b"\x03", 1)] {
        let mut tty = Pty::spawn(&mut offline(&f));
        tty.until(|p| p.sent(SHARE));
        assert!(!tty.sent("Pinned downloads"));
        tty.send(choice);
        tty.expect_exit(code);
        assert!(!f.path.join(".config").exists());
    }
    let mut tty = Pty::spawn(&mut offline(&f));
    tty.until(|p| p.sent(SHARE));
    let file = f.path.join("checkout/.hack/docker-compose.yml");
    fs::write(&file, "name: someone-else\nservices: {}\n").unwrap();
    tty.send(b"y");
    tty.expect_exit(1);
    assert!(!f.path.join(".config").exists());
    fs::write(&file, "name: local_app\nservices: {}\n").unwrap();
    let mut tty = Pty::spawn(&mut offline(&f));
    tty.until(|p| p.sent(SHARE));
    let target = grant(&f);
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    fs::write(&target, "concurrent").unwrap();
    tty.send(b"y");
    tty.expect_exit(0);
    assert_eq!(fs::read(&target).unwrap(), b"concurrent");
    let calls = fs::read_to_string(f.path.join("calls")).unwrap();
    assert_eq!(calls.lines().count(), 4);
    assert!(!calls.contains("--accept-downloads"));
}

#[test]
fn checkout_cannot_receive_its_own_grant_even_through_a_link() {
    let f = fixture();
    let mut tty = Pty::spawn(&mut offline(&f));
    tty.until(|p| p.sent(SHARE));
    symlink(f.path.join("checkout"), f.path.join(".config")).unwrap();
    tty.send(b"y");
    tty.expect_exit(1);
    assert!(!f.path.join("checkout/hack").exists());
}

#[test]
fn changes_at_the_download_prompt_do_not_transfer_consent() {
    let f = fixture();
    let mut tty = Pty::spawn(&mut command(&f));
    tty.until(|p| p.sent(DOWNLOAD));
    fs::rename(f.path.join("hack-native"), f.path.join("previous")).unwrap();
    f.script("hack-native", GOOD);
    tty.send(b"y");
    tty.expect_exit(1);
    assert!(!f.path.join("calls").exists());
}

#[test]
fn only_a_confirmed_interactive_setup_offers_the_current_project() {
    let f = fixture();
    for command in [
        offline(&f).env("HACK_NATIVE_SHARED_SOURCE", "0"),
        offline(&f).arg("--no-interactive"),
        offline(&f).arg("--json"),
        offline(&f).current_dir(&f.path),
    ] {
        let mut tty = Pty::spawn(command);
        tty.expect_exit(0);
        assert!(!tty.sent(SHARE));
        assert!(!tty.sent(DOWNLOAD));
    }
    f.script(
        "hack-native",
        r#"echo failed >> "$HOME/calls";printf '%s' '{}'"#,
    );
    let mut tty = Pty::spawn(&mut offline(&f));
    tty.expect_exit(1);
    assert!(!tty.sent(SHARE));
    assert!(tty.sent("No request was replayed."));
    assert_eq!(
        fs::read_to_string(f.path.join("calls"))
            .unwrap()
            .lines()
            .count(),
        5
    );
    assert!(!f.path.join(".config").exists());
}

/// The real standard release binds an eligible project before dispatch.
/// A simulated empty Docker inventory proves only the selection decision.
/// The Rust CLI has no companion. Neither client starts a project or VM.
#[test]
#[ignore = "requires installed standard Apple Silicon Rust and TypeScript CLIs"]
fn installed_doctor_keeps_the_default_selection_for_both_project_formats() {
    use std::{env, path::Path};
    let rust = PathBuf::from(env::var_os("HACK_TEST_DIRECT_CLI").unwrap());
    let reference = PathBuf::from(env::var_os("HACK_TEST_DIRECT_REFERENCE").unwrap());
    for authored in [true, false] {
        let f = Fixture::new();
        let root = f.path.join("checkout");
        fs::create_dir(f.path.join("state")).unwrap();
        // Do not put the test harness's Cargo build on PATH. The version
        // probe has a separate timeout, independent of engine selection.
        let tools = f.path.join("tools");
        fs::create_dir(&tools).unwrap();
        let dir = root.join(".hack");
        fs::create_dir_all(&dir).unwrap();
        if authored {
            fs::write(dir.join("hack.project.json"),br#"{"schema_version":1,"name":"fixture","services":{"web":{"image":"alpine:3.21"}}}"#).unwrap();
        } else {
            fs::write(dir.join("hack.config.json"), br#"{"name":"fixture"}"#).unwrap();
            fs::write(
                dir.join("docker-compose.yml"),
                "name: fixture\nservices:\n  web: {image: 'alpine:3.21'}\n",
            )
            .unwrap();
        }
        f.script(
            "tools/docker",
            r#"
case "$1" in
  info) echo test-daemon;;
  ps) :;;
  context) test "$2" = show || exit 81; echo default;;
  volume|container) test "$2" = ls || exit 82;;
  *) touch "$HOME/forbidden"; exit 83;;
esac
echo "$1" >> "$HOME/inventory""#,
        );
        let run = |cli: &Path| {
            let out = f
                .command_at(cli)
                .env(
                    "PATH",
                    format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", tools.display()),
                )
                .current_dir(&root)
                .env("HACK_HOME", f.path.join("state"))
                .env("HACK_NATIVE_HOME", f.path.join("native"))
                .env("HACK_NO_INTERACTIVE", "1")
                .env("DOCKER_HOST", format!("unix://{}/unused", f.path.display()))
                .args(["doctor", "--json"])
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "doctor exit {:?}, authored {authored}",
                out.status.code()
            );
            assert!(!f.path.join("forbidden").exists());
            let mut reply: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
            let data = &mut reply["data"];
            assert_eq!(data["engine"], "native");
            assert_eq!(data["engine_source"], "default");
            assert_eq!(data["engine_reason"], "eligible");
            let checks = data["checks"].as_array_mut().unwrap();
            let marker = if authored {
                "native config"
            } else {
                "native image builder"
            };
            assert!(checks.iter().any(|row| row["id"] == marker));
            assert!(!f.path.join("native").exists());
            for row in checks {
                assert!(row.as_object_mut().unwrap().remove("durationMs").is_some());
            }
            reply
        };
        assert_eq!(run(&rust), run(&reference));
        for args in [
            ["doctor", "--disk", "--json"],
            ["native", "disk-usage", "--json"],
        ] {
            let inspect = |cli: &Path| {
                let out = f
                    .command_at(cli)
                    .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
                    .env("HACK_HOME", f.path.join("state"))
                    .env("HACK_NATIVE_HOME", f.path.join("native"))
                    .env("DOCKER_HOST", format!("unix://{}/unused", f.path.display()))
                    .args(args)
                    .output()
                    .unwrap();
                assert_eq!(out.status.code(), Some(1));
                assert!(!f.path.join("native").exists());
                serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
            };
            assert_eq!(inspect(&rust), inspect(&reference));
        }
    }
}

/// Neither CLI has permission to download in this test. The negative
/// cases exercise real selection and inspection before the offline install.
#[test]
#[ignore = "requires installed Apple Silicon Rust and TypeScript CLIs and the matching pinned offline files"]
fn installed_offline_setup_matches_the_reference() {
    use std::{env, path::Path};
    let required = |key| {
        let path = PathBuf::from(env::var_os(key).expect("installed setup fixture"));
        assert!(path.is_absolute());
        path
    };
    let rust = required("HACK_TEST_DIRECT_CLI");
    let reference = required("HACK_TEST_DIRECT_REFERENCE");
    let run = |cli: &Path| {
        let f = project_fixture();
        let home = f.path.join("native");
        let setup = || {
            let mut cmd = f.command_at(cli);
            cmd.current_dir(f.path.join("checkout"))
                .env("HACK_NATIVE_HOME", &home)
                .env("DOCKER_HOST", format!("unix://{}/unused", f.path.display()))
                .args(["native", "setup"]);
            cmd
        };
        let result = setup().arg("--json").output().unwrap();
        assert_eq!(result.status.code(), Some(1));
        let refusal: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(refusal["error"]["code"], "E_INTERACTIVE_REQUIRED");
        let mut no = Pty::spawn(&mut setup());
        no.until(|p| p.sent(DOWNLOAD) && p.sent("SHA-256"));
        no.send(b"n");
        no.expect_exit(1);
        assert!(no.sent("Pinned downloads declined"));
        assert!(!home.exists());
        assert!(!grant(&f).exists());
        offline_setup::accept_share(&mut setup());
        let path = grant(&f);
        let record = fs::read_to_string(&path).unwrap();
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        let check: serde_json::Value = serde_json::from_str(&record).unwrap();
        assert_eq!(
            check["projectRoots"],
            serde_json::json!([f.path.join("checkout")])
        );
        assert_eq!(check["sharedSource"], true);
        let reuse = setup().arg("--json").output().unwrap();
        assert!(reuse.status.success());
        let receipt: serde_json::Value = serde_json::from_slice(&reuse.stdout).unwrap();
        assert_eq!(receipt["status"], "reused");
        assert_eq!(receipt["builder"], "reused");
        assert!(reuse.stderr.is_empty());
        assert!(!home.join(".hack-local/pool").exists());
        assert!(!home.join(".hack-local/direct").exists());
        (refusal, record.replace(f.path.to_str().unwrap(), "ROOT"))
    };
    assert_eq!(run(&rust), run(&reference));
}
