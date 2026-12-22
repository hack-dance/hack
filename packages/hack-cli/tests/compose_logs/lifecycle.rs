use super::{Fixture, calls, cmd, events, pty::Pty, setup, stream};
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions, Permissions},
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::Stdio,
    thread,
    time::{Duration, Instant},
};

const TIME: &str = "2026-01-02T03:04:05.123Z";

fn root(f: &Fixture) -> PathBuf {
    let dir = f.path.join(".hack/.internal/lifecycle");
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();
    dir
}

fn write(path: &Path, text: &str) {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
}

fn entry(label: &str, service: &str) -> Value {
    json!({"composeProject":label,"projectName":"shop","backend":"supervisor",
           "sessionName":"fixture","updatedAt":TIME,
           "processes":[{"name":service,"windowName":"test","logPath":"unused.log"}]})
}

fn no_docker(f: &Fixture) {
    assert!(!f.path.join("calls").exists());
    assert!(!f.path.join("transfers").exists());
}

#[test]
fn explicit_follow_wins_and_includes_only_declared_compose_services() {
    let f = setup();
    fs::write(f.path.join("log"), "shop-api-1 | last").unwrap();
    fs::write(f.path.join("status"), "23").unwrap();
    for options in [
        &["--follow"][..],
        &["--no-follow", "-f"],
        &["--follow", "--no-follow"],
        &["--no-interactive", "--follow"],
    ] {
        fs::write(f.path.join("calls"), "").unwrap();
        let out = cmd(&f)
            .args(options)
            .args(["--json", "--services", "other,api,api", "--tail", "1"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(23), "{out:?}");
        let rows = stream(&out, true);
        assert_eq!(rows[0]["services"], json!(["other", "api"]));
        assert_eq!(rows[1]["entry"]["message"], "last");
        assert_eq!(rows[2]["reason"], "exit:23");
        assert_eq!(
            calls(&f),
            "compose -p shop logs -f --tail 1 --timestamps --no-color api\n"
        );
    }
    assert!(!f.path.join(".hack/.internal").exists());
}

#[test]
fn terminal_defaults_follow_but_respects_each_opt_out() {
    let f = setup();
    for (args, setting, follow) in [
        (&[][..], "", true),
        (&["--no-follow"], "", false),
        (&["--no-interactive"], "", false),
        (&[], " YES ", false),
        (&["-f"], "1", true),
    ] {
        fs::write(f.path.join("calls"), "").unwrap();
        let mut pty = Pty::spawn(
            cmd(&f)
                .arg("--json")
                .args(args)
                .env("HACK_NO_INTERACTIVE", setting),
        );
        pty.expect_exit(0);
        assert!(pty.sent(&format!("\"follow\":{follow}")));
        assert_eq!(calls(&f).contains(" logs -f "), follow);
    }
}

#[test]
fn persistent_and_unknown_services_use_only_the_selected_project_file() {
    let f = setup();
    let dir = root(&f);
    write(
        &dir.join("state.json"),
        &json!({"entries":[entry("shop--dev"," worker "),entry("shop","api")]}).to_string(),
    );
    write(
        &dir.join("shop.log"),
        &format!("{TIME}\tworker\tstdout\twrong project\n"),
    );
    write(
        &dir.join("unused.log"),
        &format!("{TIME}\tworker\tstdout\twrong path\n"),
    );
    write(
        &dir.join("shop--dev.log"),
        &format!(
            "bad record\n{TIME}\tworker\tstderr\terr\ttext\r\n{TIME}\tapi\tstdout\tother\n{TIME}\tserver-7\tmeta\tfinal"
        ),
    );
    let out = cmd(&f)
        .args(["--branch", "dev", "--services", "worker,server-7,unknown"])
        .env("PATH", "")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"shop--dev/server-7 | final\n");
    assert_eq!(out.stderr, b"shop--dev/worker | err\ttext\n");
    let out = cmd(&f)
        .args(["--branch", "dev", "--json", "server-7"])
        .output()
        .unwrap();
    let rows = events(&out);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[1]["ts"], TIME);
    assert_eq!(
        rows[1]["entry"],
        json!({"timestamp":TIME,"source":"compose","project":"shop--dev",
         "service":"server-7","instance":"7","raw":"final","message":"final","stream":"stdout"})
    );
    // A journal without a log file is still evidence of persistent ownership.
    fs::remove_file(dir.join("shop--dev.log")).unwrap();
    let out = cmd(&f)
        .args(["--json", "--branch", "dev", "worker"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(events(&out).len(), 2);
    no_docker(&f);
}

#[test]
fn mixed_selection_drains_both_sources_before_reporting_docker_exit() {
    let f = setup();
    let dir = root(&f);
    write(
        &dir.join("state.json"),
        &json!({"entries":[entry("shop","worker")]}).to_string(),
    );
    let log = dir.join("shop.log");
    let payload = r#"{"msg":"hello","level":40,"n":1}"#;
    write(
        &log,
        &format!(
            "{TIME}\tworker\tstderr\t{payload}\n{TIME}\tapi\tmeta\tlocal\n{TIME}\tother\tstderr\tskip\n"
        ),
    );
    fs::write(f.path.join("log"), "shop-api-2 | remote").unwrap();
    fs::write(f.path.join("status"), "7").unwrap();
    let out = cmd(&f)
        .args(["--json", "--services", "worker,api"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(7));
    assert!(out.stderr.is_empty());
    let rows = events(&out);
    assert_eq!(rows.len(), 5);
    assert_eq!(rows[0]["services"], json!(["worker", "api"]));
    assert_eq!(rows[4]["reason"], "exit:7");
    assert!(rows.iter().any(|r| r["entry"]["message"] == "remote"));
    assert!(rows.iter().any(|r| r["entry"]["message"] == "local"));
    let record = rows
        .iter()
        .find(|r| r["entry"]["service"] == "worker")
        .unwrap();
    assert_eq!(
        record["entry"],
        json!({"project":"shop","service":"worker","timestamp":TIME,
        "source":"compose","stream":"stderr","fields":{"n":"1"},"level":"warn","message":payload,"raw":payload})
    );
    assert_eq!(
        calls(&f),
        "compose -p shop logs --tail 200 --timestamps --no-color api\n"
    );
    let out = cmd(&f)
        .args(["--json", "--max-line-bytes", "5", "worker"])
        .output()
        .unwrap();
    let capped = &events(&out)[1]["entry"];
    assert_eq!(capped["message"], &payload[..5]);
    assert_eq!(capped["raw"], &payload[..5]);
    assert_eq!(capped["truncated"], true);
    assert!(capped.get("fields").is_none());
    assert_eq!(calls(&f).lines().count(), 1);
}

#[test]
fn lifecycle_tail_counts_raw_lines_before_time_and_service_filters() {
    let f = setup();
    let log = root(&f).join("shop.log");
    for end in ["", "\n"] {
        let large = "z".repeat(129_000);
        write(
            &log,
            &format!(
                "{TIME}\ttask\tstdout\told\n{TIME}\ttask\tstdout\t{large}\n{TIME}\tapi\tstdout\tother\n{TIME}\ttask\tstdout\tend{end}"
            ),
        );
        for (n, expected) in [
            ("0", String::new()),
            ("2", "shop/task | end\n".into()),
            ("3", format!("shop/task | {large}\nshop/task | end\n")),
        ] {
            let out = cmd(&f).args(["--tail", n, "task"]).output().unwrap();
            assert!(out.status.success() && out.stderr.is_empty());
            assert!(out.stdout == expected.as_bytes());
        }
    }
    write(
        &log,
        "2026-01-02T03:04:05.122Z\ttask\tstdout\tearly\n2026-01-02T05:04:05.123456789+02:00\ttask\tstdout\tboundary\nunknown\ttask\tmeta\tkeep\n2026-01-02T03:04:05.124Z\ttask\tstdout\tlate\n",
    );
    let out = cmd(&f)
        .args(["--since", TIME, "--until", TIME, "task"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"shop/task | boundary\nshop/task | keep\n");
    no_docker(&f);
}

#[test]
fn legacy_log_only_after_down_yields_to_a_current_file_or_launch() {
    let f = setup();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "name: shop_v2\nservices:\n  api:\n    image: scratch\n",
    )
    .unwrap();
    let dir = root(&f);
    let legacy = dir.join("shop-v2.log");
    write(&legacy, &format!("{TIME}\ttask\tstdout\tlegacy\n"));
    let out = cmd(&f).arg("task").output().unwrap();
    assert_eq!(out.stdout, b"shop_v2/task | legacy\n");
    let current = dir.join("shop_v2.log");
    write(&current, &format!("{TIME}\ttask\tstdout\tcurrent\n"));
    let out = cmd(&f).arg("task").output().unwrap();
    assert_eq!(out.stdout, b"shop_v2/task | current\n");
    no_docker(&f);
    fs::remove_file(current).unwrap();
    write(
        &dir.parent().unwrap().join("runtime-state.json"),
        &json!({"entries":[{
        "composeProject":"shop_v2","launchBranch":null,"launchComposeBase":"shop_v2",
        "envName":null,"updatedAt":TIME}]})
        .to_string(),
    );
    let out = cmd(&f).arg("task").output().unwrap();
    assert!(out.status.success() && out.stdout.is_empty());
    assert_eq!(
        calls(&f),
        "compose -p shop_v2 logs --tail 200 --timestamps --no-color task\n"
    );
}

#[test]
fn ambiguous_legacy_state_and_unsafe_log_inputs_defer_before_any_output() {
    let f = setup();
    let dir = root(&f);
    let state = dir.join("state.json");
    let log = dir.join("shop.log");
    let transfer = || {
        let out = cmd(&f).arg("--json").output().unwrap();
        assert_eq!(out.status.code(), Some(42), "{out:?}");
        assert!(out.stderr.is_empty() && out.stdout.is_empty() && !f.path.join("calls").exists());
    };
    for raw in [
        "{".into(),
        json!({"entries":[{"composeProject":"shop"}]}).to_string(),
        json!({"entries":[entry("shop","worker"),entry(" shop ","api")]}).to_string(),
    ] {
        write(&state, &raw);
        transfer();
        assert_eq!(fs::read_to_string(&state).unwrap(), raw);
    }
    write(&state, &json!({"entries":[]}).to_string());
    symlink(f.path.join("log"), &log).unwrap();
    transfer();
    fs::remove_file(&log).unwrap();
    write(&log, "");
    fs::hard_link(&log, dir.join("alias")).unwrap();
    transfer();
    fs::remove_file(dir.join("alias")).unwrap();
    fs::set_permissions(&log, Permissions::from_mode(0o644)).unwrap();
    transfer();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "name: shop_v2\nservices: {}\n",
    )
    .unwrap();
    write(
        &state,
        &json!({"entries":[entry("shop-v2","worker")]}).to_string(),
    );
    transfer();
}

#[test]
fn idle_follow_observes_creation_truncation_and_rotation_without_reusing_partial_lines() {
    let f = setup();
    let mut pty = Pty::spawn(cmd(&f).args(["--json", "--follow", "--tail", "0", "task"]));
    pty.until(|p| p.sent("\"follow\":true"));
    assert!(!f.path.join(".hack/.internal").exists());
    let log = root(&f).join("shop.log");
    write(
        &log,
        &format!("{TIME}\ttask\tstdout\tfirst-long-record\n{TIME}\ttask\tstdout\tpartial"),
    );
    pty.until(|p| p.sent("first-long-record"));
    write(&log, &format!("{TIME}\ttask\tstdout\tsecond\n"));
    pty.until(|p| p.sent("second"));
    let mut file = OpenOptions::new().append(true).open(&log).unwrap();
    write!(
        file,
        "{TIME}\ttask\tstdout\tbefore\n{TIME}\ttask\tstdout\tunfinished"
    )
    .unwrap();
    pty.until(|p| p.sent("before"));
    let replacement = log.with_extension("new");
    write(&replacement, &format!("{TIME}\ttask\tstdout\tthird\n"));
    fs::rename(replacement, &log).unwrap();
    pty.until(|p| p.sent("third"));
    pty.send(&[3]);
    pty.expect_exit(130);
    assert!(!pty.sent("partial") && !pty.sent("unfinished") && !pty.sent("\"type\":\"end\""));
    no_docker(&f);
}

#[test]
fn idle_follow_returns_when_its_pager_closes() {
    let f = setup();
    let mut child = cmd(&f)
        .args(["--json", "-f", "task"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let deadline = Instant::now() + Duration::from_secs(6);
    use std::os::fd::AsRawFd;
    let mut poll = libc::pollfd {
        fd: stdout.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: the borrowed reader stays open through poll.
    assert!(unsafe { libc::poll(&mut poll, 1, 4000) } > 0);
    let mut line = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(stdout), &mut line).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap()["type"],
        "start"
    );
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the closed pager did not cancel the reader");
        }
        thread::sleep(Duration::from_millis(10));
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    no_docker(&f);
}

#[test]
fn replacement_by_a_link_stops_live_output_and_never_replays() {
    let f = setup();
    let dir = root(&f);
    let log = dir.join("shop.log");
    write(&log, &format!("{TIME}\ttask\tstdout\tbegin\n"));
    let mut pty = Pty::spawn(cmd(&f).args(["-f", "--json", "task"]));
    pty.until(|p| p.sent("begin"));
    let other = dir.join("unselected.log");
    write(&other, &format!("{TIME}\ttask\tstdout\tunselected\n"));
    let temp = dir.join("pending");
    symlink(other, &temp).unwrap();
    fs::rename(temp, log).unwrap();
    pty.expect_exit(1);
    assert!(pty.sent("E_COMPOSE_FAILED"));
    assert!(!pty.sent("unselected") && !pty.sent("\"type\":\"end\""));
    no_docker(&f);
}

#[test]
fn mixed_follow_can_read_a_late_file_and_exit_after_both_pipes_drain() {
    let f = setup();
    f.script(
        "docker",
        r#"
echo "$*" >> "$HOME/calls"
echo "shop-api-1 | start-docker"
for n in 1 2 3 4 5 6 7 8; do
    if test -e "$HOME/done";then
        printf 'shop-api-1 | last-docker' >&2
        exit 9
    fi
    sleep 1
done
exit 99"#,
    );
    let mut pty = Pty::spawn(cmd(&f).args(["--json", "--services", "api,task", "--tail", "0"]));
    pty.until(|p| p.sent("start-docker"));
    write(
        &root(&f).join("shop.log"),
        &format!("{TIME}\ttask\tstdout\tlate-message\n"),
    );
    pty.until(|p| p.sent("late-message"));
    File::create(f.path.join("done")).unwrap();
    pty.expect_exit(9);
    let records: Vec<Value> = std::str::from_utf8(&pty.bytes)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(records.len(), 5);
    assert_eq!(records[3]["entry"]["message"], "last-docker");
    assert_eq!(records[3]["entry"]["stream"], "stderr");
    assert_eq!(records[4]["reason"], "exit:9");
    assert_eq!(
        calls(&f),
        "compose -p shop logs -f --tail 0 --timestamps --no-color api\n"
    );
}
