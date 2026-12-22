//! Interoperate with v1 journals without ever starting a second client.
mod common;
use common::Fixture;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Output},
};
const ID: &str = "cmd_abcdefghijklmnopqrstuvwxyz";
const GENERATION: &str = "a1b2c3d4";
fn cursor(n: usize) -> String {
    format!("{ID}:{GENERATION}:{n}")
}
fn put(path: &Path, data: impl AsRef<[u8]>) {
    fs::write(path, data).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}
fn now() -> String {
    let t = time::OffsetDateTime::now_utc();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second()
    )
}
struct CommandLog {
    f: Fixture,
    dir: PathBuf,
    meta: Value,
    seq: usize,
}
impl CommandLog {
    fn new() -> Self {
        let f = Fixture::new();
        f.script("hack-cli-compat", "exit 85");
        let dir = f.path.join("home/commands").join(ID);
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .unwrap();
        let meta = json!({"commandId":ID,"generation":GENERATION,"projectId":"sample","projectRoot":f.path,
            "instanceId":"@base","service":"web","backend":"compose","operation":"exec","argv":["echo","hello"],
            "caller":"cli","requestKey":"private-request","fingerprint":"fixture","writerVersion":"5","formatVersion":1,
            "workdir":"/srv","timeoutMs":60000,"stallAfterMs":15000,"retentionMs":60000,
            "capture":"full","liveOutput":"available","stallDetection":"available","redaction":{"values":1},
            "acceptedAt":now()});
        put(&dir.join("meta.json"), meta.to_string());
        let mut log = Self {
            f,
            dir,
            meta,
            seq: 0,
        };
        log.append("accepted", json!({}));
        log
    }
    fn append(&mut self, event: &str, payload: Value) {
        let path = self.dir.join("events.jsonl");
        if !path.exists() {
            put(&path, "")
        }
        self.seq += 1;
        let n = self.seq;
        let entry = json!({"v":1,"id":format!("{ID}.{GENERATION}.{n}"),"seq":n,
            "cursor":cursor(n),"time":now(),"commandId":ID,"service":"web","projectId":"sample","instanceId":"@base",
            "type":format!("command.{event}"),"payload":payload});
        writeln!(
            fs::OpenOptions::new().append(true).open(path).unwrap(),
            "{entry}"
        )
        .unwrap();
    }
    fn ended(&mut self) {
        self.append("ended",json!({"outcome":"failed","exitCode":7,"reason":"test_exit","containerProcess":"not_confirmed"}))
    }
    fn command(&self, verb: &str) -> Command {
        let mut cmd = self.f.cmd();
        cmd.env("HACK_HOME", self.f.path.join("home"))
            .args(["commands", verb, ID]);
        cmd
    }
    fn run(&self, verb: &str, args: &[&str], expected: i32) -> Output {
        let result = self.command(verb).args(args).output().unwrap();
        assert_eq!(result.status.code(), Some(expected));
        for data in [&result.stdout, &result.stderr] {
            let text = String::from_utf8_lossy(data);
            assert!(!text.contains("private-request") && !text.contains("no-display"));
        }
        result
    }
    fn data(&self, verb: &str, expected: i32) -> Value {
        serde_json::from_slice(&self.run(verb, &["--json"], expected).stdout).unwrap()
    }
    fn read(&self, args: &[&str]) -> Vec<Value> {
        let result = self.run("read", &[args, &["--json"]].concat(), 0);
        assert!(result.stderr.is_empty());
        String::from_utf8(result.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

#[test]
fn read_pages_commit_at_newlines_stall_and_follow_have_exact_cursors() {
    let mut log = CommandLog::new();
    log.append("started", json!({}));
    let mut text = "a".repeat(10000);
    text.push_str(&"b".repeat(10000));
    text.push_str("no-display");
    put(&log.dir.join("stdout"), &text);
    for start in [0, 10000] {
        log.append(
            "output",
            json!({"stream":"stdout","offset":start,"length":10000}),
        );
    }
    log.append("stalled", json!({"idleMs":2200}));
    log.append("resumed", json!({}));
    log.append(
        "output",
        json!({"stream":"stdout","offset":20000,"length":10,"unsupervised":true}),
    );
    log.ended();
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(log.dir.join("events.jsonl"))
        .unwrap();
    file.write_all(br#"{"v":1,"incomplete":true"#).unwrap();
    let page = log.read(&["--max-bytes", "16384"]);
    assert_eq!(page.len(), 4);
    assert_eq!(page[2]["payload"]["text"], "a".repeat(10000));
    assert_eq!(page[3]["reason"], "budget");
    assert_eq!(page[3]["nextCursor"], cursor(3));
    let next = log.read(&["--after", &cursor(3)]);
    assert_eq!(next[2]["reason"], "stalled");
    assert_eq!(next[2]["state"], "stalled");
    let all = log.read(&["--follow", "--max-bytes", "16384"]);
    assert_eq!(all.len(), 9);
    assert_eq!(all[6]["payload"]["withheld"], "redaction_unavailable");
    assert_eq!(all[8]["reason"], "ended");
    assert_eq!(all[8]["exitCode"], 7);
    assert_eq!(fs::metadata(log.dir.join("stdout")).unwrap().len(), 20000);
    for value in [cursor(99), cursor(2).replace(GENERATION, "11112222")] {
        let gap = log.read(&["--after", &value]);
        assert_eq!(gap[0]["type"], "gap");
        assert_eq!(gap[1]["nextCursor"], cursor(0));
        assert_eq!(gap[1]["state"], "ended");
        assert_eq!(gap[1]["ended"], false);
    }
    let bad = log.run("read", &["--after", "cmd_other:broken:2", "--json"], 1);
    assert_eq!(
        serde_json::from_slice::<Value>(&bad.stdout).unwrap()["error"]["code"],
        "E_USAGE"
    );
    let cancelled = log.data("cancel", 0);
    assert_eq!(cancelled["data"]["alreadyEnded"], true);
    assert_eq!(cancelled["data"]["confirmed"]["supervisorSignalled"], false);
    assert!(!log.dir.join("cancel.json").exists());
    let state = log.data("show", 0);
    assert_eq!(state["data"]["latestCursor"], cursor(8));
    assert_eq!(state["data"]["stalls"], 1);
}

#[test]
fn output_links_uncommitted_ranges_and_foreign_instances_cannot_be_read() {
    let mut log = CommandLog::new();
    let outside = log.f.path.join("outside");
    put(&outside, "no-display");
    symlink(&outside, log.dir.join("stdout")).unwrap();
    put(&log.dir.join("stderr"), [0xff, 0x00]);
    for stream in ["stdout", "stderr"] {
        log.append(
            "output",
            json!({"stream":stream,"offset":0,"length":2,"text":"no-display"}),
        );
    }
    log.ended();
    let events = log.read(&[]);
    assert_eq!(events[1]["payload"]["withheld"], "unavailable");
    assert_eq!(events[2]["payload"]["withheld"], "not_utf8");
    let out = log.run("read", &[], 0);
    assert!(out.stdout.is_empty());
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("failed (exit 7), test_exit")
    );
    for verb in ["read", "show", "cancel"] {
        let denied = log.run(verb, &["--json", "--branch", "other"], 1);
        assert_eq!(
            serde_json::from_slice::<Value>(&denied.stdout).unwrap()["error"]["code"],
            "E_COMMAND_NOT_FOUND"
        );
    }
    fs::rename(log.dir.join("meta.json"), log.dir.join("saved")).unwrap();
    symlink(log.dir.join("saved"), log.dir.join("meta.json")).unwrap();
    assert_eq!(log.data("show", 1)["error"]["code"], "E_PERMISSION");
    assert_eq!(fs::read_to_string(outside).unwrap(), "no-display");
}

#[test]
fn authored_and_conflicting_checkouts_cannot_read_or_prune_a_matching_journal() {
    let mut log = CommandLog::new();
    log.meta["retentionMs"] = json!(0);
    put(&log.dir.join("meta.json"), log.meta.to_string());
    put(&log.dir.join("stdout"), "no-display");
    log.ended();
    let config = log.f.path.join(".hack/hack.config.json");
    let authored = log.f.path.join(".hack/hack.project.json");
    let document = br#"{"schema_version":1,"name":"sample"}"#;
    put(&authored, document);
    let check = |expected: &str| {
        for verb in ["read", "show", "cancel"] {
            assert_eq!(log.data(verb, 1)["error"]["code"], expected, "{verb}");
            assert_eq!(fs::read(log.dir.join("stdout")).unwrap(), b"no-display");
            assert!(!log.dir.join("expired.json").exists());
        }
    };
    check("E_NATIVE_PROJECT_CONFLICT");
    fs::remove_file(&config).unwrap();
    check("E_NATIVE_PROJECT_UNSUPPORTED");
    fs::rename(&authored, &config).unwrap();
    check("E_NATIVE_PROJECT_UNSUPPORTED");
    // Confirm the expired fixture is eligible for pruning in its original
    // legacy checkout. No earlier error was caused by the journal itself.
    put(&config, br#"{"name":"sample"}"#);
    assert_eq!(log.data("show", 1)["error"]["code"], "E_RESULT_EXPIRED");
    assert!(!log.dir.join("stdout").exists());
}

#[test]
fn expiry_erases_payload_and_keeps_request_ownership_until_the_tombstone_ages_out() {
    use sha2::{Digest, Sha256};
    let mut log = CommandLog::new();
    log.meta["retentionMs"] = json!(0);
    put(&log.dir.join("meta.json"), log.meta.to_string());
    put(&log.dir.join("launch.json"), "no-display");
    put(&log.dir.join("stdout"), "no-display");
    let key_dir = log.f.path.join("home/commands/keys");
    fs::DirBuilder::new().mode(0o700).create(&key_dir).unwrap();
    let key = key_dir.join(format!(
        "{:x}.json",
        hack_runtime_core::Hex(Sha256::digest(format!(
            "{}\0private-request",
            log.f.path.display()
        )))
    ));
    put(
        &key,
        json!({"commandId":ID,"fingerprint":"fixture"}).to_string(),
    );
    log.ended();
    for verb in ["read", "show", "cancel"] {
        assert_eq!(log.data(verb, 1)["error"]["code"], "E_RESULT_EXPIRED");
    }
    for name in ["stdout", "events.jsonl", "launch.json"] {
        assert!(!log.dir.join(name).exists())
    }
    let meta: Value =
        serde_json::from_slice(&fs::read(log.dir.join("meta.json")).unwrap()).unwrap();
    assert_eq!(meta["argv"], json!([]));
    assert!(meta["workdir"].is_null());
    let expired = log.dir.join("expired.json");
    let tombstone: Value = serde_json::from_slice(&fs::read(&expired).unwrap()).unwrap();
    assert!(tombstone["holdUntil"].is_string());
    assert!(key.exists());
    put(&expired, r#"{"expiredAt":"2019-01-02T00:00:00Z"}"#);
    put(
        &key,
        r#"{"commandId":"cmd_bcdefghijklmnopqrstuvwxyza","fingerprint":"other"}"#,
    );
    assert_eq!(log.data("show", 1)["error"]["code"], "E_COMMAND_NOT_FOUND");
    assert!(key.exists());
    assert!(!log.dir.exists());
}

fn absent() -> Value {
    // Use a reaped child so the ID is in range on this OS. An arbitrary
    // large number makes macOS ps reject every row of a combined query.
    let mut child = Command::new("/bin/sh")
        .args(["-c", "exit 0"])
        .spawn()
        .unwrap();
    let pid = child.id();
    assert!(child.wait().unwrap().success());
    json!({"pid":pid,"birth":"Mon Jan 1 00:00:00 1990","processGroupId":pid,"sessionId":null,"newSession":false})
}
#[test]
fn recovery_publishes_the_tail_once_and_withholds_unverified_bytes() {
    for redaction in [true, false] {
        let mut log = CommandLog::new();
        if !redaction {
            log.meta["redaction"]["values"] = json!(0);
            put(&log.dir.join("meta.json"), log.meta.to_string());
        }
        log.append("started", json!({}));
        put(
            &log.dir.join("stdout"),
            if redaction { "no-display" } else { "part🙂" },
        );
        put(&log.dir.join("owner.json"), absent().to_string());
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(log.dir.join("events.jsonl"))
            .unwrap();
        file.write_all(br#"{"v":1,"seq":3"#).unwrap();
        drop(file);
        // Legacy journals do not have a pre-created lock. Start competing
        // readers at the same barrier so they contend at first recovery.
        assert!(!log.dir.join("lock").exists());
        let start = std::sync::Barrier::new(4);
        std::thread::scope(|s| {
            let readers = (0..4)
                .map(|n| {
                    let log = &log;
                    let start = &start;
                    s.spawn(move || {
                        start.wait();
                        if n % 2 == 0 {
                            log.read(&["--follow", "--wait-ms", "1000"])
                        } else {
                            log.read(&[])
                        }
                    })
                })
                .collect::<Vec<_>>();
            for reader in readers {
                let rows = reader.join().unwrap();
                assert_eq!(rows.len(), 5);
                if redaction {
                    assert_eq!(rows[2]["type"], "command.output_truncated");
                    assert_eq!(rows[2]["payload"]["reason"], "redaction_unavailable");
                    assert_eq!(fs::metadata(log.dir.join("stdout")).unwrap().len(), 0);
                } else {
                    assert_eq!(rows[2]["payload"]["unsupervised"], true);
                    assert_eq!(rows[2]["payload"]["text"], "part🙂");
                }
                assert_eq!(rows[3]["type"], "command.ended");
                assert_eq!(rows[3]["payload"]["outcome"], "unknown");
                assert_eq!(rows[4]["nextCursor"], cursor(4));
            }
        });
        assert_eq!(log.data("cancel", 0)["data"]["alreadyEnded"], true);
        assert_eq!(
            fs::read_to_string(log.dir.join("events.jsonl"))
                .unwrap()
                .lines()
                .count(),
            4
        );
    }
}

#[test]
fn cancel_respects_a_terminal_record_without_its_final_newline_and_a_spawn_in_progress() {
    let mut log = CommandLog::new();
    log.ended();
    let file = fs::OpenOptions::new()
        .write(true)
        .open(log.dir.join("events.jsonl"))
        .unwrap();
    file.set_len(file.metadata().unwrap().len() - 1).unwrap();
    assert_eq!(log.data("cancel", 0)["data"]["outcome"], "failed");
    assert_eq!(log.read(&[])[2]["nextCursor"], cursor(2));

    drop(file);
    drop(log);
    let log = CommandLog::new();
    put(&log.dir.join("spawning.json"), "{}");
    let data = &log.data("cancel", 0)["data"];
    assert_eq!(data["outcome"], "unconfirmed");
    assert_eq!(data["confirmed"]["childExited"], false);
    assert!(log.dir.join("cancel.json").is_file());
    assert_eq!(log.read(&[])[1]["ended"], false);
    put(&log.dir.join("child.json"), absent().to_string());
    assert_eq!(log.data("cancel", 0)["data"]["outcome"], "cancelled");
    assert_eq!(log.data("cancel", 0)["data"]["alreadyEnded"], true);
}
struct Owned(std::process::Child);
impl Drop for Owned {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
impl Owned {
    fn launch(log: &CommandLog, script: &str) -> Self {
        use std::os::unix::process::CommandExt;
        Self(
            Command::new("/bin/sh")
                .arg("-c")
                .arg(script)
                .current_dir(&log.dir)
                .process_group(0)
                .spawn()
                .unwrap(),
        )
    }
    fn row(&self) -> Value {
        let pid = self.0.id();
        let result = Command::new("/bin/ps")
            .args(["-p", &pid.to_string(), "-o", "lstart="])
            .env("TZ", "UTC0")
            .env("LC_ALL", "C")
            .output()
            .unwrap();
        assert!(result.status.success());
        let birth = String::from_utf8(result.stdout)
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        json!({"pid":pid,"birth":birth,"processGroupId":pid,"sessionId":null,"newSession":false})
    }
}

#[test]
fn cancellation_rejects_pid_reuse_but_stops_a_verified_orphan_group() {
    for stale in [true, false] {
        let mut log = CommandLog::new();
        log.append("started", json!({}));
        log.meta["redaction"]["values"] = json!(0);
        put(&log.dir.join("meta.json"), log.meta.to_string());
        put(&log.dir.join("owner.json"), absent().to_string());
        let mut child = Owned::launch(&log, "exec /bin/sleep 12");
        let mut row = child.row();
        if stale {
            row["birth"] = json!("Mon Jan 1 00:00:00 1990")
        }
        put(&log.dir.join("child.json"), row.to_string());
        let result = if stale {
            let value = log.data("cancel", 0);
            assert_eq!(value["data"]["refused"], json!(["child"]));
            assert!(child.0.try_wait().unwrap().is_none());
            value
        } else {
            std::thread::scope(|s| {
                let waiter = s.spawn(|| child.0.wait().unwrap());
                let value = log.data("cancel", 0);
                use std::os::unix::process::ExitStatusExt;
                assert_eq!(waiter.join().unwrap().signal(), Some(libc::SIGTERM));
                value
            })
        };
        assert_eq!(result["data"]["confirmed"]["childGroupSignalled"], !stale);
        assert_eq!(result["data"]["outcome"], "cancelled");
    }
}

#[test]
fn a_different_supervisor_cannot_inherit_a_pending_force_stop() {
    let log = CommandLog::new();
    let mut other = Owned::launch(&log, "exec /bin/sleep 15");
    put(&log.dir.join("replacement"), other.row().to_string());
    let _owner = {
        let owner = Owned::launch(
            &log,
            r#"trap 'mv replacement owner.json; exit 0' TERM; : > ready; for i in 1 2 3 4 5 6 7 8; do /bin/sleep 1; done"#,
        );
        put(&log.dir.join("owner.json"), owner.row().to_string());
        owner
    };
    for _ in 0..100 {
        if log.dir.join("ready").exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(log.dir.join("ready").exists());
    let result = log.data("cancel", 0);
    assert_eq!(result["data"]["confirmed"]["supervisorSignalled"], true);
    assert_eq!(result["data"]["outcome"], "unconfirmed");
    assert!(!log.dir.join("replacement").exists());
    assert!(other.0.try_wait().unwrap().is_none());
}

#[test]
fn a_redirected_recovery_lock_cannot_publish_a_tail_or_overwrite_its_target() {
    let mut log = CommandLog::new();
    log.append("started", json!({}));
    put(&log.dir.join("owner.json"), absent().to_string());
    let target = log.f.path.join("other");
    put(&target, "intact");
    std::os::unix::fs::symlink(&target, log.dir.join("lock")).unwrap();
    let before = fs::read(log.dir.join("events.jsonl")).unwrap();
    let res = log.command("read").arg("--json").output().unwrap();
    assert!(!res.status.success());
    assert_ne!(res.status.code(), Some(85));
    assert_eq!(fs::read(log.dir.join("events.jsonl")).unwrap(), before);
    assert_eq!(fs::read_to_string(target).unwrap(), "intact");
    assert!(log.dir.join("lock").is_symlink());
}
