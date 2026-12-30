//! Runs the real `hack-desktop-state` binary against a fake `hack` on PATH,
//! and a private fake daemon, and checks the JSON.
//! Hermetic: no real Hack home, daemon, Docker or network.

#[path = "../src/test_support.rs"]
mod test_support;
use std::path::PathBuf;
use std::process::Command;

fn temp_dir(tag: &str) -> PathBuf {
    // Short on macOS too: the daemon socket must fit in sockaddr_un.
    let d = PathBuf::from("/tmp").join(format!(
        "hack-desktop-dump-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(&d).unwrap();
    d
}

fn serve_snapshot(home: &std::path::Path) -> std::thread::JoinHandle<()> {
    use std::io::Write;
    use std::os::unix::{fs::DirBuilderExt, net::UnixListener};
    let dir = home.join("daemon");
    std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let listener = UnixListener::bind(dir.join("hackd.sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    // The listed checkouts exist: a project whose folder is missing is
    // archived, not listed.
    for name in ["alpha", "beta"] {
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(home.join(name))
            .unwrap();
    }
    let listing = r#"{"runtime_ok":true,"projects":[{"name":"alpha","status":"running","repo_root":"/work/alpha","defined_services":["api"],"runtime":{"services":[{"service":"api","containers":[{"state":"running","status":"Up 5 minutes"}]}]}},{"name":"beta","status":"stopped","repo_root":"/work/beta","defined_services":["web"]}]}"#
        .replace("/work/", &format!("{}/", home.display()));
    std::thread::spawn(move || {
        let bodies = [r#"{"status":"ok","version":"5.0.0"}"#.to_owned(), listing];
        let deadline = std::time::Instant::now() + test_support::DAEMON_BUDGET;
        for body in bodies {
            let (mut stream, _) = loop {
                match listener.accept() {
                    Ok(pair) => break pair,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            && std::time::Instant::now() < deadline =>
                    {
                        std::thread::sleep(std::time::Duration::from_millis(5))
                    }
                    Err(e) => panic!("fake daemon accept failed or timed out: {e}"),
                }
            };
            test_support::read_request(&mut stream, deadline);
            stream
                .set_write_timeout(Some(test_support::remaining(deadline)))
                .unwrap();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
        }
    })
}

#[test]
fn dump_state_reads_the_cli_like_the_app_and_prints_view_models() {
    let bin = temp_dir("bin");
    let home = temp_dir("home");
    let hack = bin.join("hack");
    test_support::script(
        &hack,
        r#"#!/bin/sh
case "$1" in
  version) echo '{"ok":true,"data":{"schema":"hack.version.v1","version":"5.0.0"}}'  ;;
  projects) echo called > "$HACK_HOME/unsafe-listing"; exit 2 ;;
  daemon) printf '{"running":true,"socket_path":"%s/daemon/hackd.sock"}\n' "$HACK_HOME" ;;
  *) echo "unexpected: $*" >&2; exit 2 ;;
esac
"#,
    );
    // Keep macOS first-launch scanning outside the fake daemon's accept
    // deadline, using the same bounded runner as the application.
    hack_desktop_core::runner::CliRunner::new(&hack)
        .with_env("HOME", &home.to_string_lossy())
        .with_env("HACK_HOME", &home.to_string_lossy())
        .with_env("HACK_DAEMON_AUTOSTART_DISABLE", "1")
        .version(std::time::Duration::from_secs(60))
        .unwrap();
    let server = serve_snapshot(&home);

    let out = Command::new(env!("CARGO_BIN_EXE_hack-desktop-state"))
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("HACK_HOME", &home)
        .env("HOME", &home)
        .env("HACK_DAEMON_AUTOSTART_DISABLE", "1")
        .output()
        .unwrap();
    server.join().unwrap();
    assert!(
        !home.join("unsafe-listing").exists(),
        "no registry-writing fallback"
    );
    let _ = std::fs::remove_dir_all(&bin);
    let _ = std::fs::remove_dir_all(&home);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();

    assert_eq!(v["source"]["ok"], true);
    assert_eq!(v["source"]["cli_version"], "5.0.0");
    assert_eq!(v["source"]["daemon"]["version"], "5.0.0");
    assert_eq!(v["list"]["phase"]["phase"], "ready");
    assert_eq!(v["list"]["banners"], serde_json::json!([]));
    assert_eq!(v["list"]["running"][0]["name"], "alpha");
    assert_eq!(v["list"]["stopped"][0]["name"], "beta");
    let details = v["details"].as_array().unwrap();
    assert_eq!(details.len(), 2);
    assert_eq!(details[0]["name"], "alpha");
    assert_eq!(details[0]["state"]["state"], "running");
    assert_eq!(details[0]["services"][0]["name"], "api");
    assert_eq!(details[1]["state"]["state"], "stopped");
}

#[test]
fn dump_state_without_hack_reports_the_missing_cli() {
    let empty = temp_dir("empty");
    let out = Command::new(env!("CARGO_BIN_EXE_hack-desktop-state"))
        .env("PATH", empty.display().to_string())
        .env("HACK_HOME", &empty)
        .env("HOME", &empty)
        .env("HACK_DAEMON_AUTOSTART_DISABLE", "1")
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&empty);
    assert!(out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["source"]["ok"], false);
    assert_eq!(v["list"]["phase"]["phase"], "cli_missing");
}

#[test]
fn unreadable_daemon_never_runs_the_registry_writing_cli_listing() {
    let home = temp_dir("observe");
    let hack = home.join("hack");
    test_support::script(
        &hack,
        // `daemon status` is a read the app makes to find hackd; anything
        // else (the registry-writing `projects` above all) is unexpected.
        "#!/bin/sh\ncase \"$1\" in version) echo '{\"ok\":true,\"data\":{\"schema\":\"hack.version.v1\",\"version\":\"5.0.0\"}}';; daemon) [ \"$2\" = status ] || echo called > \"$HACK_HOME/unexpected\"; exit 1;; *) echo called > \"$HACK_HOME/unexpected\"; exit 1;; esac\n",
    );
    let out = Command::new(env!("CARGO_BIN_EXE_hack-desktop-state"))
        .env("PATH", &home)
        .env("HOME", &home)
        .env("HACK_HOME", &home)
        .env("HACK_DAEMON_AUTOSTART_DISABLE", "1")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(!home.join("unexpected").exists());
    let body: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(body["source"]["ok"], false);
    assert_eq!(body["source"]["error"], "DaemonUnreadable");
    assert_eq!(body["list"]["phase"]["phase"], "error");
    assert_eq!(body["list"]["phase"]["code"], "E_APP_DAEMON_UNREADABLE");
    assert_eq!(body["list"]["banners"][0]["banner"], "daemon_unreadable");
    std::fs::remove_dir_all(home).unwrap();
}

fn recovery_script(hack: &std::path::Path, action: &str) {
    test_support::script(
        hack,
        format!(
            r#"#!/bin/sh
if [ "$*" = "daemon status --json" ]; then
    echo '{{"status":"running","running":true,"version":"5.0.0","cli_version":"5.0.0","api_compatible":true}}'
    exit 0
fi
{action}
"#
        ),
    );
}

#[test]
fn daemon_recovery_preflights_restart_and_checks_the_requested_commands_exit() {
    use hack_desktop_core::runner::CliRunner;
    use hack_desktop_core::source::{DaemonRecovery, LiveSource, Source};
    let home = temp_dir("recover");
    let hack = home.join("hack");
    recovery_script(
        &hack,
        "printf '%s' \"$*\" > \"$HACK_HOME/called\"\nif [ \"$2\" = restart ]; then echo 'daemon could not restart' >&2; exit 1; fi\n",
    );
    let source = LiveSource {
        cache: Default::default(),
        runner: CliRunner::new(hack)
            .with_env("HOME", home.to_str().unwrap())
            .with_env("HACK_HOME", home.to_str().unwrap())
            .with_env("HACK_DAEMON_AUTOSTART_DISABLE", "1"),
        daemon: None,
    };
    assert!(!home.join("called").exists());
    source.recover_daemon(DaemonRecovery::Start).unwrap();
    assert_eq!(
        std::fs::read_to_string(home.join("called")).unwrap(),
        "daemon start --no-interactive"
    );
    let error = source.recover_daemon(DaemonRecovery::Restart).unwrap_err();
    assert!(error.contains("daemon could not restart"));
    assert_eq!(
        std::fs::read_to_string(home.join("called")).unwrap(),
        "daemon restart --no-interactive"
    );
    std::fs::remove_dir_all(home).unwrap();
}

/// The owner has several installs: a recovery must start hackd from the
/// selected CLI, in its checked context, never from whatever `hack` the CLI
/// finds first when it invokes itself.
#[test]
fn daemon_recovery_runs_the_selected_cli_in_its_checked_context() {
    use hack_desktop_core::runner::CliRunner;
    use hack_desktop_core::source::{DaemonRecovery, LiveSource, Source};
    let home = temp_dir("recover-checked");
    let hack = home.join("hack");
    recovery_script(
        &hack,
        "{ echo \"mcp=$HACK_MCP_COMMAND\"; echo \"stray=${STRAY_SETTING:-unset}\"; echo \"home=$HACK_HOME\"; } > \"$HACK_HOME/env\"\necho 'stdout diagnostic: socket in use'\necho 'stderr detail' >&2\nexit 1\n",
    );
    let source = LiveSource {
        cache: Default::default(),
        runner: CliRunner::new(&hack)
            .with_env("HOME", home.to_str().unwrap())
            .with_env("HACK_HOME", home.to_str().unwrap())
            .with_env("HACK_DAEMON_AUTOSTART_DISABLE", "1")
            .with_env("STRAY_SETTING", "from the app's environment"),
        daemon: None,
    };
    let error = source.recover_daemon(DaemonRecovery::Restart).unwrap_err();
    let env = std::fs::read_to_string(home.join("env")).unwrap();
    assert!(
        env.contains(&format!("mcp={}\n", hack.display())),
        "HACK_MCP_COMMAND names the selected CLI: {env}"
    );
    assert!(
        env.contains("stray=unset\n"),
        "only the checked allowlist: {env}"
    );
    assert!(env.contains(&format!("home={}\n", home.display())), "{env}");
    assert!(error.contains("stderr detail"), "{error}");
    assert!(
        error.contains("stdout diagnostic: socket in use"),
        "{error}"
    );
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn setup_fixture_cli_never_resolves_hack() {
    let home = temp_dir("setup-offline");
    let output = Command::new(env!("CARGO_BIN_EXE_hack-desktop-state"))
        .args(["--setup-fixture", "native-unknown"])
        .env("PATH", &home)
        .env("HOME", &home)
        .env("HACK_HOME", &home)
        .env("HACK_DAEMON_AUTOSTART_DISABLE", "1")
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&home);
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        report["cards"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "native:sample" && c["status"] == "Unknown")
    );
}

#[test]
fn several_reads_in_one_process_report_each_reads_steps() {
    let home = temp_dir("reads");
    let hack = home.join("hack");
    test_support::script(
        &hack,
        "#!/bin/sh\ncase \"$1\" in version) echo '{\"ok\":true,\"data\":{\"schema\":\"hack.version.v1\",\"version\":\"5.0.0\"}}';; *) exit 1;; esac\n",
    );
    let out = Command::new(env!("CARGO_BIN_EXE_hack-desktop-state"))
        .args(["--reads", "3", "--compact"])
        .env("PATH", &home)
        .env("HOME", &home)
        .env("HACK_HOME", &home)
        .env("HACK_DAEMON_AUTOSTART_DISABLE", "1")
        .output()
        .unwrap();
    std::fs::remove_dir_all(&home).unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let body: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let reads = body["reads"].as_array().expect("reads");
    assert_eq!(reads.len(), 3);
    for read in reads {
        assert!(read["read_ms"].is_u64());
        assert!(!read["steps"].as_array().unwrap().is_empty());
    }
    // Out of range is refused.
    let bad = Command::new(env!("CARGO_BIN_EXE_hack-desktop-state"))
        .args(["--reads", "0"])
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(2));
}
