//! Real private Unix sockets and exact CLI responses. All service managers
//! are fixtures and every home, including the short socket fallback, is ours.
#[path = "inventory.rs"]
mod inventory;
use super::setup;
use crate::common::Fixture;
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, BufRead, BufReader, Write},
    os::unix::{
        fs::{DirBuilderExt, PermissionsExt},
        net::UnixListener,
    },
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        let root = Path::new("/tmp").canonicalize().unwrap().join(format!(
            "hd-{:012x}",
            getrandom::u64().unwrap() & 0xffff_ffff_ffff
        ));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        Self(root)
    }
    fn dir(&self) -> PathBuf {
        self.0.join("daemon")
    }
    fn socket(&self) -> PathBuf {
        self.dir().join("hackd.sock")
    }
    fn command(&self, f: &Fixture, exe: &Path, args: &[&str]) -> Command {
        let mut cmd = f.command_at(exe);
        cmd.env("HACK_HOME", &self.0)
            .env("XDG_RUNTIME_DIR", &self.0)
            .args(["daemon"])
            .args(args);
        cmd
    }
    fn invoke(&self, f: &Fixture, exe: &Path, args: &[&str]) -> Output {
        self.command(f, exe, args).output().unwrap()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn isolated() -> Fixture {
    let f = setup();
    f.script("docker", r#"test "$*" = info;exit 1"#);
    for name in ["systemctl", "launchctl", "loginctl"] {
        f.script(name, r#"echo "$*" >> "$HOME/unexpected"; exit 1"#);
    }
    f
}

fn reply(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n{body}",
        body.len()
    )
}

fn listen<T>(socket: &Path, replies: &[String], routes: &[&str], run: impl FnOnce() -> T) -> T {
    listen_before_reply(socket, replies, routes, || {}, run)
}

fn listen_before_reply<T>(
    socket: &Path,
    replies: &[String],
    routes: &[&str],
    before: impl Fn() + Sync,
    run: impl FnOnce() -> T,
) -> T {
    let listener = UnixListener::bind(socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let done = AtomicBool::new(false);
    let result = thread::scope(|scope| {
        let server = scope.spawn(|| {
            let mut seen = vec![];
            let until = Instant::now() + Duration::from_secs(10);
            while !done.load(Ordering::Acquire) && Instant::now() < until {
                let (mut stream, _) = match listener.accept() {
                    Ok(pair) => pair,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1));
                        continue;
                    }
                    Err(e) => panic!("accept: {e}"),
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut first = String::new();
                let mut reader = BufReader::new(&stream);
                reader.read_line(&mut first).unwrap();
                assert!(first.starts_with("GET "));
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
                    line.clear();
                }
                let response = replies.get(seen.len()).expect("unexpected request");
                seen.push(first.split_whitespace().nth(1).unwrap().to_owned());
                before();
                stream.write_all(response.as_bytes()).unwrap();
            }
            seen
        });
        let result = run();
        done.store(true, Ordering::Release);
        assert_eq!(server.join().unwrap(), routes);
        result
    });
    fs::remove_file(socket).unwrap();
    result
}

fn status(out: &Output, state: &str) -> Value {
    assert_eq!(
        out.status.code(),
        Some(i32::from(state != "running")),
        "{out:?}"
    );
    assert!(out.stderr.is_empty(), "{out:?}");
    let data: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(data["status"], state, "{data}");
    data
}

fn detached(f: &Fixture) {
    for path in ["unexpected", "transfers"] {
        assert!(!f.path.join(path).exists(), "{path}");
    }
}

#[test]
fn daemon_status_separates_pid_api_and_stale_files() {
    let f = isolated();
    let h = Home::new();
    let read = || h.invoke(&f, &f.binary, &["status", "--json"]);
    let absent = status(&read(), "stopped");
    assert_eq!(absent["socket_path"], h.socket().to_str().unwrap());
    assert!(!h.dir().exists());
    fs::create_dir(h.dir()).unwrap();
    let pid = h.dir().join("hackd.pid");
    fs::write(&pid, "-1").unwrap();
    assert!(status(&read(), "stopped")["pid"].is_null());
    fs::write(&pid, "99999999").unwrap();
    assert_eq!(status(&read(), "stale")["stale_reason"], "pid_not_running");
    fs::write(&pid, format!("+{} residue\n", std::process::id())).unwrap();
    let starting = status(&read(), "starting");
    assert_eq!(starting["running"], true);
    assert_eq!(starting["api_reachable"], false);
    fs::remove_file(pid).unwrap();
    let version = env!("HACK_CLI_VERSION");
    let valid = reply(&json!({"version":version}).to_string());
    let active = status(
        &listen(&h.socket(), &[valid], &["/v1/status"], read),
        "running",
    );
    assert_eq!(active["api_ok"], true);
    assert_eq!(active["running"], false);
    assert_eq!(active["cli_version"], version);
    for body in [r#"{"version":false}"#, "not json", r#"{"version":"other"}"#] {
        let data = status(
            &listen(&h.socket(), &[reply(body)], &["/v1/status"], read),
            "incompatible",
        );
        assert_eq!(data["api_reachable"], true);
        assert_eq!(data["api_compatible"], false);
        assert_eq!(data["next_step"], "hack daemon restart");
    }
    let candidate = |args: &[&str]| {
        listen(
            &h.socket(),
            &[reply(r#"{"version":"other"}"#)],
            &["/v1/status"],
            || {
                h.command(&f, &f.binary, args)
                    .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
                    .output()
                    .unwrap()
            },
        )
    };
    let report = status(&candidate(&["status", "--json"]), "incompatible");
    assert!(report["next_step"].is_null());
    let remedy = report["start_refusal"].as_str().unwrap();
    assert!(remedy.contains("daemon stop") && remedy.contains("daemon start"));
    let text = candidate(&["status"]);
    assert_eq!(text.status.code(), Some(1));
    let diagnostic = String::from_utf8(text.stderr).unwrap();
    assert!(diagnostic.contains(remedy) && !diagnostic.contains("daemon restart"));
    fs::write(h.socket(), "").unwrap();
    assert_eq!(status(&read(), "stale")["stale_reason"], "socket_only");
    detached(&f);
}

fn terminal_metrics(f: &Fixture, home: &Home, exe: &Path) -> crate::pty::Pty {
    let mut cmd = home.command(f, exe, &["metrics"]);
    cmd.env_remove("HACK_DAEMON_AUTOSTART_DISABLE");
    crate::pty::Pty::spawn(&mut cmd)
}

fn stopped_with_auto_start_off(f: &Fixture, h: &Home, exe: &Path) {
    fs::write(
        h.0.join("hack.config.json"),
        r#"{"controlPlane":{"daemon":{"autoStart":false}}}"#,
    )
    .unwrap();
    let mut tty = terminal_metrics(f, h, exe);
    tty.expect_exit(1);
    assert!(tty.sent("hackd metrics unavailable"));
    assert!(!h.dir().exists());
    detached(f);
}

#[test]
fn interactive_metrics_use_the_global_opt_out_and_check_the_same_peer_once() {
    let f = isolated();
    let h = Home::new();
    stopped_with_auto_start_off(&f, &h, &f.binary);
    fs::create_dir(h.dir()).unwrap();
    let status = reply(&json!({"version":env!("HACK_CLI_VERSION")}).to_string());
    listen(
        &h.socket(),
        &[status, reply(r#"{"clients":2}"#)],
        &["/v1/status", "/v1/metrics"],
        || {
            let mut tty = terminal_metrics(&f, &h, &f.binary);
            tty.expect_exit(0);
            assert!(tty.sent(r#""clients": 2"#));
        },
    );
    detached(&f);
}

#[test]
#[ignore = "requires a compiled TypeScript reference"]
fn compare_interactive_metrics_without_daemon_startup() {
    let f = isolated();
    let h = Home::new();
    stopped_with_auto_start_off(&f, &h, &f.binary);
    stopped_with_auto_start_off(&f, &h, &reference());
}

#[test]
fn interactive_metrics_with_a_socket_do_not_dispatch_a_second_request_on_failure() {
    let f = isolated();
    let h = Home::new();
    fs::create_dir(h.dir()).unwrap();
    let status = reply(&json!({"version":env!("HACK_CLI_VERSION")}).to_string());
    listen(
        &h.socket(),
        &[
            status,
            "HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\n{}".into(),
        ],
        &["/v1/status", "/v1/metrics"],
        || {
            let mut tty = terminal_metrics(&f, &h, &f.binary);
            tty.expect_exit(1);
            assert!(tty.sent("hackd metrics unavailable"));
        },
    );
    assert!(!h.dir().join("hackd.pid").exists());
    detached(&f);
}

#[test]
fn a_candidate_with_an_explicit_engine_never_starts_the_stable_daemon() {
    let f = isolated();
    let h = Home::new();
    let mut cmd = h.command(&f, &f.binary, &["metrics"]);
    cmd.env_remove("HACK_DAEMON_AUTOSTART_DISABLE")
        .env("HACK_CANDIDATE_ENTRYPOINT", f.path.join("hack-v5"))
        .env("HACK_RUNTIME_BACKEND", "compose");
    let mut tty = crate::pty::Pty::spawn(&mut cmd);
    tty.expect_exit(1);
    assert!(tty.sent("hackd metrics unavailable"));
    assert!(!h.dir().exists());
    detached(&f);
}

struct Stop<'a>(&'a Home, &'a Fixture, &'a Path);

impl Drop for Stop<'_> {
    fn drop(&mut self) {
        let _ = self.0.command(self.1, self.2, &["stop"]).output();
    }
}

#[test]
fn detached_candidate_keeps_the_channel_home_across_restart() {
    let f = isolated();
    let caller = Home::new();
    let channel = Home::new();
    let native = channel.0.join("native runtime");
    fs::create_dir(&native).unwrap();
    let _stop = Stop(&channel, &f, &f.binary);
    // The bundle launcher clears the pending selection before starting the CLI.
    // Refuse to launch in the caller's home even if the handoff regresses.
    f.script(
        "hack-v5",
        r#"test "$HACK_HOME" = "$EXPECTED_CLI"
test "$HACK_NATIVE_HOME" = "$EXPECTED_NATIVE"
test "$HACK_RUNTIME_BACKEND" = native
test -z "${HACK_GLOBAL_CONFIG_PATH+x}"
unset HACK_CANDIDATE_DEFAULT HACK_CANDIDATE_CLI_HOME HACK_CANDIDATE_NATIVE_HOME
exec "$HOME/hack" "$@""#,
    );
    let run = |action: &str| {
        let out = caller
            .command(&f, &f.binary, &[action, "--json"])
            .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
            .env("HACK_CANDIDATE_DEFAULT", "native")
            .env("HACK_CANDIDATE_CLI_HOME", &channel.0)
            .env("HACK_CANDIDATE_NATIVE_HOME", &native)
            .env("HACK_NATIVE_BINARY", f.path.join("hack-native"))
            .env("HACK_GLOBAL_CONFIG_PATH", caller.0.join("config.json"))
            .env("HACK_DAEMON_DISABLE_DOCKER_EVENTS", "1")
            .env("HACK_LAUNCHD_DISABLE", "1")
            .env("HACK_SYSTEMD_DISABLE", "1")
            .env("EXPECTED_CLI", &channel.0)
            .env("EXPECTED_NATIVE", &native)
            .output()
            .unwrap();
        assert!(out.status.success(), "{action}: {out:?}");
        assert!(!caller.dir().exists() && !native.join("daemon").exists());
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let start = |action: &str| {
        let pid = run(action)["data"]["daemon"]["pid"].as_u64().unwrap();
        let live = run("status");
        assert_eq!(live["pid"], pid);
        assert_eq!(live["socket_path"], channel.socket().to_str().unwrap());
        assert_eq!(live["api_compatible"], true);
        pid
    };
    let first = start("start");
    assert_eq!(start("start"), first);
    assert_ne!(start("restart"), first);
    assert_eq!(run("stop")["data"]["action"], "stopped");
    assert!(!channel.socket().exists() && !channel.dir().join("hackd.pid").exists());
    detached(&f);
}

fn tty_listing(f: &Fixture, h: &Home, exe: &Path, args: &[&str]) {
    let mut cmd = f.command_at(exe);
    cmd.current_dir(&h.0)
        .env("HACK_HOME", &h.0)
        .env("XDG_RUNTIME_DIR", &h.0)
        .env("HACK_RUNTIME_BACKEND", "compose")
        .env_remove("HACK_DAEMON_AUTOSTART_DISABLE")
        .args(args)
        .arg("--json");
    let mut tty = crate::pty::Pty::spawn(&mut cmd);
    tty.expect_exit(0);
    assert!(tty.sent("\"projects\""));
    if args.len() == 1 {
        assert!(tty.sent("\"dashboard\""));
    }
}

fn interactive_listings(reference: Option<&Path>) {
    for first in ["projects", "status"] {
        let (f, h, _) = listing_setup();
        let exe = reference.unwrap_or(&f.binary);
        let stop = Stop(&h, &f, exe);
        let pid = h.dir().join("hackd.pid");
        tty_listing(&f, &h, exe, &[first]);
        let parent = fs::read_to_string(&pid).expect("listing should start the daemon");
        assert!(parent.trim().parse::<u32>().unwrap() > 1);
        assert!(h.socket().exists());
        tty_listing(
            &f,
            &h,
            exe,
            &[if first == "projects" {
                "status"
            } else {
                "projects"
            }],
        );
        assert_eq!(fs::read_to_string(&pid).unwrap(), parent);
        drop(stop);
        assert!(!h.socket().exists() && !pid.exists());
        detached(&f);
    }
}

#[test]
#[ignore = "starts and stops a real private daemon in an isolated home"]
fn interactive_listings_start_and_reuse_one_isolated_daemon() {
    interactive_listings(None);
}

#[test]
#[ignore = "requires a compiled TypeScript reference"]
fn compare_interactive_listing_startup() {
    interactive_listings(Some(&reference()));
}

#[test]
fn listing_startup_respects_scope_privacy_and_opt_out() {
    let (f, h, _) = listing_setup();
    let _stop = Stop(&h, &f, &f.binary);
    for args in [
        &["projects", "--no-daemon"][..],
        &["projects", "--observe"],
        &["projects", "--project", "private/scratch"],
        &["projects", "--branch", "qa"],
        &["projects", "--no-interactive"],
        &["status", "--no-interactive"],
    ] {
        tty_listing(&f, &h, &f.binary, args);
        assert!(
            !h.socket().exists() && !h.dir().join("hackd.pid").exists(),
            "{args:?}"
        );
    }
    fs::write(
        h.0.join("hack.config.json"),
        r#"{"controlPlane":{"daemon":{"autoStart":false}}}"#,
    )
    .unwrap();
    for name in ["projects", "status"] {
        tty_listing(&f, &h, &f.binary, &[name]);
        assert!(!h.socket().exists() && !h.dir().join("hackd.pid").exists());
    }
    detached(&f);
}

#[test]
#[ignore = "starts and stops a real private daemon in an isolated home"]
fn interactive_metrics_start_one_direct_daemon_in_a_fresh_home() {
    let f = isolated();
    fs::write(
        f.path.join(".hack/hack.config.json"),
        r#"{"controlPlane":{"daemon":{"autoStart":false}}}"#,
    )
    .unwrap();
    for raw in ["{}", r#"{"controlPlane":{"daemon":{"autoStart":true}}}"#] {
        let h = Home::new();
        fs::write(h.0.join("hack.config.json"), raw).unwrap();
        let cleanup = Stop(&h, &f, &f.binary);
        let query = || {
            let mut tty = terminal_metrics(&f, &h, &f.binary);
            tty.expect_exit(0);
            assert!(tty.sent(r#""status": "ok""#));
            assert!(tty.sent(r#""refresh_count""#));
            fs::read_to_string(h.dir().join("hackd.pid")).unwrap()
        };
        let pid = query();
        assert!(pid.trim().parse::<u32>().unwrap() > 1);
        assert_eq!(query(), pid);
        drop(cleanup);
        assert!(!h.socket().exists() && !h.dir().join("hackd.pid").exists());
        detached(&f);
    }
}

#[test]
fn invalid_global_settings_leave_startup_with_the_config_owner() {
    let f = isolated();
    let h = Home::new();
    fs::write(
        f.path.join(".hack/hack.config.json"),
        r#"{"controlPlane":{"daemon":{"autoStart":false}}}"#,
    )
    .unwrap();
    f.script(
        "hack-cli-compat",
        r#"echo "startup handler"; read -r answer; test "$answer" = done; exit 42"#,
    );
    for raw in [
        r#"{"controlPlane":{"daemon":{"autoStart":"false"}}}"#,
        r#"{"controlPlane":{"daemon":{"autoStart":false},"usage":{"historySize":0}}}"#,
    ] {
        fs::write(h.0.join("hack.config.json"), raw).unwrap();
        let mut tty = terminal_metrics(&f, &h, &f.binary);
        tty.until(|p| p.sent("startup handler"));
        tty.send(b"done\n");
        tty.expect_exit(42);
        assert!(!h.dir().exists());
    }
}

#[test]
fn existing_socket_keeps_the_status_peer_for_metrics_and_projects() {
    // A different process with the same uid takes the socket while the first
    // process returns a compatible version. It must receive no request bytes.
    const REPLACEMENT: &str = "HACK_TEST_REPLACEMENT_SOCKET";
    if std::env::var_os(REPLACEMENT).is_some() {
        use std::io::Read;
        let listener = UnixListener::bind("replacement.sock").unwrap();
        listener.set_nonblocking(true).unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    // Darwin can reject SO_RCVTIMEO on a socket whose peer
                    // has already closed. Require EOF, never a timeout.
                    stream.set_nonblocking(true).unwrap();
                    loop {
                        match stream.read(&mut [0u8]) {
                            Ok(0) => return,
                            Ok(_) => panic!("sent a request to a replacement"),
                            Err(e)
                                if e.kind() == io::ErrorKind::WouldBlock
                                    && Instant::now() < until =>
                            {
                                thread::sleep(Duration::from_millis(2))
                            }
                            Err(e) => panic!("reading the replacement connection: {e}"),
                        }
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < until => {
                    thread::sleep(Duration::from_millis(2))
                }
                Err(e) => panic!("waiting for replacement connection: {e}"),
            }
        }
    }
    for metrics in [true, false] {
        let (f, h, _) = listing_setup();
        let replacement = h.dir().join("replacement.sock");
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "api::existing_socket_keeps_the_status_peer_for_metrics_and_projects",
            ])
            .env_clear()
            .env(REPLACEMENT, "1")
            .current_dir(h.dir())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while !replacement.exists() && Instant::now() < until {
            thread::sleep(Duration::from_millis(1));
        }
        assert!(replacement.exists());
        // Both the claimed PID and the uid match the replacement. Only the
        // kernel credentials on the status connection identify its sender.
        let response =
            reply(&json!({"version":env!("HACK_CLI_VERSION"), "pid": child.id()}).to_string());
        let out = listen_before_reply(
            &h.socket(),
            &[response],
            &["/v1/status"],
            || fs::rename(&replacement, h.socket()).unwrap(),
            || {
                if metrics {
                    h.invoke(&f, &f.binary, &["metrics"])
                } else {
                    listing(&f, &h, &f.binary, &["projects", "--project", "dashboard"])
                }
            },
        );
        let replacement = child.wait_with_output().unwrap();
        assert!(
            replacement.status.success(),
            "replacement listener for metrics={metrics}: {replacement:?}"
        );
        if metrics {
            assert_eq!(out.status.code(), Some(1));
            assert!(out.stdout.is_empty());
        } else {
            assert!(out.status.success());
            let data: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(data["projects"][0]["name"], "dashboard");
            assert_ne!(data["generated_at"], "cached");
        }
        detached(&f);
    }
}

#[test]
fn daemon_metrics_need_a_matching_peer_and_never_replay() {
    let f = isolated();
    let h = Home::new();
    fs::create_dir(h.dir()).unwrap();
    let run = || h.invoke(&f, &f.binary, &["metrics"]);
    let valid = reply(&json!({"version":env!("HACK_CLI_VERSION")}).to_string());
    for response in [
        reply("{}"),
        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Length: 3\r\n\r\n{}".into(),
    ] {
        let out = listen(&h.socket(), &[response], &["/v1/status"], run);
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
    }
    for (answer, ok) in [
        (
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{\"a\"\r\n3\r\n:2}\r\n0\r\n\r\n",
            true,
        ),
        ("HTTP/1.1 503 Busy\r\nContent-Length: 2\r\n\r\n{}", false),
        ("HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n{}", false),
    ] {
        let out = listen(
            &h.socket(),
            &[valid.clone(), answer.into()],
            &["/v1/status", "/v1/metrics"],
            run,
        );
        assert_eq!(out.status.success(), ok, "{out:?}");
        if ok {
            assert_eq!(out.stdout, b"{\n  \"a\": 2\n}\n");
        } else {
            assert!(out.stdout.is_empty());
        }
    }
    detached(&f);
}

#[test]
fn long_home_honors_only_private_matching_socket_records() {
    let f = isolated();
    let h = Home::new();
    let alternate = Home::new();
    let base = h.0.join("long".repeat(32));
    let dir = base.join("daemon");
    fs::create_dir_all(&dir).unwrap();
    let read = |xdg: &Path| {
        h.command(&f, &f.binary, &["status", "--json"])
            .env("HACK_HOME", &base)
            .env("XDG_RUNTIME_DIR", xdg)
            .output()
            .unwrap()
    };
    let stopped = status(&read(&h.0), "stopped");
    let socket = PathBuf::from(stopped["socket_path"].as_str().unwrap());
    assert!(
        socket.starts_with(&h.0) && !socket.starts_with(&base),
        "{socket:?}"
    );
    assert!(!socket.parent().unwrap().exists());
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(socket.parent().unwrap())
        .unwrap();
    let record = dir.join("hackd.socket-path");
    fs::write(&record, format!("{}\n", socket.display())).unwrap();
    fs::set_permissions(&record, fs::Permissions::from_mode(0o600)).unwrap();
    let response = reply(&json!({"version":env!("HACK_CLI_VERSION")}).to_string());
    let running = listen(&socket, &[response], &["/v1/status"], || read(&alternate.0));
    assert_eq!(
        status(&running, "running")["socket_path"],
        stopped["socket_path"]
    );
    fs::set_permissions(&record, fs::Permissions::from_mode(0o666)).unwrap();
    assert_ne!(
        status(&read(&alternate.0), "stopped")["socket_path"],
        stopped["socket_path"]
    );
    fs::set_permissions(&record, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&record, h.socket().as_os_str().as_encoded_bytes()).unwrap();
    assert_ne!(
        status(&read(&alternate.0), "stopped")["socket_path"],
        h.socket().to_str().unwrap()
    );
    detached(&f);
}

fn reference() -> PathBuf {
    std::env::var_os("HACK_CLI_REFERENCE")
        .expect("compiled reference")
        .into()
}

fn compare(left: Output, right: Output) {
    assert_eq!(
        left.status.code(),
        right.status.code(),
        "{left:?} vs {right:?}"
    );
    assert_eq!(
        String::from_utf8_lossy(&left.stdout),
        String::from_utf8_lossy(&right.stdout)
    );
    assert_eq!(
        String::from_utf8_lossy(&left.stderr),
        String::from_utf8_lossy(&right.stderr)
    );
}

fn normalized(out: Output, label: &str) -> Value {
    let mut doc = status(&out, label);
    let version = doc["cli_version"].take();
    assert!(version.as_str().is_some_and(|s| !s.is_empty()));
    if label == "running" {
        assert_eq!(doc["version"], version);
        doc["version"] = Value::Null;
    }
    doc
}

#[test]
#[ignore = "requires a compiled TypeScript reference"]
fn compare_daemon_status_and_metrics() {
    let f = isolated();
    let h = Home::new();
    let ts = reference();
    let args = ["status", "--json"];
    let get = |exe: &Path| h.invoke(&f, exe, &args);
    let version = status(&get(&ts), "stopped")["cli_version"]
        .as_str()
        .unwrap()
        .to_owned();
    let same = |state: &str| {
        assert_eq!(
            normalized(get(&f.binary), state),
            normalized(get(&ts), state)
        );
        compare(
            h.invoke(&f, &f.binary, &["status"]),
            h.invoke(&f, &ts, &["status"]),
        );
    };
    for opts in [&[][..], &["metrics"]] {
        compare(h.invoke(&f, &f.binary, opts), h.invoke(&f, &ts, opts));
    }
    same("stopped");
    fs::create_dir(h.dir()).unwrap();
    fs::write(h.dir().join("hackd.log"), "").unwrap();
    let pid = h.dir().join("hackd.pid");
    fs::write(&pid, "99999999").unwrap();
    same("stale");
    fs::write(&pid, std::process::id().to_string()).unwrap();
    same("starting");
    let socket = h.socket();
    for (state, body) in [("running", None), ("incompatible", Some("other"))] {
        let run = |exe: &Path, ver: &str, args: &[&str]| {
            let mut replies = vec![reply(&json!({"version":body.unwrap_or(ver)}).to_string())];
            let mut routes = vec!["/v1/status"];
            if args == ["metrics"] && state == "running" {
                replies.push(reply(r#"{"clients":2,"requests":{"ok":17}}"#));
                routes.push("/v1/metrics");
            }
            listen(&socket, &replies, &routes, || h.invoke(&f, exe, args))
        };
        let current = env!("HACK_CLI_VERSION");
        assert_eq!(
            normalized(run(&f.binary, current, &args), state),
            normalized(run(&ts, &version, &args), state)
        );
        for cmd in ["status", "metrics"] {
            compare(run(&f.binary, current, &[cmd]), run(&ts, &version, &[cmd]));
        }
    }
    fs::remove_file(pid).unwrap();
    fs::write(&socket, "stale").unwrap();
    same("stale");
    let long = h.0.join("x".repeat(110));
    let extended = |exe: &Path| {
        h.command(&f, exe, &args)
            .env("HACK_HOME", &long)
            .output()
            .unwrap()
    };
    assert_eq!(
        normalized(extended(&f.binary), "stopped"),
        normalized(extended(&ts), "stopped")
    );
    assert!(!long.exists());
    detached(&f);
}

#[cfg(target_os = "linux")]
fn manager(f: &Fixture) -> PathBuf {
    f.script("systemctl",r#"case "$*" in
        "--user --no-pager show --property=Version")
            if [ -e "$HOME/no-bus" ]; then echo "Failed to connect to bus: no session" >&2; exit 1;fi
            echo Version=255;;
        "--user --no-pager show hackd.service --property=LoadState,ActiveState,UnitFileState,MainPID,NeedDaemonReload")
            printf 'LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nMainPID=%s\nNeedDaemonReload=no\n' "$FIXTURE_PID";;
        *) echo "$*" >>"$HOME/unexpected";exit 1;;
        esac"#);
    f.script(
        "loginctl",
        r#"case "$*" in
            "show-user "*" --property=Linger --value") echo yes;;
            *) echo "$*" >>"$HOME/unexpected";exit 1;;
        esac"#,
    );
    f.path.join(".config/systemd/user/hackd.service")
}

#[cfg(target_os = "linux")]
fn managed(f: &Fixture, h: &Home, exe: &Path, args: &[&str], owner: u32) -> Output {
    h.command(f, exe, args)
        .env("HACK_SYSTEMD_ALLOW_ISOLATED_HOME", "1")
        .env("FIXTURE_PID", owner.to_string())
        .output()
        .unwrap()
}

#[cfg(target_os = "linux")]
#[test]
fn only_a_live_matching_service_may_claim_the_daemon() {
    let f = isolated();
    let h = Home::new();
    let path = manager(&f);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "ExecStart=/usr/bin/true").unwrap();
    fs::create_dir(h.dir()).unwrap();
    let pid = std::process::id();
    fs::write(h.dir().join("hackd.pid"), pid.to_string()).unwrap();
    let read = |owner| {
        normalized(
            managed(&f, &h, &f.binary, &["status", "--json"], owner),
            "starting",
        )
    };
    assert!(read(pid + 1)["managed_by"].is_null());
    let owned = read(pid);
    assert_eq!(owned["managed_by"], owned["service"]["manager"]);
    assert_eq!(owned["service"]["owns_daemon"], true);
    fs::write(f.path.join("no-bus"), "").unwrap();
    assert!(read(pid)["managed_by"].is_null());
    detached(&f);
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires a compiled TypeScript reference"]
fn compare_service_ownership_drift_and_unavailable_manager() {
    let f = isolated();
    let h = Home::new();
    let ts = reference();
    let path = manager(&f);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::create_dir(h.dir()).unwrap();
    let pid = std::process::id();
    fs::write(h.dir().join("hackd.pid"), pid.to_string()).unwrap();
    let same = |owner| {
        let run = |exe: &Path, args: &[&str]| managed(&f, &h, exe, args, owner);
        let doc = |exe: &Path| normalized(run(exe, &["status", "--json"]), "starting");
        assert_eq!(doc(&f.binary), doc(&ts));
        compare(run(&f.binary, &["status"]), run(&ts, &["status"]));
    };
    same(pid);
    for text in [
        "ExecStart=/definitely/missing",
        "ExecStart=+/usr/bin/true",
        "ExecStart=/usr/bin/true",
    ] {
        fs::write(&path, text).unwrap();
        same(pid);
    }
    let program = f.path.join("bin/hack");
    fs::create_dir(program.parent().unwrap()).unwrap();
    fs::write(&program, "fixture").unwrap();
    fs::write(
        &path,
        include_str!("../../hackd.service.in")
            .replace("/template/bin", program.parent().unwrap().to_str().unwrap()),
    )
    .unwrap();
    same(pid + 1);
    same(pid);
    let wrong = |exe: &Path| {
        listen(
            &h.socket(),
            &[reply(r#"{"version":"other"}"#)],
            &["/v1/status"],
            || managed(&f, &h, exe, &["status", "--json"], pid),
        )
    };
    assert_eq!(
        normalized(wrong(&f.binary), "incompatible"),
        normalized(wrong(&ts), "incompatible")
    );
    fs::write(f.path.join("no-bus"), "").unwrap();
    same(pid);
    detached(&f);
}

/// Synthetic managers in their own directory. PATH names nothing else, so
/// neither client can reach the host's tools.
#[cfg(target_os = "linux")]
struct Managers {
    f: Fixture,
    h: Home,
}

#[cfg(target_os = "linux")]
impl Managers {
    const TOOLS: [&str; 2] = ["systemctl", "loginctl"];

    fn new() -> Self {
        let f = isolated();
        for dir in ["safe", "open"] {
            fs::create_dir(f.path.join(dir)).unwrap();
            Self::mode(&f.path.join(dir), 0o755);
            for tool in Self::TOOLS {
                let file = f.path.join(dir).join(tool);
                let reply = if tool == "systemctl" {
                    "LoadState=not-found\\nActiveState=inactive\\nMainPID=0"
                } else {
                    "yes"
                };
                fs::write(
                    &file,
                    format!("#!/bin/sh\n: >\"$HOME/ran-{tool}\"\nprintf '{reply}\\n'\n"),
                )
                .unwrap();
                Self::mode(&file, 0o755);
            }
        }
        Self { f, h: Home::new() }
    }
    fn mode(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }
    /// The status, and which of the two tools ran.
    fn status(&self, exe: &Path, args: &[&str]) -> (Output, [bool; 2]) {
        self.status_in(&self.f.path.join("safe"), exe, args)
    }
    fn status_in(&self, dir: &Path, exe: &Path, args: &[&str]) -> (Output, [bool; 2]) {
        let markers = Self::TOOLS.map(|tool| self.f.path.join(format!("ran-{tool}")));
        for marker in &markers {
            let _ = fs::remove_file(marker);
        }
        let out = self
            .h
            .command(&self.f, exe, args)
            .env("PATH", dir)
            .env("HACK_SYSTEMD_ALLOW_ISOLATED_HOME", "1")
            .output()
            .unwrap();
        (out, markers.map(|marker| marker.exists()))
    }
    /// Every way a tool can be trusted or replaceable, and which may run.
    fn each(&self, check: impl Fn(&str, [bool; 2])) {
        let safe = self.f.path.join("safe");
        let open = self.f.path.join("open");
        check("owned", [true, true]);
        for mode in [0o775, 0o757, 0o777] {
            Self::mode(&safe, mode);
            check("replaceable directory", [false, false]);
        }
        Self::mode(&safe, 0o1777);
        check("sticky directory", [true, true]);
        Self::mode(&safe, 0o755);
        for (index, tool) in Self::TOOLS.into_iter().enumerate() {
            let file = safe.join(tool);
            let mut ran = [true, true];
            ran[index] = false;
            Self::mode(&file, 0o775);
            check("replaceable file", ran);
            let kept = safe.join("kept");
            fs::rename(&file, &kept).unwrap();
            Self::mode(&kept, 0o755);
            std::os::unix::fs::symlink(open.join(tool), &file).unwrap();
            check("link to an owned file", [true, true]);
            Self::mode(&open, 0o777);
            check("link into a replaceable directory", ran);
            Self::mode(&open, 0o755);
            fs::remove_file(&file).unwrap();
            // The reason names the file without the link's own "./".
            std::os::unix::fs::symlink("./kept", &file).unwrap();
            check("relative link", [true, true]);
            Self::mode(&kept, 0o777);
            check("relative link to a replaceable file", ran);
            Self::mode(&kept, 0o755);
            fs::remove_file(&file).unwrap();
            check("missing", ran);
            fs::write(&file, b"\x7fELF\0").unwrap();
            Self::mode(&file, 0o755);
            check("invalid executable", ran);
            fs::rename(&kept, &file).unwrap();
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn status_runs_only_a_manager_no_other_account_can_replace() {
    use std::os::unix::fs::MetadataExt;
    let m = Managers::new();
    m.each(|case, expected| {
        let (out, ran) = m.status(&m.f.binary, &["status", "--json"]);
        // An unavailable systemctl leaves nothing else to ask it.
        assert_eq!(ran, expected, "{case}: {out:?}");
        let service = &normalized(out, "stopped")["service"];
        assert_eq!(service["available"], expected[0], "{case}");
        let summary = service["summary"].as_str().unwrap();
        assert_eq!(
            summary.contains("refusing to run") && summary.contains("chmod go-w"),
            !expected[0] && !matches!(case, "missing" | "invalid executable"),
            "{case}: {summary}"
        );
        if !expected[0] && case == "invalid executable" {
            assert!(summary.contains("systemctl was not found"), "{summary}");
        }
    });
    // The host's own tools belong to root. Stand in with a harmless one.
    let root = Path::new("/usr/bin/true");
    if root.metadata().is_ok_and(|m| m.uid() == 0) {
        let tool = m.f.path.join("safe/systemctl");
        fs::remove_file(&tool).unwrap();
        std::os::unix::fs::symlink(root, &tool).unwrap();
        let (out, _) = m.status(&m.f.binary, &["status", "--json"]);
        assert_eq!(normalized(out, "stopped")["service"]["available"], true);
    }
    detached(&m.f);
}

/// A lossy spelling of the checked path names a different directory.
#[cfg(target_os = "linux")]
#[test]
fn status_runs_the_exact_non_unicode_file_it_checked() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let m = Managers::new();
    let exact = m.f.path.join(OsStr::from_bytes(b"safe-\xff"));
    let lossy = PathBuf::from(exact.to_string_lossy().into_owned());
    assert_ne!(exact, lossy);
    fs::rename(m.f.path.join("safe"), &exact).unwrap();
    let decoy = |mode| {
        fs::create_dir(&lossy).unwrap();
        for tool in Managers::TOOLS {
            let file = lossy.join(tool);
            fs::write(&file, "#!/bin/sh\n: >\"$HOME/unexpected\"\n").unwrap();
            Managers::mode(&file, 0o755);
        }
        Managers::mode(&lossy, mode);
    };
    let check = |available: bool| {
        let (out, ran) = m.status_in(&exact, &m.f.binary, &["status", "--json"]);
        assert_eq!(ran, [available; 2], "{out:?}");
        // The decoy and the companion leave these files behind.
        detached(&m.f);
        let service = &normalized(out, "stopped")["service"];
        assert_eq!(service["available"], available);
        assert_eq!(
            service["summary"]
                .as_str()
                .unwrap()
                .contains("refusing to run"),
            !available
        );
    };
    check(true);
    // Neither a trusted nor a replaceable decoy changes what was checked.
    for mode in [0o755, 0o777] {
        decoy(mode);
        check(true);
        Managers::mode(&exact, 0o777);
        check(false);
        Managers::mode(&exact, 0o755);
        fs::remove_dir_all(&lossy).unwrap();
    }
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires a compiled TypeScript reference"]
fn compare_which_managers_status_may_run() {
    let m = Managers::new();
    let ts = reference();
    m.each(|case, expected| {
        let json = |exe: &Path| {
            let (out, ran) = m.status(exe, &["status", "--json"]);
            (normalized(out, "stopped"), ran)
        };
        let rust = json(&m.f.binary);
        assert_eq!(rust, json(&ts), "{case}");
        assert_eq!(rust.1, expected, "{case}");
        let (rust, reference) = (
            m.status(&m.f.binary, &["status"]),
            m.status(&ts, &["status"]),
        );
        assert_eq!(rust.1, reference.1, "{case}");
        compare(rust.0, reference.0);
    });
    detached(&m.f);
}

#[test]
fn a_stalled_api_times_out_or_cancels_without_another_connection() {
    let f = isolated();
    let h = Home::new();
    fs::create_dir(h.dir()).unwrap();
    let listener = UnixListener::bind(h.socket()).unwrap();
    listener.set_nonblocking(true).unwrap();
    for cancel in [false, true] {
        let start = Instant::now();
        let mut child = h
            .command(&f, &f.binary, &["metrics"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let (mut peer, _) = loop {
            match listener.accept() {
                Ok(pair) => break pair,
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        && start.elapsed() < Duration::from_secs(4) =>
                {
                    thread::sleep(Duration::from_millis(2))
                }
                Err(e) => panic!("listener: {e}"),
            }
        };
        peer.set_nonblocking(false).unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let mut line = String::new();
        BufReader::new(&peer).read_line(&mut line).unwrap();
        assert_eq!(line, "GET /v1/status HTTP/1.1\r\n");
        peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 512\r\n\r\n{")
            .unwrap();
        if cancel {
            assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
        }
        let wait = Instant::now();
        while child.try_wait().unwrap().is_none() {
            if wait.elapsed() > Duration::from_secs(4) {
                let _ = child.kill();
                let _ = child.wait();
                panic!("daemon read failed to respect its deadline");
            }
            thread::sleep(Duration::from_millis(2));
        }
        let out = child.wait_with_output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(if cancel { 143 } else { 1 }),
            "{out:?}"
        );
        assert!(out.stdout.is_empty());
        assert_eq!(out.stderr.is_empty(), cancel);
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }
    detached(&f);
}

#[test]
fn daemon_observation_never_repairs_or_dials_a_linked_socket() {
    use std::os::unix::fs::symlink;
    let f = isolated();
    let h = Home::new();
    let target = Home::new();
    fs::create_dir(target.dir()).unwrap();
    let listener = UnixListener::bind(target.socket()).unwrap();
    listener.set_nonblocking(true).unwrap();
    symlink(target.dir(), h.dir()).unwrap();
    let read = || h.invoke(&f, &f.binary, &["status", "--json"]);
    let data = status(&read(), "stale");
    assert!(
        data["start_refusal"]
            .as_str()
            .unwrap()
            .contains("not a plain directory")
    );
    assert!(h.dir().is_symlink());
    fs::remove_file(h.dir()).unwrap();
    fs::create_dir(h.dir()).unwrap();
    symlink(target.socket(), h.socket()).unwrap();
    assert_eq!(status(&read(), "stale")["api_reachable"], false);
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert!(h.socket().is_symlink());
    detached(&f);
}

fn listing_setup() -> (Fixture, Home, Value) {
    let f = isolated();
    let h = Home::new();
    fs::create_dir(h.dir()).unwrap();
    f.script(
        "docker",
        r#"echo "$*" >> "$HOME/requests"
case "$1" in
    info) if [ "$3" = '{{.ID}}' ]; then echo test-engine; else echo 'Docker Desktop'; fi;;
    ps|volume) exit 0;;
    *) exit 1;;
esac"#,
    );
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "name: dashboard\nservices:\n  web:\n    image: scratch\n",
    )
    .unwrap();
    let file = h.0.join("projects.json");
    let mut row = json!({"name":"dashboard","repoRoot":f.path,"projectDir":f.path.join(".hack"),"projectDirName":".hack","id":"p1","createdAt":"2026-01-01T00:00:00Z"});
    row["autostart"] =
        json!({"branch":"qa","paused":true,"lastAttemptBootId":null,"lastResult":null});
    fs::write(&file, json!({"version":1,"projects":[row]}).to_string()).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    let payload = json!({"state_token":"private","profiling":{"cache_ms":12},"generated_at":"cached","runtime_ok":true,"projects":[{
        "project_id":"p1","repo_root":f.path,"project_dir":f.path.join(".hack"),"name":"dashboard","kind":"registered",
        "engine":"compose","status":"running","runtime_status":"running","provider":"old","autostart":{"paused":false},
        "runtime":{"project":"dashboard","working_dir":f.path.join(".hack"),"services":[{"service":"web","containers":[{"id":"ab","state":"running","ports":""}]}]}
    }]});
    (f, h, payload)
}

fn listing(f: &Fixture, h: &Home, exe: &Path, args: &[&str]) -> Output {
    listing_with_env(f, h, exe, args, &[])
}

fn listing_with_env(
    f: &Fixture,
    h: &Home,
    exe: &Path,
    args: &[&str],
    env: &[(&str, &str)],
) -> Output {
    f.command_at(exe)
        .envs(env.iter().copied())
        .current_dir(&h.0)
        .env("HACK_HOME", &h.0)
        .env("XDG_RUNTIME_DIR", &h.0)
        .args(args)
        .arg("--json")
        .output()
        .unwrap()
}

fn projects_reply(
    f: &Fixture,
    h: &Home,
    exe: &Path,
    version: &str,
    args: &[&str],
    payload: &Value,
) -> Value {
    projects_reply_with_env(f, h, exe, version, args, payload, &[])
}

fn projects_reply_with_env(
    f: &Fixture,
    h: &Home,
    exe: &Path,
    version: &str,
    args: &[&str],
    payload: &Value,
    env: &[(&str, &str)],
) -> Value {
    let profile = args.contains(&"--timings");
    let route = format!(
        "/v1/projects?{}include_global=false&include_unregistered=false&include_meta=false&summary={}&profile={profile}",
        if args.contains(&"--project") {
            "filter=dashboard&"
        } else {
            ""
        },
        args.contains(&"--summary")
    );
    let out = listen(
        &h.socket(),
        &[
            reply(&json!({"version":version}).to_string()),
            reply(&payload.to_string()),
        ],
        &["/v1/status", &route],
        || listing_with_env(f, h, exe, args, env),
    );
    assert!(out.status.success(), "{out:?}");
    let data: Value = serde_json::from_slice(&out.stdout).unwrap();
    if profile {
        let report: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(report["response_bytes"], out.stdout.len());
        if data["generated_at"] == "cached" {
            assert_eq!(report["source"], "daemon");
            assert_eq!(report["daemon"], payload["profiling"]);
            assert!(report["phases_ms"]["daemon_request_ms"].is_number());
        } else {
            assert_eq!(report["source"], "direct");
        }
    }
    data
}

#[test]
fn listing_uses_the_invoking_engine_for_registered_summaries() {
    let (f, h, _) = listing_setup();
    let version = env!("HACK_CLI_VERSION");
    // Summary rows intentionally omit project_dir and kind.
    let mut doc = json!({
        "detail_level":"summary","generated_at":"cached","projects":[{
            "project_id":"p1","repo_root":f.path,"name":"dashboard",
            "engine":"compose","backend":"compose","engine_source":"default",
            "engine_reason":"bundle_missing","status":"running"
        }]
    });
    let named = &[
        "projects",
        "--project",
        "dashboard",
        "--summary",
        "--timings",
    ];
    let all = &["projects", "--summary", "--timings"];
    let compose = &[("HACK_RUNTIME_BACKEND", "compose")];
    let native = &[("HACK_RUNTIME_BACKEND", "native")];
    let check =
        |args: &[&str], payload: &Value, env: &[(&str, &str)], engine: &str, cached: bool| {
            let data = projects_reply_with_env(&f, &h, &f.binary, version, args, payload, env);
            let row = &data["projects"][0];
            assert_eq!(data["generated_at"] == "cached", cached);
            assert_eq!(row["engine"], engine);
            assert_eq!(row["engine_source"], "environment");
            assert!(row.get("engine_reason").is_none());
            if !cached {
                assert_ne!(row["status"], "running");
            }
        };
    check(named, &doc, compose, "compose", true);
    check(named, &doc, native, "native", false);
    check(all, &doc, native, "native", false);
    doc["projects"][0]["engine"] = json!("native");
    doc["projects"][0]["backend"] = json!("native");
    check(all, &doc, native, "native", true);
    check(all, &doc, compose, "compose", false);

    // A preview activation commits its resolved engine even without an
    // explicit environment override. Exercise the native hit without a VM.
    let preview = [
        ("HACK_CANDIDATE_ENTRYPOINT", "hack-v5"),
        ("HACK_CANDIDATE_DEFAULT", "native"),
        ("HACK_NATIVE_BINARY", "/unavailable"),
    ];
    check(all, &doc, &preview, "native", true);
    let requests = fs::read_to_string(f.path.join("requests")).unwrap();
    assert_eq!(requests.lines().filter(|r| r.starts_with("ps ")).count(), 3);
    detached(&f);
}

#[test]
fn an_unpinned_listing_checks_the_registered_setting_before_using_cached_state() {
    let (f, h, mut payload) = listing_setup();
    payload["detail_level"] = json!("summary");
    let row = &mut payload["projects"][0];
    row["engine_source"] = json!("environment");
    row["engine_reason"] = json!("old");
    row["backend"] = json!("compose");
    row.as_object_mut().unwrap().remove("project_dir");
    let version = env!("HACK_CLI_VERSION");
    let all = &["projects", "--summary", "--timings"];
    let named = &[
        "projects",
        "--summary",
        "--project",
        "dashboard",
        "--timings",
    ];
    let check = |args: &[&str], engine: &str, source: &str, cached: bool| {
        let data = projects_reply(&f, &h, &f.binary, version, args, &payload);
        let row = &data["projects"][0];
        assert_eq!(data["generated_at"] == "cached", cached);
        assert_eq!(row["engine"], engine);
        assert_eq!(row["engine_source"], source);
        assert!(row.get("engine_reason").is_none());
        if !cached {
            assert_ne!(row["status"], "running");
        }
    };
    check(all, "compose", "default", true);
    let global = h.0.join("hack.config.json");
    let project = f.path.join(".hack/hack.config.json");
    fs::write(&global, r#"{"runtime":{"engine":"native"}}"#).unwrap();
    check(all, "native", "global", false);
    check(named, "native", "global", false);
    fs::write(
        &project,
        r#"{"name":"dashboard","runtime":{"engine":"compose"}}"#,
    )
    .unwrap();
    check(all, "compose", "project", true);
    check(named, "compose", "project", true);
    fs::write(&global, r#"{"runtime":{"engine":"compose"}}"#).unwrap();
    fs::write(
        &project,
        r#"{"name":"dashboard","runtime":{"engine":"native"}}"#,
    )
    .unwrap();
    check(all, "native", "project", false);
    check(named, "native", "project", false);
    detached(&f);
}

#[test]
fn listing_rejects_a_global_engine_change_while_awaiting_the_daemon() {
    let (f, h, payload) = listing_setup();
    let version = env!("HACK_CLI_VERSION");
    let out = listen_before_reply(
        &h.socket(),
        &[
            reply(&json!({"version":version}).to_string()),
            reply(&payload.to_string()),
        ],
        &[
            "/v1/status",
            "/v1/projects?include_global=false&include_unregistered=false&include_meta=false&summary=false&profile=false",
        ],
        || {
            fs::write(
                h.0.join("hack.config.json"),
                r#"{"runtime":{"engine":"native"}}"#,
            )
            .unwrap()
        },
        || listing(&f, &h, &f.binary, &["projects"]),
    );
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let error: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(error["error"]["code"], "E_CONFIG_INVALID");
    detached(&f);
}

#[test]
fn named_preview_uses_the_registered_engine_before_consulting_the_daemon() {
    let (f, h, mut doc) = listing_setup();
    let version = env!("HACK_CLI_VERSION");
    let args = &["projects", "--project", "dashboard", "--timings"];
    let preview = [
        ("HACK_CANDIDATE_ENTRYPOINT", "hack-v5"),
        ("HACK_CANDIDATE_DEFAULT", "native"),
        ("HACK_NATIVE_BINARY", "/unavailable"),
    ];
    let config = f.path.join(".hack/hack.config.json");
    fs::write(
        &config,
        r#"{"name":"dashboard","runtime":{"engine":"compose"}}"#,
    )
    .unwrap();
    fs::write(
        h.0.join("hack.config.json"),
        r#"{"runtime":{"engine":"native"}}"#,
    )
    .unwrap();
    let cached = projects_reply_with_env(&f, &h, &f.binary, version, args, &doc, &preview);
    assert_eq!(cached["generated_at"], "cached");
    assert_eq!(cached["projects"][0]["engine"], "compose");
    assert_eq!(cached["projects"][0]["engine_source"], "environment");
    let requests = fs::read_to_string(f.path.join("requests")).unwrap();
    assert!(!requests.lines().any(|r| r.starts_with("ps ")));

    doc["projects"][0]["engine"] = json!("native");
    let fresh = projects_reply_with_env(&f, &h, &f.binary, version, args, &doc, &preview);
    assert_ne!(fresh["generated_at"], "cached");
    assert_eq!(fresh["projects"][0]["engine"], "compose");
    let direct = listen(&h.socket(), &[], &[], || {
        listing_with_env(
            &f,
            &h,
            &f.binary,
            &["projects", "--project", "dashboard", "--no-daemon"],
            &preview,
        )
    });
    assert!(direct.status.success(), "{direct:?}");
    let value: Value = serde_json::from_slice(&direct.stdout).unwrap();
    assert_eq!(value["projects"][0]["engine"], "compose");

    doc["projects"][0]["engine"] = json!("compose");
    let out = listen_before_reply(
        &h.socket(),
        &[
            reply(&json!({"version":version}).to_string()),
            reply(&doc.to_string()),
        ],
        &[
            "/v1/status",
            "/v1/projects?filter=dashboard&include_global=false&include_unregistered=false&include_meta=false&summary=false&profile=true",
        ],
        || {
            fs::write(
                &config,
                r#"{"name":"dashboard","runtime":{"engine":"native"}}"#,
            )
            .unwrap()
        },
        || listing_with_env(&f, &h, &f.binary, args, &preview),
    );
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let error: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(error["error"]["code"], "E_CONFIG_INVALID");
    detached(&f);
}

#[test]
fn named_preview_checks_volume_ownership_once_and_rejects_a_late_compose_edit() {
    let (f, h, mut doc) = listing_setup();
    let args = &["projects", "--project", "dashboard", "--timings"];
    let preview = [
        ("HACK_CANDIDATE_ENTRYPOINT", "hack-v5"),
        ("HACK_CANDIDATE_DEFAULT", "native"),
        ("HACK_NATIVE_BINARY", "/unavailable"),
    ];
    let version = env!("HACK_CLI_VERSION");
    let inventory = || {
        let log = fs::read_to_string(f.path.join("requests")).unwrap();
        let probes: Vec<_> = log.lines().filter(|r| r.starts_with("ps ")).collect();
        assert!(
            probes
                .iter()
                .all(|r| r.contains("label=com.docker.compose.project=dashboard"))
        );
        assert_eq!(
            log.lines().filter(|r| r.starts_with("volume ls ")).count(),
            probes.len()
        );
        probes.len()
    };
    // No data means Native. Use a matching daemon reply to avoid a real VM.
    doc["projects"][0]["engine"] = json!("native");
    let fresh = projects_reply_with_env(&f, &h, &f.binary, version, args, &doc, &preview);
    assert_eq!(fresh["generated_at"], "cached");
    assert_eq!(fresh["projects"][0]["engine"], "native");
    assert_eq!(inventory(), 1);

    f.script(
        "docker",
        r#"echo "$*" >> "$HOME/requests"
case "$1" in
    info) if [ "$3" = '{{.ID}}' ]; then echo test-engine; else echo 'Docker Desktop'; fi;;
    ps) exit 0;;
    volume) echo '"dashboard"';;
    *) exit 1;;
esac"#,
    );
    doc["projects"][0]["engine"] = json!("compose");
    let kept = projects_reply_with_env(&f, &h, &f.binary, version, args, &doc, &preview);
    assert_eq!(kept["generated_at"], "cached");
    assert_eq!(kept["projects"][0]["engine"], "compose");
    assert_eq!(inventory(), 2);

    let out = listen_before_reply(
        &h.socket(),
        &[
            reply(&json!({"version":version}).to_string()),
            reply(&doc.to_string()),
        ],
        &[
            "/v1/status",
            "/v1/projects?filter=dashboard&include_global=false&include_unregistered=false&include_meta=false&summary=false&profile=true",
        ],
        || {
            fs::write(
                f.path.join(".hack/docker-compose.yml"),
                "name: other\nservices:\n  web:\n    image: scratch\n",
            )
            .unwrap()
        },
        || listing_with_env(&f, &h, &f.binary, args, &preview),
    );
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let error: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(error["error"]["code"], "E_CONFIG_INVALID");
    assert_eq!(inventory(), 3);
    detached(&f);
}

#[test]
fn named_preview_keeps_an_unknown_private_selector_out_of_requests() {
    let (f, h, _) = listing_setup();
    let preview = [
        ("HACK_CANDIDATE_ENTRYPOINT", "hack-v5"),
        ("HACK_CANDIDATE_DEFAULT", "native"),
        ("HACK_NATIVE_BINARY", "/unavailable"),
    ];
    let hidden = listen(&h.socket(), &[], &[], || {
        listing_with_env(
            &f,
            &h,
            &f.binary,
            &["projects", "--project", "private/scratch"],
            &preview,
        )
    });
    assert!(hidden.status.success(), "{hidden:?}");
    let data: Value = serde_json::from_slice(&hidden.stdout).unwrap();
    assert_eq!(data["filter_redacted"], true);
    let requests = fs::read_to_string(f.path.join("requests")).unwrap_or_default();
    assert!(!requests.contains("private"));
    assert!(!requests.contains("volume ls "));
    detached(&f);
}

#[test]
fn named_preview_defers_borrowed_registrations_before_a_daemon_request() {
    let (f, h, _) = listing_setup();
    let managed = Home::new();
    fs::create_dir(managed.dir()).unwrap();
    let args = &["projects", "--project", "dashboard"];
    fs::write(
        f.path.join(".hack/hack.config.json"),
        r#"{"runtime":{"engine":"native"}}"#,
    )
    .unwrap();
    let env = [
        ("HACK_CANDIDATE_ENTRYPOINT", "hack-v5"),
        ("HACK_CANDIDATE_DEFAULT", "native"),
        ("HACK_NATIVE_BINARY", "/unavailable"),
        ("HACK_CANDIDATE_CLI_HOME", managed.0.to_str().unwrap()),
        ("HACK_CANDIDATE_NATIVE_HOME", managed.0.to_str().unwrap()),
    ];
    let out = listen(&managed.socket(), &[], &[], || {
        listen(&h.socket(), &[], &[], || {
            listing_with_env(&f, &h, &f.binary, args, &env)
        })
    });
    assert_eq!(out.status.code(), Some(42), "{out:?}");
    assert_eq!(
        fs::read_to_string(f.path.join("transfers")).unwrap(),
        "transfer\n"
    );
    assert!(!f.path.join("requests").exists());
}

#[test]
fn pinned_listing_rechecks_the_named_checkout_after_a_matching_reply() {
    let (f, h, mut doc) = listing_setup();
    let env = &[("HACK_RUNTIME_BACKEND", "compose")];
    let args = &["projects", "--project", "dashboard"];
    let version = env!("HACK_CLI_VERSION");
    let dir = doc["projects"][0]["project_dir"].clone();
    doc["projects"][0]["project_dir"] = json!(h.0.join("stale"));
    let fresh = projects_reply_with_env(&f, &h, &f.binary, version, args, &doc, env);
    assert_ne!(fresh["generated_at"], "cached");
    doc["projects"][0]["project_dir"] = dir;
    let out = listen_before_reply(
        &h.socket(),
        &[
            reply(&json!({"version":version}).to_string()),
            reply(&doc.to_string()),
        ],
        &[
            "/v1/status",
            "/v1/projects?filter=dashboard&include_global=false&include_unregistered=false&include_meta=false&summary=false&profile=false",
        ],
        || fs::write(f.path.join(".hack/hack.toml"), "").unwrap(),
        || listing_with_env(&f, &h, &f.binary, args, env),
    );
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let error: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(error["error"]["code"], "E_CONFIG_INVALID");
    detached(&f);
}

#[test]
fn listing_refuses_to_replay_when_the_checkout_changes_during_a_probe() {
    let (f, h, _) = listing_setup();
    let input = f.path.join(".hack/hack.toml");
    let out = listen_before_reply(
        &h.socket(),
        &[reply(r#"{"version":"incompatible"}"#)],
        &["/v1/status"],
        || fs::write(&input, "").unwrap(),
        || listing(&f, &h, &f.binary, &["projects"]),
    );
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["error"]["code"], "E_CONFIG_INVALID");
    detached(&f);

    // The same layout present from the start transfers before a probe.
    let out = listen(&h.socket(), &[], &[], || {
        listing(&f, &h, &f.binary, &["projects"])
    });
    assert_eq!(out.status.code(), Some(42));
    assert_eq!(
        fs::read_to_string(f.path.join("transfers")).unwrap(),
        "transfer\n"
    );
}

#[test]
fn listing_refreshes_intent_and_provider_without_a_docker_scan() {
    let (f, h, mut payload) = listing_setup();
    payload["projects"][0]["engine_reason"] = json!("old");
    // Explicit Compose does not require the standard release's store probe.
    fs::write(
        h.0.join("hack.config.json"),
        r#"{"runtime":{"engine":"compose"}}"#,
    )
    .unwrap();
    let data = projects_reply(
        &f,
        &h,
        &f.binary,
        env!("HACK_CLI_VERSION"),
        &["projects", "--project", "dashboard", "--timings"],
        &payload,
    );
    assert_eq!(data["generated_at"], "cached");
    assert_eq!(data["projects"][0]["autostart"]["paused"], true);
    assert_ne!(data["projects"][0]["provider"], "old");
    assert_eq!(data["projects"][0]["engine_source"], "global");
    assert!(data["projects"][0].get("engine_reason").is_none());
    assert!(data.get("profiling").is_none() && data.get("state_token").is_none());
    let requests = fs::read_to_string(f.path.join("requests")).unwrap();
    assert!(!requests.lines().any(|r| r.starts_with("ps")));
    detached(&f);
}

#[test]
fn named_listing_rechecks_inventory_and_rejects_a_different_cached_engine() {
    if !option_env!("HACK_CLI_STANDARD_NATIVE").is_some_and(|v| v != "off") {
        return;
    }
    let (f, h, mut doc) = listing_setup();
    let args = &["projects", "--project", "dashboard", "--timings"];
    let cached = projects_reply(&f, &h, &f.binary, env!("HACK_CLI_VERSION"), args, &doc);
    assert_eq!(cached["generated_at"], "cached");
    assert_eq!(cached["projects"][0]["engine_source"], "default");
    assert!(cached["projects"][0]["engine_reason"].is_string());
    let requests = fs::read_to_string(f.path.join("requests")).unwrap();
    assert_eq!(requests.lines().filter(|r| r.starts_with("ps ")).count(), 1);
    assert!(requests.contains("label=com.docker.compose.project=dashboard"));
    let summary = &[
        "projects",
        "--project",
        "dashboard",
        "--timings",
        "--summary",
    ];
    let mut brief = doc.clone();
    brief["detail_level"] = json!("summary");
    brief["projects"][0]
        .as_object_mut()
        .unwrap()
        .remove("project_dir");
    let cached = projects_reply(&f, &h, &f.binary, env!("HACK_CLI_VERSION"), summary, &brief);
    assert_eq!(cached["generated_at"], "cached");
    let requests = fs::read_to_string(f.path.join("requests")).unwrap();
    assert_eq!(requests.lines().filter(|r| r.starts_with("ps ")).count(), 2);
    brief["projects"][0]["project_dir"] = json!(h.0.join("stale"));
    let fresh = projects_reply(&f, &h, &f.binary, env!("HACK_CLI_VERSION"), summary, &brief);
    assert_ne!(fresh["generated_at"], "cached");
    doc["projects"][0]["engine"] = json!("native");
    let data = projects_reply(&f, &h, &f.binary, env!("HACK_CLI_VERSION"), args, &doc);
    assert_ne!(data["generated_at"], "cached");
    assert_eq!(data["projects"][0]["engine"], "compose");

    f.script("docker", "echo 'invalid Docker identity'");
    let out = listen(&h.socket(), &[], &[], || listing(&f, &h, &f.binary, args));
    assert_eq!(out.status.code(), Some(1));
    let error: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(error["error"]["code"], "E_COMPOSE_FAILED");
    detached(&f);
}

#[test]
fn listing_rejects_stale_incomplete_duplicate_and_wrong_detail_snapshots() {
    let (f, h, data) = listing_setup();
    for case in 0..=5 {
        let mut doc = data.clone();
        let row = data["projects"][0].clone();
        match case {
            0 => doc["projects"][0]["repo_root"] = json!("/elsewhere"),
            1 => doc["projects"][0]["status"] = json!("missing"),
            2 => doc["projects"] = json!([]),
            3 => doc["projects"] = json!([row, row]),
            4 => doc["projects"][0]["project_id"] = json!("pruned"),
            _ => {}
        }
        let mut args = vec!["projects", "--timings"];
        if case == 5 {
            args.push("--summary");
        }
        let result = projects_reply(&f, &h, &f.binary, env!("HACK_CLI_VERSION"), &args, &doc);
        assert_ne!(result["generated_at"], "cached");
        assert_eq!(result["projects"][0]["name"], "dashboard");
    }
    detached(&f);
}

#[test]
fn listing_keeps_private_filters_and_direct_requests_off_the_socket() {
    let (f, h, _) = listing_setup();
    for args in [
        &["projects", "--project", "private/scratch"][..],
        &["projects", "--no-daemon"],
        &["projects", "--observe"],
        &["projects", "--branch", "qa"],
    ] {
        let out = listen(&h.socket(), &[], &[], || listing(&f, &h, &f.binary, args));
        assert!(out.status.success(), "{out:?}");
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        if args.contains(&"--project") {
            assert_eq!(doc["filter_redacted"], true);
        }
    }
    detached(&f);
}

#[test]
#[ignore = "requires a compiled TypeScript reference"]
fn compare_cached_projects_and_status() {
    let (f, h, payload) = listing_setup();
    // The cached rows are Compose. Pin the engine on both sides, since only
    // the installed reference may have a complete Native bundle on this host.
    fs::write(
        h.0.join("hack.config.json"),
        r#"{"runtime":{"engine":"compose"}}"#,
    )
    .unwrap();
    let ts = reference();
    let version = status(&h.invoke(&f, &ts, &["status", "--json"]), "stopped")["cli_version"]
        .as_str()
        .unwrap()
        .to_owned();
    for args in [
        &["projects", "--timings"][..],
        &["projects", "--summary", "--project", "dashboard"],
        &["status"],
    ] {
        let mut doc = payload.clone();
        doc["projects"][0]["engine_source"] = json!("global");
        if args.contains(&"--summary") {
            doc["detail_level"] = json!("summary");
        }
        let left = projects_reply(&f, &h, &f.binary, env!("HACK_CLI_VERSION"), args, &doc);
        let right = projects_reply(&f, &h, &ts, &version, args, &doc);
        assert_eq!(left["generated_at"], "cached");
        assert_eq!(left, right, "{args:?}");
    }
    assert!(!f.path.join("transfers").exists());
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
#[ignore = "requires the installed standard Rust and TypeScript bundles"]
fn installed_named_listing_rejects_a_compose_cache_when_native_is_eligible() {
    let rust =
        PathBuf::from(std::env::var_os("HACK_TEST_DIRECT_CLI").expect("installed standard CLI"));
    let (f, h, mut doc) = listing_setup();
    doc["detail_level"] = json!("summary");
    let ts = reference();
    let args = &["projects", "--summary", "--project", "dashboard"];
    for exe in [&rust, &ts] {
        let probe = status(&h.invoke(&f, exe, &["status", "--json"]), "stopped");
        let version = probe["cli_version"].as_str().unwrap();
        let data = projects_reply(&f, &h, exe, version, args, &doc);
        assert_ne!(data["generated_at"], "cached");
        let row = &data["projects"][0];
        assert_eq!(row["name"], "dashboard");
        assert_eq!(row["engine"], "native");
        assert_eq!(row["engine_source"], "default");
        assert_eq!(row["engine_reason"], "eligible");
        assert_ne!(row["status"], "running");
    }
    detached(&f);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires a compiled TypeScript reference"]
fn compare_launchd_isolation_with_an_installed_plist() {
    let f = isolated();
    let h = Home::new();
    let ts = reference();
    fs::create_dir(h.dir()).unwrap();
    let path = f.path.join("Library/LaunchAgents/dance.hack.hackd.plist");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, "isolated home fixture").unwrap();
    fs::write(h.dir().join("hackd.pid"), std::process::id().to_string()).unwrap();
    // Never query the host's GUI session. The launchd unit test injects
    // reported, unavailable and mismatched service observations separately.
    for disabled in [false, true] {
        let run = |exe: &Path, args: &[&str]| {
            let mut command = h.command(&f, exe, args);
            if disabled {
                command
                    .env("HACK_LAUNCHD_DISABLE", "1")
                    .env("HACK_LAUNCHD_ALLOW_ISOLATED_HOME", "1");
            }
            command.output().unwrap()
        };
        let doc = |exe: &Path| normalized(run(exe, &["status", "--json"]), "starting");
        let actual = doc(&f.binary);
        assert_eq!(actual["launchd"]["installed"], false);
        assert_eq!(actual, doc(&ts));
        compare(run(&f.binary, &["status"]), run(&ts, &["status"]));
    }
    detached(&f);
}
