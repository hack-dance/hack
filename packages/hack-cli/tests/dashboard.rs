//! Drive the compiled binary on a real controlling PTY with a private project,
//! isolated status/log producers and no Docker, VM or interactive user session.
mod common;
#[path = "dashboard/planet.rs"]
mod planet;
#[path = "common/repository.rs"]
mod repository;
use common::Fixture;
#[path = "common/pty.rs"]
mod pty;
use pty::Pty;
use std::fs;

const BACKEND: &str = r#"
case "$1" in exec|--hack-dashboard-shell|--hack-dashboard-direct) touch "$HOME/unexpected-transfer"; exit 70;; esac
test "$1" = --no-interactive && test "$3" = --path && test "$4" = "${DASHBOARD_PROJECT:-$HOME}" || exit 99
echo "$2" >> "$HOME/calls"
case "$2" in
  ps)
    if test -f "$HOME/unstarted";then cat "$HOME/unstarted";exit 1;fi
    if test -f "$HOME/replacement"; then cat "$HOME/replacement"; exit 0; fi
    if test -f "$HOME/native"; then
      printf '%s\n' '{"ok":true,"data":{"backend":"native","items":[{"service":"api","state":"exited"},{"service":"web","state":"running"}]}}'
      exit 0
    fi
    if test -f "$HOME/stall"; then exec sleep 60; fi
    printf '%s\n' '{"composeProject":"orchard","items":[{"Service":"db","State":"running","Health":"healthy","Labels":{"hack.lifecycle.process":"true","hack.lifecycle.session":"test","hack.lifecycle.backend":"tmux"}},{"Service":"web","State":"exited"}]}'
    ;;
  logs)
    if test -f "$HOME/adopted"; then
      test "$5" = --follow && test "$6" = --tail && test "$8" = -- || exit 88
      echo "$9" >> "$HOME/requests"
      printf 'reader %s\033]52;bad\007\n' "$9"
      exec sleep 60
    fi
    if test -f "$HOME/native"; then
      test "$5" = --json && test "$6" = --follow && test "$7" = --tail && test "$8" = 1000 && test "$9" = -- || exit 88
      echo "${10}" >> "$HOME/requests"
      printf '{"type":"log","entry":{"service":"%s","message":"streaming from %s"}}\n' "${10}" "${10}"
      exec sleep 60
    fi
    printf '%s\n' '{"type":"log","ts":"2026-10-15T12:13:14Z","entry":{"level":"error","service":"db","message":"unable to write\u001b]52;bad\u0007"}}'
    printf '%s\n' '{"type":"log","entry":{"level":"info","service":"web","message":"connected"}}'
    exec sleep 60
    ;;
  up|down|restart|open)
    test "$2" != up || test "$5" = --detach
    case "$*" in *--expect-compose-project*) (action="$2"; shift 4; echo "$action $*" >> "$HOME/scope");; esac
    if test -f "$HOME/hold-action"; then
      trap 'echo INT >> "$HOME/forwarded"' INT
      trap 'echo TERM >> "$HOME/forwarded"; exit 143' TERM
      echo begun > "$HOME/started"
      remaining=100
      while test "$remaining" -gt 0; do
        sleep 0.05 || :
        remaining=$((remaining - 1))
      done
      exit 89
    fi
    printf '%s\n' begun > "$HOME/started"
    head -c 4194304 /dev/zero >&2
    head -c 4194304 /dev/zero
    echo "$2" >> "$HOME/actions"
    ;;
  *) exit 98 ;;
esac
"#;

impl Pty {
    fn start(f: &Fixture) -> Self {
        f.script("hack-cli-compat", BACKEND);
        Self::spawn(f.cmd().args(["tui", "--path"]).arg(&f.path))
    }
    fn shows(&self, words: &str) -> bool {
        let mut parser = vt100::Parser::new(26, 102, 0);
        parser.process(&self.bytes);
        parser.screen().contents().contains(words)
    }
    fn finish(&mut self, code: i32) {
        self.expect_exit(code);
        assert!(self.sent("\x1b[?1049h") && self.sent("\x1b[?1049l"));
    }
}

#[test]
fn project_dashboard_search_and_single_action_drain() {
    let f = Fixture::new();
    let mut p = Pty::start(&f);
    p.until(|p| p.shows("orchard") && p.shows("connected") && p.shows("unable to write"));
    assert!(!p.sent("\x1b]52;"));
    p.send(b"/qrd");
    p.until(|p| p.shows("No matching entries") && p.shows("Find  qrd"));
    assert!(!f.path.join("started").exists());
    p.send(b"\rxur");
    p.until(|_| f.path.join("started").is_file());
    p.send(b"q");
    p.finish(0);
    assert_eq!(fs::read_to_string(f.path.join("actions")).unwrap(), "up\n");
    assert_eq!(
        fs::read_to_string(f.path.join("calls"))
            .unwrap()
            .lines()
            .filter(|s| matches!(*s, "up" | "down" | "restart"))
            .count(),
        1
    );
}

#[test]
fn entry_registers_the_checkout_and_a_replaced_name_revokes_control() {
    let f = Fixture::new();
    let mut p = Pty::start(&f);
    p.until(|p| p.shows("connected"));
    p.send(b"q");
    p.finish(0);
    let path = f.path.join(".hack/projects.json");
    let mut registry: serde_json::Value =
        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let rows = registry["projects"].as_array_mut().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["name"], "dashboard");
    assert_eq!(rows[0]["repoRoot"], serde_json::json!(f.path));
    let mut p = Pty::spawn(f.cmd().args(["tui", "--project", "dashboard"]));
    p.until(|p| p.shows("connected"));
    rows[0]["id"] = "other-registration".into();
    fs::write(&path, serde_json::to_vec(&registry).unwrap()).unwrap();
    p.send(b"u");
    p.until(|p| {
        p.shows("Could not start the selected project command") || p.shows("Project changed")
    });
    p.send(b"q");
    p.finish(0);
    assert!(!f.path.join("started").exists());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&fs::read(path).unwrap()).unwrap(),
        registry
    );
}

#[test]
fn dashboard_links_the_current_checkout_without_replacing_the_registered_primary() {
    let f = Fixture::new();
    let primary = f.path.join("primary");
    let worktree = f.path.join("topic");
    fs::create_dir_all(primary.join(".hack")).unwrap();
    fs::write(
        primary.join(".hack/hack.config.json"),
        br#"{"name":"orchard"}"#,
    )
    .unwrap();
    repository::git(&primary, &["init", "-q"]);
    repository::git(&primary, &["add", ".hack/hack.config.json"]);
    repository::git(&primary, &["commit", "-qm", "fixture"]);
    repository::git(
        &primary,
        &["worktree", "add", "-q", "-b", "demo/current", "../topic"],
    );
    let path = f.path.join(".hack/projects.json");
    f.script("hack-cli-compat", BACKEND);
    let visit = |root: &std::path::Path| {
        let mut p = Pty::spawn(
            f.cmd()
                .env("DASHBOARD_PROJECT", root)
                .args(["tui", "--path"])
                .arg(root),
        );
        p.until(|p| p.shows("connected"));
        p.send(b"q");
        p.finish(0);
        serde_json::from_slice::<serde_json::Value>(&fs::read(&path).unwrap()).unwrap()
    };
    let first = visit(&primary);
    let linked = visit(&worktree);
    assert_eq!(linked["projects"].as_array().unwrap().len(), 1);
    let entry = &linked["projects"][0];
    assert_eq!(entry["id"], first["projects"][0]["id"]);
    assert_eq!(entry["repoRoot"], serde_json::json!(primary));
    let copies = entry["worktrees"].as_array().unwrap();
    assert_eq!(copies.len(), 1);
    assert_eq!(copies[0]["path"], serde_json::json!(worktree));
    assert_eq!(copies[0]["branch"], "demo/current");
    assert!(!f.path.join("started").exists());
}

#[test]
fn a_nearer_project_revokes_the_dashboard_path_before_an_action() {
    let f = Fixture::new();
    f.script("hack-cli-compat", BACKEND);
    let dir = f.path.join("child");
    fs::create_dir(&dir).unwrap();
    let mut p = Pty::spawn(f.cmd().args(["tui", "--path"]).arg(&dir));
    p.until(|p| p.shows("connected"));
    fs::create_dir(dir.join(".hack")).unwrap();
    fs::write(dir.join(".hack/hack.config.json"), br#"{"name":"other"}"#).unwrap();
    p.send(b"r");
    p.until(|p| {
        p.shows("Could not start the selected project command") || p.shows("Project changed")
    });
    p.send(b"q");
    p.finish(0);
    assert!(!f.path.join("started").exists());
    let calls = fs::read_to_string(f.path.join("calls")).unwrap();
    assert!(calls.lines().all(|line| matches!(line, "ps" | "logs")));
}

#[test]
fn a_pending_status_cannot_authorize_a_project_command() {
    let f = Fixture::new();
    fs::write(f.path.join("stall"), "").unwrap();
    let mut p = Pty::start(&f);
    p.until(|p| p.shows("Reading services") && f.path.join("calls").is_file());
    p.send(b"urdoq");
    p.finish(0);
    assert_eq!(fs::read_to_string(f.path.join("calls")).unwrap(), "ps\n");
}

#[test]
fn replacing_the_selected_directory_revokes_the_next_action() {
    let f = Fixture::new();
    let mut p = Pty::start(&f);
    p.until(|p| p.shows("connected"));
    let dir = f.path.join(".hack");
    fs::rename(&dir, f.path.join("prior")).unwrap();
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("hack.config.json"), br#"{"name":"replacement"}"#).unwrap();
    p.send(b"u");
    p.until(|p| p.shows("Could not start the selected project command"));
    p.send(b"q");
    p.finish(0);
    assert!(!f.path.join("started").exists());
    let calls = fs::read_to_string(f.path.join("calls")).unwrap();
    assert!(calls.lines().all(|line| matches!(line, "ps" | "logs")));
}

#[test]
fn a_second_signal_reaches_the_owned_action_after_the_tty_is_restored() {
    let f = Fixture::new();
    fs::write(f.path.join("hold-action"), b"").unwrap();
    let mut p = Pty::start(&f);
    p.until(|p| p.shows("orchard"));
    p.send(b"u");
    p.until(|_| f.path.join("started").exists());
    p.send(b"\x03");
    let events = f.path.join("forwarded");
    p.until(|p| p.sent("\x1b[?1049l") && fs::read_to_string(&events).is_ok_and(|s| s == "INT\n"));
    // SAFETY: p.child is a live, unreaped process from this test.
    assert_eq!(unsafe { libc::kill(p.child.id() as i32, libc::SIGTERM) }, 0);
    p.finish(143);
    assert_eq!(fs::read_to_string(&events).unwrap(), "INT\nTERM\n");
    assert_eq!(
        fs::read_to_string(f.path.join("calls"))
            .unwrap()
            .lines()
            .filter(|line| *line == "up")
            .count(),
        1
    );
}

#[test]
fn stalled_reads_never_prevent_quit_or_signal_teardown() {
    let f = Fixture::new();
    fs::write(f.path.join("stall"), "").unwrap();
    for signal in [0, libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT] {
        let mut p = Pty::start(&f);
        p.until(|p| p.shows("Reading services"));
        if signal == 0 {
            p.send(b"q");
        } else {
            // SAFETY: pid of this harness's own unreaped dashboard.
            assert_eq!(unsafe { libc::kill(p.child.id() as i32, signal) }, 0);
        }
        p.finish(if signal == 0 { 0 } else { 128 + signal });
    }
}

#[test]
fn attachment_gives_back_the_tty_and_resumes_even_on_child_failure() {
    let f = Fixture::new();
    f.script(
        "tmux",
        r#"
test "$1" = attach && test "$2" = -d && test "$3" = -t && test "$4" = '=test' || exit 98
test -t 0 && test -t 1
stty -a | grep -Eq '(^|[ ;])icanon([ ;]|$)' || exit 97
touch "$HOME/handoff"
exit 1"#,
    );
    let mut p = Pty::start(&f);
    p.until(|p| p.shows("healthy"));
    p.send(b"ji");
    p.until(|p| p.shows("Interactive attach failed"));
    assert!(f.path.join("handoff").exists());
    p.send(b"q");
    p.finish(0);
}

#[test]
fn signal_during_handoff_restores_the_tty_and_reaps_the_attached_client() {
    let f = Fixture::new();
    f.script(
        "tmux",
        r#"
stty raw -echo
trap '' TERM
touch "$HOME/raw-client"
exec sleep 30"#,
    );
    let mut p = Pty::start(&f);
    p.until(|p| p.shows("healthy"));
    p.send(b"ji");
    p.until(|_| f.path.join("raw-client").is_file());
    // SAFETY: pid of this harness's own unreaped dashboard.
    assert_eq!(unsafe { libc::kill(p.child.id() as i32, libc::SIGTERM) }, 0);
    p.finish(143);
}

#[test]
fn no_terminal_no_escapes_no_backend() {
    let f = Fixture::new();
    f.script("hack-cli-compat", "exit 99");
    let result = f.cmd().arg("tui").output().unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(result.stdout.is_empty());
    assert!(String::from_utf8_lossy(&result.stderr).contains("requires a TTY"));
}

fn native_fixture() -> Fixture {
    let f = Fixture::new();
    fs::write(f.path.join("native"), b"").unwrap();
    fs::write(
        f.path.join(".hack/hack.config.json"),
        br#"{"name":"dashboard","controlPlane":{"tui":{"logs":{"historyTailStep":3000}}}}"#,
    )
    .unwrap();
    f
}

#[test]
fn missing_direct_owner_cannot_transfer_logs_or_restart_to_another_engine() {
    let f = native_fixture();
    let data = serde_json::json!({"ok":true,"data":{"backend":"native","status":"observed","dashboardDirect":"d".repeat(64),
        "items":[{"service":"bound-web","state":"running"}]}});
    fs::write(
        f.path.join("replacement"),
        serde_json::to_vec(&data).unwrap(),
    )
    .unwrap();
    let mut p = Pty::start(&f);
    p.until(|p| p.shows("bound-web"));
    p.send(b"R");
    p.until(|p| p.shows("Native controls the whole project"));
    p.send(b"r");
    p.until(|p| p.shows("restart failed"));
    p.send(b"q");
    p.finish(0);
    let calls = fs::read_to_string(f.path.join("calls")).unwrap();
    assert!(calls.lines().all(|line| line == "ps"));
    for name in ["actions", "started", "unexpected-transfer"] {
        assert!(!f.path.join(name).exists());
    }
}

#[test]
fn unavailable_direct_shell_never_transfers_and_returns_the_keyboard() {
    let f = native_fixture();
    let data = serde_json::json!({"ok": true, "data": {"backend":"native", "items": [
        {"service":"web","state":"running","dashboardShell":"a".repeat(64)}
    ]}});
    fs::write(
        f.path.join("replacement"),
        serde_json::to_vec(&data).unwrap(),
    )
    .unwrap();
    let mut p = Pty::start(&f);
    p.until(|p| p.shows("streaming from web"));
    p.send(b"i");
    p.until(|p| p.shows("Interactive attach failed"));
    p.send(b"q");
    p.finish(0);
    assert!(!f.path.join("unexpected-transfer").exists());
    assert!(p.bytes.windows(8).filter(|b| *b == b"\x1b[?1049h").count() >= 2);
}

#[test]
fn fresh_native_dashboard_offers_start_then_follows_the_first_service() {
    for (status, hint) in [
        ("runtime_not_set_up", "runtime not set up"),
        ("not_started", "not started"),
    ] {
        let f = native_fixture();
        let data =
            serde_json::json!({"ok":true,"data":{"backend":"native","status":status,"items":[]}});
        fs::write(
            f.path.join("replacement"),
            serde_json::to_vec(&data).unwrap(),
        )
        .unwrap();
        let mut p = Pty::start(&f);
        p.until(|p| {
            p.shows(hint) && p.shows("Press u to start the project") && p.shows("u start project")
        });
        assert!(!p.shows("Select a service") && !p.shows("0/0 running"));
        assert!(!f.path.join("requests").exists());
        p.send(b"u");
        p.until(|_| f.path.join("started").exists());
        fs::remove_file(f.path.join("replacement")).unwrap();
        p.until(|p| p.shows("streaming from web") && !p.shows("u start project"));
        p.send(b"q");
        p.finish(0);
        assert_eq!(fs::read_to_string(f.path.join("actions")).unwrap(), "up\n");
        assert_eq!(
            fs::read_to_string(f.path.join("requests")).unwrap(),
            "web\n"
        );
    }
}

#[test]
fn native_log_selection_tracks_one_verified_service_at_a_time() {
    let f = native_fixture();
    let mut p = Pty::start(&f);
    p.until(|p| p.shows("streaming from web"));
    p.send(b"k");
    p.until(|p| p.shows("streaming from api"));
    p.send(b"k");
    p.until(|p| p.shows("Select a service for live logs"));
    p.send(b"q");
    p.finish(0);
    assert_eq!(
        fs::read_to_string(f.path.join("requests")).unwrap(),
        "web\napi\n"
    );
}

#[test]
fn selected_actions_recheck_status_pin_the_compose_project_and_never_expand_the_scope() {
    for (key, args) in [
        (
            b'U',
            "up --detach --target local --expect-compose-project orchard web",
        ),
        (
            b'D',
            "down --target local --expect-compose-project orchard --service web",
        ),
        (
            b'R',
            "restart --target local --expect-compose-project orchard web",
        ),
    ] {
        let f = Fixture::new();
        let mut p = Pty::start(&f);
        p.until(|p| p.shows("orchard") && p.shows("connected"));
        p.send(b"U");
        p.until(|p| p.shows("Select a Compose service first"));
        p.send(b"j");
        p.until(|p| !p.shows("Select a Compose service first"));
        p.send(b"D");
        p.until(|p| p.shows("Select a Compose service first") && p.shows("unable to write"));
        p.send(&[b'j', key, key, b'r']);
        p.until(|_| f.path.join("scope").exists());
        p.send(b"q");
        p.finish(0);
        assert_eq!(
            fs::read_to_string(f.path.join("scope")).unwrap(),
            format!("{args}\n")
        );
        let calls = fs::read_to_string(f.path.join("calls")).unwrap();
        assert!(calls.lines().filter(|line| *line == "ps").count() >= 2);
        assert_eq!(
            calls
                .lines()
                .filter(|line| matches!(*line, "up" | "down" | "restart"))
                .count(),
            1
        );
    }
}

#[test]
fn a_changed_project_removed_service_or_native_backend_cannot_fall_back_to_a_project_action() {
    for next in [
        r#"{"composeProject":"new","items":[{"Service":"web","State":"running"}]}"#,
        r#"{"composeProject":"orchard","items":[]}"#,
        r#"{"project":"orchard","items":[{"Service":"web","State":"running"}]}"#,
        r#"{"ok":true,"data":{"composeProject":"orchard","items":[{"service":"web","state":"running"}]}}"#,
    ] {
        let f = Fixture::new();
        let mut p = Pty::start(&f);
        p.until(|p| p.shows("orchard") && p.shows("connected"));
        p.send(b"jj");
        p.until(|p| p.shows("R restart service"));
        fs::write(f.path.join("replacement"), next).unwrap();
        p.send(b"R");
        p.until(|p| p.shows("nothing ran"));
        p.send(b"q");
        p.finish(0);
        assert!(!f.path.join("actions").exists());
        assert!(!f.path.join("scope").exists());
    }
}

#[test]
fn quitting_a_pending_service_check_cancels_the_intent() {
    let f = Fixture::new();
    let mut p = Pty::start(&f);
    p.until(|p| p.shows("orchard") && p.shows("connected"));
    fs::write(f.path.join("stall"), "").unwrap();
    p.send(b"jjD");
    p.until(|p| p.shows("Checking web before down"));
    p.send(b"q");
    p.finish(0);
    assert!(!f.path.join("started").exists());
}

#[test]
fn real_status_follow_and_selected_actions_need_only_the_rust_binary_and_docker() {
    let f = Fixture::new();
    fs::create_dir(f.path.join("state")).unwrap();
    fs::write(
        f.path.join(".hack/hack.config.json"),
        r#"{"name":"orchard","dev_host":"orchard.hack","internal":{"dns":false,"tls":false}}"#,
    )
    .unwrap();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "name: orchard\nservices:\n  web:\n    image: scratch\n  db:\n    image: scratch\n",
    )
    .unwrap();
    f.script("docker",r#"
case "$1" in
  version) exit ;;
  info) echo fixture-daemon ;;
  inspect) echo '{"Id":"a1","State":{"Status":"running","StartedAt":"2026-01-02T00:00:00Z"}}' ;;
  stop) echo "$*" >> "$HOME/actions"; echo a1 ;;
  events) exit ;;
  ps|compose)
    case " $* " in
      *" logs "*)
        echo "orchard-web-1 | orchard listener ready"
        exec sleep 30 ;;
      *" ps --all "*)
        echo "{\"ID\":\"a1\",\"Service\":\"web\",\"Name\":\"orchard-web-1\",\"Project\":\"orchard\",\"State\":\"running\",\"Status\":\"running\",\"Labels\":{\"com.docker.compose.project.working_dir\":\"$HOME/.hack\",\"com.docker.compose.oneoff\":\"False\"}}" ;;
      *" up "*) echo "$*" >> "$HOME/actions" ;;
    esac ;;
  *) exit 81 ;;
esac
"#);
    let mut p = Pty::spawn(
        f.cmd()
            .env("HACK_HOME", f.path.join("state"))
            .args(["tui", "--path"])
            .arg(&f.path),
    );
    p.until(|p| p.shows("web") && p.shows("orchard listener ready"));
    p.send(b"j");
    for (key, notice) in [
        (b'U', "up web finished"),
        (b'R', "restart web finished"),
        (b'D', "down web finished"),
    ] {
        p.send(&[key]);
        p.until(|p| p.shows(notice));
    }
    p.send(b"q");
    p.finish(0);
    let trace = fs::read_to_string(f.path.join("actions")).unwrap();
    let actions: Vec<_> = trace.lines().collect();
    assert_eq!(actions.len(), 5, "{trace}");
    for (i, action) in actions[..4].iter().enumerate() {
        assert!(action.ends_with("--no-deps web"), "{trace}");
        assert_eq!(action.contains("--force-recreate"), i == 2);
        assert_eq!(action.contains("--no-start"), i % 2 == 0);
    }
    assert!(
        actions[4].starts_with("stop ") && actions[4].ends_with("-- a1"),
        "{trace}"
    );
}

#[test]
fn stopped_authored_projects_wait_for_services_before_following_logs() {
    let f = Fixture::new();
    let status = f.path.join("replacement");
    fs::write(
        &status,
        br#"{"ok":true,"data":{"composeProject":"orchard","stopped":true,"pending":false,"services":[]}}"#,
    )
    .unwrap();
    let mut p = Pty::start(&f);
    p.until(|p| p.shows("u start project") || p.shows("connected"));
    assert!(p.shows("saved compose") && p.shows("stopped"));
    assert!(p.shows("Logs appear after startup"));
    assert!(!p.shows("0/0 running"));

    // A different terminal starts the same project. Refresh must open one reader.
    fs::write(
        &status,
        br#"{"ok":true,"data":{"composeProject":"orchard","stopped":false,"pending":false,"services":[{"service":"web","status":"running"}]}}"#,
    )
    .unwrap();
    p.send(b"g");
    p.until(|p| p.shows("1/1 running") && p.shows("connected"));
    p.send(b"q");
    p.finish(0);
    let calls = fs::read_to_string(f.path.join("calls")).unwrap();
    assert_eq!(calls.lines().filter(|&cmd| cmd == "logs").count(), 1);
    assert!(!f.path.join("actions").exists());
}

#[test]
fn authored_compose_status_keeps_logs_and_disallows_classic_service_switches() {
    let f = Fixture::new();
    fs::write(f.path.join("replacement"),r#"{"ok":true,"data":{"composeProject":"orchard","stopped":false,"pending":false,"beforeHooksPending":false,"services":[{"service":"web","status":"running","health":"healthy","oneoff":false,"exitCode":0}]}}"#).unwrap();
    let mut p = Pty::start(&f);
    p.until(|p| p.shows("saved compose") && p.shows("1/1 running") && p.shows("connected"));
    p.send(b"jR");
    p.until(|p| p.shows("whole project"));
    assert!(!f.path.join("actions").exists());
    assert!(!f.path.join("scope").exists());
    p.send(b"r");
    p.until(|p| p.shows("restart finished"));
    p.send(b"q");
    p.finish(0);
    assert_eq!(
        fs::read_to_string(f.path.join("actions")).unwrap(),
        "restart\n"
    );
}

#[test]
fn adopted_stream_is_plain_terminal_safe_and_switches_only_to_the_selected_service() {
    let f = Fixture::new();
    fs::write(f.path.join("replacement"),r#"{"owner":"legacy-compose","services":[{"service":"api","status":"exited"},{"service":"web","status":"running"}]}"#).unwrap();
    fs::write(f.path.join("adopted"), "").unwrap();
    let mut p = Pty::start(&f);
    p.until(|p| p.shows("adopted compose") && p.shows("reader web"));
    assert!(!p.sent("\x1b]52;"));
    p.send(b"k");
    p.until(|p| p.shows("reader api"));
    p.send(b"U");
    p.until(|p| p.shows("whole project"));
    p.send(b"q");
    p.finish(0);
    assert_eq!(
        fs::read_to_string(f.path.join("requests")).unwrap(),
        "web\napi\n"
    );
    assert!(!f.path.join("actions").exists());
}

#[test]
fn a_never_started_project_offers_up_only_for_a_complete_typed_absence() {
    for valid in [false, true] {
        let f = Fixture::new();
        let detail = if valid {
            r#"{"reason":"not_started"}"#
        } else {
            r#"{"reason":"not_started","diagnostics":[{}]}"#
        };
        fs::write(
            f.path.join("unstarted"),
            format!(r#"{{"ok":false,"error":{{"code":"E_PROJECT_NOT_FOUND","detail":{detail}}}}}"#),
        )
        .unwrap();
        let mut p = Pty::start(&f);
        if valid {
            p.until(|p| p.shows("not started"));
            p.send(b"rdU");
            p.until(|p| p.shows("start the project first"));
            assert!(!f.path.join("started").exists());
            p.send(b"u");
            p.until(|p| p.shows("up finished"));
        } else {
            p.until(|p| p.shows("Status unavailable"));
            p.send(b"u");
            p.until(|p| p.shows("Refresh project status"));
        }
        p.send(b"q");
        p.finish(0);
        assert_eq!(f.path.join("started").is_file(), valid);
        assert!(
            !fs::read_to_string(f.path.join("calls"))
                .unwrap()
                .lines()
                .any(|v| v == "logs")
        );
    }
}
