//! The first doctor on a Linux host with Compose and an unused Hack home.
//! Docker is simulated. The user directory contains no project or setup.
//! Host name lookups use the machine's resolver. The comparison accepts
//! only a rotating public answer for the one name with a public zone.
#![cfg(target_os = "linux")]
mod common;
#[path = "common/pty.rs"]
mod pty;
#[path = "doctor_outside/rotation.rs"]
mod rotation;
use common::Fixture;
use pty::Pty;
use serde_json::{Value, json};
use std::{
    env, fs,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

const DOCKER: &str = r#"
printf '%s\n' "$*" >>"$FIXTURE/docker"
case "$*" in
    info) exit "${ENGINE:-0}" ;;
    'compose version --short') echo 2.33.0 ;;
    'network inspect hack-dev') echo '[{"IPAM":{"Config":[{"Subnet":"172.30.0.0/16"}]}}]' ;;
    'network inspect hack-logging') echo '[{}]' ;;
    'ps --quiet --no-trunc --filter '*) ;;
    *) touch "$FIXTURE/forbidden"; exit 90 ;;
esac"#;

fn fixture() -> Fixture {
    let f = Fixture::new();
    fs::remove_dir_all(f.path.join(".hack")).unwrap();
    for dir in ["user/work", "tools", "tmp"] {
        fs::create_dir_all(f.path.join(dir)).unwrap();
    }
    fs::set_permissions(f.path.join("user"), fs::Permissions::from_mode(0o700)).unwrap();
    f.script("tools/docker", DOCKER);
    f.script("tools/tmux", "touch \"$FIXTURE/forbidden\"");
    f.script(
        "hack-cli-compat",
        "echo \"$*\" >>\"$FIXTURE/transfer\"; exit 42",
    );
    f
}

fn command(f: &Fixture, args: &[&str]) -> Command {
    let mut cmd = f.cmd();
    cmd.current_dir(f.path.join("user/work"))
        .env("HOME", f.path.join("user"))
        .env("PATH", f.path.join("tools"))
        .env("TMPDIR", f.path.join("tmp"))
        .env("FIXTURE", &f.path)
        .env("RES_OPTIONS", "timeout:1 attempts:1")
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

/// The whole audit ran here, once, without changing the user's files.
fn audited(f: &Fixture, cmd: &mut Command, code: i32) -> Output {
    let before = files(&f.path.join("user"));
    let out = cmd.stdin(Stdio::null()).output().unwrap();
    assert_eq!(out.status.code(), Some(code), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    assert_eq!(files(&f.path.join("user")), before);
    for name in ["transfer", "forbidden"] {
        assert!(!f.path.join(name).exists(), "{name}: {out:?}");
    }
    out
}

fn calls(f: &Fixture) -> Vec<String> {
    fs::read_to_string(f.path.join("docker"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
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

fn json_report(out: &Output) -> Value {
    let mut body: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(body["ok"], true);
    body["data"].take()
}

#[test]
fn an_explicit_global_config_selects_the_registry_even_before_setup() {
    let f = fixture();
    let home = f.path.join("user/unused");
    let config = f.path.join("user/settings/config.json");
    let registry = config.with_file_name("projects.json");
    fs::create_dir(config.parent().unwrap()).unwrap();
    let stale = f.path.join("gone");
    let body = json!({"version":1,"projects":[{
        "id":"gone","name":"gone","repoRoot":stale,
        "projectDir":stale.join(".hack"),"projectDirName":".hack",
        "createdAt":"2026-01-01T00:00:00.000Z"
    }]})
    .to_string();
    fs::write(&registry, &body).unwrap();
    // The registry lookup follows the same path as projects, including
    // a parent component that comes after a directory symlink.
    let nested = f.path.join("user/settings/nested");
    fs::create_dir(&nested).unwrap();
    symlink(&nested, f.path.join("user/link")).unwrap();
    for config in [config, f.path.join("user/link/../config.json")] {
        let mut cmd = command(&f, &["--json"]);
        cmd.env("HACK_HOME", &home)
            .env("HACK_GLOBAL_CONFIG_PATH", &config);
        let report = json_report(&audited(&f, &mut cmd, 0));
        let warning = row(&report, "project registry");
        assert_eq!(warning["status"], "warn", "{warning}");
        assert!(
            warning["detail"]
                .as_str()
                .unwrap()
                .contains("1 stale project entry.")
        );
        assert_eq!(fs::read_to_string(&registry).unwrap(), body);
        assert!(!config.exists());
    }
    assert!(!home.exists());
}

#[test]
fn an_unused_home_gets_every_check_without_the_companion() {
    let f = fixture();
    let data = json_report(&audited(&f, &mut command(&f, &["--json"]), 0));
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
            "browser local network",
            "hack binaries",
            "mcp config",
            "bun",
            "docker",
            "docker compose",
            "brew (optional)",
            "dnsmasq (optional)",
            "mkcert (optional)",
            "fzf (optional)",
            "tmux (sessions)",
            "mutagen",
            "go (optional)",
            "caddy (optional)",
            "asdf (optional)",
            "docker daemon",
            "network:hack-dev",
            "network:hack-logging",
            "network:hack-dev subnet",
            "project registry",
            "global files",
            "daemon",
            "autostart login service",
            "daemon service",
            "gateway config",
            "gateway tokens",
            "linux dns route",
            "dns:hack.local",
            "dns:hack",
            "dns:hack.gy",
            "grafana",
            "proxy ports",
            "proxy network",
            "coredns forwarding",
            "caddy local ca",
            "local ca trust",
            "project",
            "sessions mux",
            "DEV_HOST",
            "env mode",
            "secrets hygiene",
        ]
    );
    for status in ["ok", "warn", "error"] {
        let count = data["checks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["status"] == status)
            .count();
        assert_eq!(data["counts"][status], count, "{status}");
    }
    assert_eq!(data["engine"], "compose");
    assert_eq!(data["schema"], 1);
    assert_eq!(row(&data, "docker compose")["detail"], "2.33.0");
    assert_eq!(row(&data, "secrets hygiene")["scope"], "machine");
    assert_eq!(row(&data, "local ca trust")["caTrust"]["state"], "unknown");
    assert_eq!(row(&data, "network:hack-dev subnet")["status"], "ok");
    // Reads only. The proxy identity is checked once for its published
    // ports and once for the CA export.
    let calls = calls(&f);
    assert_eq!(calls.len(), 7, "{calls:?}");
    assert_eq!(calls.iter().filter(|c| c.starts_with("ps ")).count(), 2);
}

#[test]
fn text_names_the_engine_and_failures_set_the_exit_code() {
    let f = fixture();
    let run = |cmd: &mut Command, code| String::from_utf8(audited(&f, cmd, code).stdout).unwrap();
    let healthy = run(&mut command(&f, &["--no-interactive"]), 0);
    assert!(healthy.starts_with(
        "Engine: Compose (default)\nDoctor checks complete (48 checks)\n\nDoctor summary\n"
    ));
    assert!(healthy.contains("\nRecovery workflow\n  1. Fix now:\n     - `hack daemon start`\n"));
    assert!(!healthy.contains("Fix the errors above"));

    let failed = run(
        command(&f, &["--path", "."])
            .env("ENGINE", "1")
            .env("HACK_RUNTIME_BACKEND", "compose")
            .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next"),
        1,
    );
    // A candidate reports no login service.
    assert!(failed.starts_with(
        "Engine: Compose (HACK_RUNTIME_BACKEND)\nDoctor checks complete (47 checks)\n"
    ));
    assert!(failed.contains("docker daemon: Docker daemon is not reachable"));
    assert!(failed.contains("│  Fix the errors above, then rerun: hack doctor  │\n"));

    fs::remove_file(f.path.join("tools/docker")).unwrap();
    let missing = run(&mut command(&f, &[]), 1);
    assert!(missing.contains("- docker: Not found in PATH\n"));
    assert!(missing.contains("- docker daemon: Executable not found in $PATH: \"docker\"\n"));
}

#[test]
fn a_linked_home_still_gets_the_dns_route() {
    let f = fixture();
    symlink(f.path.join("user"), f.path.join("linked")).unwrap();
    let mut cmd = command(&f, &["--json"]);
    let data = json_report(&audited(&f, cmd.env("HOME", f.path.join("linked")), 0));
    let detail = row(&data, "linux dns route")["detail"].as_str().unwrap();
    assert!(!detail.contains("could not be inspected"), "{detail}");
}

#[test]
fn mutagen_runs_from_the_exact_non_unicode_directory_it_was_found_in() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let f = fixture();
    f.script("tools/mutagen", "echo exact");
    let exact = f.path.join(OsStr::from_bytes(b"tools-\xff"));
    let lossy = exact.to_string_lossy().into_owned();
    fs::rename(f.path.join("tools"), &exact).unwrap();
    fs::create_dir(&lossy).unwrap();
    let decoy = Path::new(&lossy).join("mutagen");
    fs::write(&decoy, "#!/bin/sh\n: >\"$FIXTURE/forbidden\"\n").unwrap();
    fs::set_permissions(&decoy, fs::Permissions::from_mode(0o700)).unwrap();
    let mut cmd = command(&f, &["--json"]);
    let data = json_report(&audited(&f, cmd.env("PATH", &exact), 0));
    assert_eq!(row(&data, "mutagen")["detail"], "exact");
    // The proxy checks accept the same Docker path as the other requests.
    assert_eq!(calls(&f).len(), 7);
}

/// An empty PATH entry means the current directory to execvp, but not to
/// the lookup that found the reported file.
#[test]
fn an_empty_path_entry_never_runs_docker_from_the_current_directory() {
    let f = fixture();
    let decoy = f.path.join("user/work/docker");
    fs::write(&decoy, "#!/bin/sh\n: >\"$FIXTURE/forbidden\"\n").unwrap();
    fs::set_permissions(&decoy, fs::Permissions::from_mode(0o700)).unwrap();
    let tools = f.path.join("tools");
    let tools = tools.to_str().unwrap();
    for path in [
        format!(":{tools}"),
        format!("/absent::{tools}"),
        format!("{tools}:"),
    ] {
        let data = json_report(&audited(&f, command(&f, &["--json"]).env("PATH", &path), 0));
        assert_eq!(row(&data, "docker")["detail"], format!("{tools}/docker"));
        assert_eq!(row(&data, "docker compose")["detail"], "2.33.0");
        assert_eq!(calls(&f).len(), 7, "{path}");
        fs::remove_file(f.path.join("docker")).unwrap();
    }
    // Without a real one the decoy is still not Docker.
    fs::remove_file(f.path.join("tools/docker")).unwrap();
    let mut cmd = command(&f, &["--json"]);
    let data = json_report(&audited(&f, cmd.env("PATH", format!(":{tools}")), 1));
    assert_eq!(row(&data, "docker")["detail"], "Not found in PATH");
}

#[test]
fn a_docker_file_that_cannot_start_is_not_a_missing_network() {
    let f = fixture();
    let docker = f.path.join("tools/docker");
    fs::write(&docker, "#!/no/such/interpreter\n").unwrap();
    let data = json_report(&audited(&f, &mut command(&f, &["--json"]), 1));
    for id in [
        "docker daemon",
        "network:hack-dev",
        "network:hack-dev subnet",
    ] {
        assert_eq!(row(&data, id)["status"], "error");
        assert_eq!(
            row(&data, id)["detail"],
            "ENOENT: no such file or directory, posix_spawn 'docker'"
        );
    }
    let plugin = row(&data, "docker compose")["detail"].as_str().unwrap();
    assert!(plugin.starts_with("This machine has no `docker` command"));
}

/// Docker labels, not this home, select the running proxy. `ports` is the
/// published bindings and `last` the container seen after the copy.
fn proxy_script(f: &Fixture, ports: &str, last: &str) -> String {
    let fixtures = include_str!("../../../tests/helpers/ca-certificates.ts");
    let (_, rest) = fixtures
        .split_once("export const CURRENT_CA_PEM = `")
        .unwrap();
    let root = rest.split_once('`').unwrap().0.as_bytes();
    let mut archive = tar::Builder::new(fs::File::create(f.path.join("root.tar")).unwrap());
    let mut header = tar::Header::new_ustar();
    header.set_size(root.len() as u64);
    header.set_mode(0o600);
    archive
        .append_data(&mut header, "root.crt", root)
        .and_then(|()| archive.finish())
        .unwrap();
    let id = "0123456789abcdef".repeat(4);
    let meta = json!({"id":id,"running":true,"project":"hack-dev-proxy","service":"caddy",
        "ports":serde_json::from_str::<Value>(ports).unwrap(),"requestedPorts":{}});
    format!(
        "copied=\"$FIXTURE/copied\"\ncase \"$1\" in\n ps) if [ -e \"$copied\" ];then rm \"$copied\";echo {last};else echo {id};fi;;\n inspect) echo '{meta}';;\n cp) touch \"$copied\";exec cat \"$FIXTURE/root.tar\";;\n network) echo '[{{}}]';;\nesac"
    )
}

#[test]
fn a_running_proxy_from_another_home_is_verified_by_its_own_root() {
    let f = fixture();
    let id = "0123456789abcdef".repeat(4);
    for tool in ["cat", "rm", "touch"] {
        symlink(
            Path::new("/bin").join(tool),
            f.path.join("tools").join(tool),
        )
        .unwrap();
    }
    let inspect = |ports: &str, last: &str| {
        f.script("tools/docker", &proxy_script(&f, ports, last));
        let data = json_report(&audited(&f, &mut command(&f, &["--json"]), 0));
        ["proxy ports", "caddy local ca"].map(|id| {
            let row = row(&data, id);
            let text = |key: &str| row[key].as_str().unwrap().to_owned();
            (text("status"), text("detail"))
        })
    };
    let [ports, root] = inspect("{}", &id);
    assert_eq!(ports.0, "ok");
    assert!(ports.1.starts_with("Loopback check skipped"), "{ports:?}");
    let expected = "Caddy CA export is missing; the running Caddy CA was verified";
    assert_eq!(root, ("warn".into(), expected.into()));

    // An unreadable binding never becomes a wildcard.
    let [ports, _] = inspect(r#"{"443/tcp":[{"HostIp":"bad","HostPort":"443"}]}"#, &id);
    assert!(ports.1.contains("port bindings are unavailable"));

    // A replacement during the copy cannot supply the root.
    let [ports, root] = inspect("{}", &"f".repeat(64));
    assert!(ports.1.contains("internal CA is unavailable"));
    assert!(root.1.contains("could not be verified"));
}

#[test]
fn existing_state_transfers_once_before_any_probe_or_output() {
    let f = fixture();
    let home = f.path.join("user/.hack");
    let outside = f.path.join("elsewhere");
    let transfers = |cmd: &mut Command, label: &str| {
        let out = cmd.stdin(Stdio::null()).output().unwrap();
        assert_eq!(out.status.code(), Some(42), "{label}: {out:?}");
        assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{label}");
        assert!(calls(&f).is_empty(), "{label}");
        let log = f.path.join("transfer");
        assert_eq!(fs::read_to_string(&log).unwrap(), "doctor\n", "{label}");
        fs::remove_file(log).unwrap();
    };
    for state in [
        "hack.config.json",
        "projects.json",
        "caddy",
        "logging",
        "daemon",
        "bin/fzf",
        "bin/mutagen",
    ] {
        let path = home.join(state);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "{}").unwrap();
        transfers(&mut command(&f, &[]), state);
        fs::remove_file(&path).unwrap();
        // A dangling link is existing state too.
        symlink(&outside, &path).unwrap();
        transfers(&mut command(&f, &[]), state);
        fs::remove_file(&path).unwrap();
    }
    for name in ["HACK_FZF_PATH", "HACK_MUTAGEN_PATH"] {
        transfers(command(&f, &[]).env(name, "/custom/tool"), name);
    }
    // Without these the reference falls back to the account database and
    // the system's default search path.
    for value in ["", "relative"] {
        transfers(
            command(&f, &[])
                .env("HOME", value)
                .env("HACK_HOME", f.path.join("state")),
            "HOME",
        );
    }
    transfers(command(&f, &[]).env("PATH", ""), "empty PATH");
    transfers(command(&f, &[]).env_remove("PATH"), "no PATH");
    // A replaceable service manager must not run for a diagnosis, and a
    // linked unit belongs to the reader that follows it.
    f.script("tools/systemctl", "touch \"$FIXTURE/forbidden\"");
    let manager = f.path.join("tools/systemctl");
    fs::set_permissions(&manager, fs::Permissions::from_mode(0o722)).unwrap();
    transfers(&mut command(&f, &[]), "replaceable systemctl");
    fs::remove_file(&manager).unwrap();
    let unit = f.path.join("user/.config/systemd/user/hackd.service");
    fs::create_dir_all(unit.parent().unwrap()).unwrap();
    symlink(&outside, &unit).unwrap();
    transfers(&mut command(&f, &[]), "linked unit");
    fs::remove_file(unit).unwrap();
    // The remaining directories hold nothing the audit would describe.
    audited(&f, &mut command(&f, &["--json"]), 0);
}

#[test]
fn an_interrupted_audit_stops_its_probe_and_never_transfers() {
    let f = fixture();
    f.script(
        "tools/docker",
        "[ \"$1\" = info ] || exit 0\necho $$ >\"$FIXTURE/pid\"\nexec /bin/sleep 60",
    );
    for (signal, code, json) in [(libc::SIGINT, 130, false), (libc::SIGTERM, 143, true)] {
        let pid = f.path.join("pid");
        let args: &[&str] = if json { &["--json"] } else { &[] };
        let mut child = command(&f, args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        let probe: i32 = loop {
            if let Some(id) = fs::read_to_string(&pid)
                .ok()
                .and_then(|s| s.trim().parse().ok())
            {
                break id;
            }
            assert!(Instant::now() < end && child.try_wait().unwrap().is_none());
            thread::sleep(Duration::from_millis(10));
        };
        let sent = Instant::now();
        // SAFETY: this unreaped child belongs to the test.
        assert_eq!(unsafe { libc::kill(child.id() as i32, signal) }, 0);
        let out = child.wait_with_output().unwrap();
        assert!(sent.elapsed() < Duration::from_secs(3));
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        let expected = if json {
            ""
        } else {
            "Engine: Compose (default)\n"
        };
        assert_eq!(String::from_utf8_lossy(&out.stdout), expected);
        assert!(out.stderr.is_empty(), "{out:?}");
        assert!(!f.path.join("transfer").exists());
        // SAFETY: signal zero only checks whether the probe still exists.
        assert_ne!(unsafe { libc::kill(probe, 0) }, 0);
        fs::remove_file(pid).unwrap();
    }
}

#[test]
fn a_terminal_shows_progress_and_gets_its_cursor_back() {
    let f = fixture();
    f.script(
        "tools/docker",
        "case \"$1\" in\n info) if [ -f \"$FIXTURE/hold\" ];then exec /bin/sleep 60;fi; /bin/sleep 0.3;;\nesac",
    );
    let mut term = Pty::spawn(command(&f, &[]).env_remove("NO_COLOR"));
    term.expect_exit(0);
    let text = String::from_utf8_lossy(&term.bytes).into_owned();
    assert!(text.contains("\x1b[35m◒\x1b[39m  Running doctor checks"));
    assert!(text.contains("\x1b[?25h\x1b[32m◇\x1b[39m  Doctor checks complete (48 checks)"));
    assert!(text.contains("\x1b[36m✓\x1b[0m  Dependencies") || text.contains("\x1b[33m!\x1b[0m"));
    drop(term);

    fs::write(f.path.join("hold"), "").unwrap();
    let mut term = Pty::spawn(command(&f, &[]).env_remove("NO_COLOR"));
    term.until(|t| t.sent("Running doctor checks"));
    term.send(b"\x03");
    term.expect_exit(130);
    let text = String::from_utf8_lossy(&term.bytes).into_owned();
    assert!(
        text.ends_with("\x1b[?25h\x1b[31m■\x1b[39m  Canceled\r\n"),
        "{text:?}"
    );
    assert!(!text.contains("Doctor summary"));
    assert!(!f.path.join("transfer").exists());
}

/// Run both clients at the same path so installation rows are identical.
#[test]
#[ignore = "requires the compiled TypeScript reference"]
fn compare_the_unused_home_report_with_reference() {
    let f = fixture();
    let [rust, reference] = ["rust-cli", "ts-cli"].map(|name| f.path.join(name));
    fs::rename(&f.binary, &rust).unwrap();
    fs::copy(env::var_os("HACK_CLI_REFERENCE").unwrap(), &reference).unwrap();
    for tool in ["cat", "rm", "touch"] {
        symlink(
            Path::new("/bin").join(tool),
            f.path.join("tools").join(tool),
        )
        .unwrap();
    }
    let refused = "echo 'Cannot connect to the Docker daemon at tcp://me:secret@box:1. Is the docker daemon running?' >&2; exit 1";
    let scripts = [
        ("healthy", DOCKER.to_owned()),
        ("refused", refused.to_owned()),
        (
            "plugin",
            "[ \"$1\" != compose ] || exit 1\necho '[{}]'".to_owned(),
        ),
        ("networks", "[ \"$1\" != network ]".to_owned()),
        (
            "proxy",
            proxy_script(&f, "{}", &"0123456789abcdef".repeat(4)),
        ),
        ("absent", String::new()),
    ];
    let environments: [&[(&str, &str)]; 4] = [
        &[],
        &[
            ("HACK_RUNTIME_BACKEND", "compose"),
            ("HACK_CANDIDATE_ENTRYPOINT", "hack-next"),
        ],
        &[
            ("HACK_SESSIONS_MUX", "zellij"),
            ("SSL_CERT_FILE", "/fixture/ca.pem"),
        ],
        &[("HACK_SESSIONS_MUX", "tmux"), ("FORCE_COLOR", "1")],
    ];
    for (name, script) in &scripts {
        if script.is_empty() {
            for tool in ["docker", "tmux"] {
                fs::remove_file(f.path.join("tools").join(tool)).unwrap();
            }
        } else {
            f.script("tools/docker", script);
        }
        for values in environments {
            for args in [&[][..], &["--json"]] {
                let run = |exe: &Path| {
                    fs::hard_link(exe, &f.binary).unwrap();
                    let mut cmd = command(&f, args);
                    if values.iter().any(|(key, _)| *key == "FORCE_COLOR") {
                        cmd.env_remove("NO_COLOR");
                    }
                    cmd.envs(values.iter().copied());
                    let before = files(&f.path.join("user"));
                    let out = cmd.stdin(Stdio::null()).output().unwrap();
                    fs::remove_file(&f.binary).unwrap();
                    assert_eq!(files(&f.path.join("user")), before);
                    let text = String::from_utf8(out.stdout).unwrap();
                    let body = if args.is_empty() {
                        json!(rotation::text(&text))
                    } else {
                        let mut body: Value = serde_json::from_str(&text).unwrap();
                        for row in body["data"]["checks"].as_array_mut().unwrap() {
                            assert!(row["durationMs"].take().is_u64());
                        }
                        rotation::report(&mut body);
                        body
                    };
                    (out.status.code(), body, out.stderr)
                };
                let expected = run(&reference);
                assert_eq!(run(&rust), expected, "{name} {values:?} {args:?}");
            }
        }
    }
    assert!(!f.path.join("transfer").exists());
}
