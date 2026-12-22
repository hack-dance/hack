//! Exercise the real frontend and the two lifecycle controllers under an
//! isolated home. Only the VM backend and its service inventory are scripted.
use super::*;
use crate::saved::direct::HostProcesses;
use std::{
    net::{Ipv4Addr, TcpListener},
    process::Command,
    time::{Duration, Instant},
};

const CHILD: &str = "HACK_TEST_GRAPH_PROCESS_CHILD";

#[test]
fn singleton_receipt_prevents_a_second_start_and_lost_listeners_block_restart() {
    exercise("adoption");
}

#[test]
#[ignore = "requires the installed lifecycle supervisor and CLI"]
fn installed_supervisor_process() {
    exercise("supervisor");
}

#[test]
#[ignore = "requires the installed CLI and tmux"]
fn installed_tmux_process() {
    exercise("mux");
}

// Keep the writable descriptor out of the multi-threaded test process.
// A concurrent fork can inherit it until exec, causing ETXTBSY on Linux.
fn copy_binary(source: &std::path::Path, target: &std::path::Path) {
    let status = Command::new("/bin/cp")
        .env_clear()
        .arg(source)
        .arg(target)
        .status()
        .unwrap();
    assert!(status.success());
}

fn exercise(mode: &str) {
    if std::env::var_os(CHILD).is_some() {
        run(mode);
        return;
    }
    // A long macOS TMPDIR can exceed sockaddr_un.sun_path before tmux
    // even sees the controller. Keep the socket inside a private fixture.
    let (_root, p, h) = if mode == "mux" && cfg!(target_os = "macos") {
        crate::saved::direct::tests::fixture_under(std::path::Path::new("/tmp"))
    } else {
        fixture()
    };
    let base = h.parent().unwrap();
    let exe = base.join("test-cli");
    let current = std::env::current_exe().unwrap();
    if fs::hard_link(&current, &exe).is_err() {
        copy_binary(&current, &exe);
    }
    let mux = base.join("tmux");
    if mode == "adoption" {
        fs::write(&mux,"#!/bin/sh\ntest \"$2\" = list-sessions || exit 9\necho 'no server running on test' >&2\nexit 1\n").unwrap();
    } else {
        let dist = std::path::PathBuf::from(
            std::env::var_os("HACK_TEST_CLI_ARCHIVE").expect("installed CLI"),
        );
        if mode == "supervisor" {
            let helper = "hack-lifecycle-supervisor";
            copy_binary(&dist.join(helper), &base.join(helper));
        } else {
            copy_binary(&dist.join("hack"), &base.join("hack"));
            // Test binaries cannot serve as pane workers. Substitute the
            // real CLI only for the executable, and isolate the tmux server.
            fs::write(&mux,r#"#!/bin/sh
set -eu
bin=/usr/bin/tmux
if test "$(uname -s)" = Darwin; then bin=/opt/homebrew/bin/tmux;fi
if test "$2" = source-file;then
  awk -v name="$HOME/test-cli" -v cli="$HOME/hack" '{ i=index($0,name); if (i) $0=substr($0,1,i-1) cli substr($0,i+length(name)); print }' | "$bin" -f /dev/null -S "$HOME/t.sock" "$@"
else
  exec "$bin" -f /dev/null -S "$HOME/t.sock" "$@"
fi
"#).unwrap();
        }
    }
    if mux.exists() {
        fs::set_permissions(&mux, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut command = Command::new(&exe);
    command
        .env_clear()
        .current_dir(&p.root)
        .env("HOME", base)
        .env("PATH", format!("{}:/usr/bin:/bin", base.display()))
        .env(
            "HACK_LIFECYCLE_RUNNER",
            if mode == "supervisor" {
                "supervisor"
            } else {
                "mux"
            },
        )
        .env("HACK_ENV_SECRET_KEY", "fixture-only")
        .env(CHILD, "1")
        .args([
            "--exact",
            "--include-ignored",
            std::thread::current().name().unwrap(),
        ]);
    let output = command.output().unwrap();
    if mode == "mux" && base.join("t.sock").exists() {
        let status = Command::new(&mux)
            .env_clear()
            .env("HOME", base)
            .env("PATH", "/usr/bin:/bin")
            .args(["-u", "kill-server"])
            .output()
            .unwrap();
        assert!(
            !status.status.success(),
            "process retained a tmux session: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
    assert!(
        output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

fn configure(p: &Project, mode: &str, port: u16) {
    let mut processes = json!({"outside":{"command":{"shell":"echo duplicate >> ../events; exit 97"},"singleton":{"ports":[port],"on_conflict":"adopt"}}});
    if mode != "adoption" {
        processes["watch"] = json!({
            "env_target":{"kind":"workload","name":"web"},
            "environment":{"COPY":{"env_ref":"APP_ONLY"},"APP_ONLY":{"unset":true},
              "API":{"endpoint":{"kind":"host_binding","name":"api"}},
              "CONSOLE":{"endpoint":{"kind":"host_binding","name":"console"}}},
            "command":{"exec":["/bin/sh","-ec",r#"test "$1" = "one argument" && test -z "${HACK_ENV_SECRET_KEY:-}" && test "$COPY" = service && test -z "${APP_ONLY:-}" && test "$FLAG" = host && test -z "${OTHER_ONLY:-}" || exit 99
test "$API" = http://127.0.0.1:4312
test "$CONSOLE" = https://console.example:443
trap 'echo terminated >> ../events; exit 0' HUP INT TERM
echo worker >> ../events
i=0
while test "$i" -lt 60; do i=$((i+1)); sleep 1; done"#,"watch","one argument"]},
        });
    }
    let mut doc = json!({"schema_version":1,"name":"shop",
        "services":{"web":{"image":"busybox:1.37"},"other":{"image":"busybox:1.37"}},
        "host":{"processes":processes}});
    if mode != "adoption" {
        doc["host_bindings"] = json!({"api":{"kind":"host","protocol":"http","port":4312},
             "console":{"kind":"external","protocol":"https","hostname":"console.example","port":443}});
    }
    fs::remove_file(p.dir.join("docker-compose.yml")).unwrap();
    fs::write(p.dir.join("hack.project.json"), doc.to_string()).unwrap();
    fs::write(p.dir.join("hack.env.qa.yaml"),"version: 1\nenvironment: qa\nsecretsprovider: project_key\nvalues:\n global: {FLAG: global}\n host: {FLAG: host}\n web: {FLAG: shadowed, APP_ONLY: service}\n other: {OTHER_ONLY: private}\n").unwrap();
}
fn run(mode: &str) {
    let (_base, p, h) = fixture();
    let external = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = external.local_addr().unwrap().port();
    configure(&p, mode, port);
    let events = h.parent().unwrap().join("events");
    let candidate = Candidate::discover_installed(&h).unwrap();
    let signal = AtomicUsize::new(0);
    let path = respond(
        &h,
        r#"
cd "$2"
cat > "request-$5"
case "$5" in
check) echo check >> ../events; echo '{"eligible":true}' ;;
enroll) echo enroll >> ../events; echo '{"enrolled":true}' ;;
up|restart) echo "$5" >> ../events; cat boot ;;
ps) cat boot ;;
down) echo stop >> ../events; echo '{"phase":"idle","boot":null,"plan":null,"running":false,"ready":false,"services":[],"completed":[],"containers":[],"forwards":[],"routes":[],"graceful":true}' ;;
*) exit 92 ;;
esac"#,
    );
    let branch = Some("topic-a");
    let client = Client {
        project: &p,
        home: &h,
        branch,
        binary: &path,
        pin: RuntimeFile::executable(&path, true).unwrap().0,
        signal: &signal,
        validate: &|| Some(()),
        authority: &|| Some(()),
    };
    let launch = Launch {
        candidate: &candidate,
        options: review::Options {
            branch,
            overlay: Some(Some("qa".into())),
            ..review::tests::options(&p, h.parent().unwrap())
        },
        timeout_ms: 300_000,
        shared_source: true,
        tag_mode: None,
    };
    let mut store = Store::open(&p, &h, branch, true).unwrap();
    let mut lock = store.acquire_for(&signal).unwrap();
    let path = p.dir.join("hack.project.json");
    let bytes = fs::read(&path).unwrap();
    let mut doc: Value = serde_json::from_slice(&bytes).unwrap();
    let endpoint = json!({"endpoint":{"kind":"host_binding","name":"api"}});
    doc["host"]["processes"]["outside"]["environment"] = json!({"URL":endpoint});
    doc["host_bindings"]["api"] = json!({"kind":"host","protocol":"tcp","port":4312});
    fs::write(&path, doc.to_string()).unwrap();
    assert!(launch.review(&client).is_none());
    doc["host_bindings"]["api"]["protocol"] = json!("http");
    doc["services"]["web"]["environment"] = json!({"URL":endpoint});
    fs::write(&path, doc.to_string()).unwrap();
    assert!(launch.review(&client).is_none());
    doc["services"]["web"]
        .as_object_mut()
        .unwrap()
        .remove("environment");
    // The process-only runtime predates static bindings. Exercise its
    // launch and freshness checks without requiring the later protocol.
    if mode == "adoption" {
        doc = serde_json::from_slice(&bytes).unwrap();
    }
    fs::write(&path, doc.to_string()).unwrap();
    let stale = launch.review(&client).expect("review before editing");
    if mode == "adoption" {
        doc["host"]["processes"]["outside"]["command"]["shell"] = json!("exit 96");
    } else {
        doc["host_bindings"]["api"]["port"] = json!(4313);
    }
    fs::write(&path, doc.to_string()).unwrap();
    assert!(
        Start {
            launch: &launch,
            client: &client,
            review: &stale,
            lock: &lock
        }
        .current(&store)
        .is_none()
    );
    assert!(!events.exists());
    fs::write(&path, &bytes).unwrap();
    let review = launch.review(&client).expect("review processes");
    let end = Instant::now() + Duration::from_secs(45);
    let hooks = authored::start_hooks(&client, &review, end).expect("preflight processes");
    let start = Start {
        launch: &launch,
        client: &client,
        review: &review,
        lock: &lock,
    };
    let Some(Admission::Fresh(run)) = start.bind(&mut store, false) else {
        panic!("fresh start")
    };
    assert!(run.host_processes == Some(HostProcesses::Pending));
    assert!(start.start(&store, &run, false).is_none());
    assert!(!h.join("request-up").exists());
    let mut ready = view();
    ready["plan"] = json!(review.id);
    ready["services"] = json!(["web", "other"]);
    ready["completed"] = json!([]);
    ready["containers"][1]["id"] = json!("other");
    ready["containers"][1]["state"] = json!("running");
    fs::write(h.join("boot"), ready.to_string()).unwrap();
    let exe = std::env::current_exe().unwrap();
    let started = owner::launch(&exe, &start, &mut store, &run, hooks);
    let monitor = match started {
        Some(Ok((_, Some(owner)))) => owner,
        Some(Err(crate::compose::HookFailure::Process)) => panic!("controller launch failed"),
        Some(Err(_)) => panic!("owner launch failed"),
        _ => panic!("guest launch failed"),
    };
    let input: Value = serde_json::from_slice(&fs::read(h.join("request-up")).unwrap()).unwrap();
    let body = &input["authored"];
    assert!(body.get("finite_hooks").is_none());
    for marker in ["console.example", "127.0.0.1:4312"] {
        assert!(!body.to_string().contains(marker));
    }
    assert!(body["environment"].get("host").is_none());
    assert!(
        body["host_processes"]["semantic_hash"]
            .as_str()
            .is_some_and(|s| s.len() == 64)
    );
    let running = store.run().unwrap().clone();
    assert!(matches!(
        &running.host_processes,
        Some(HostProcesses::Ready { .. })
    ));
    let stop = authored::stop_hooks(&client, &running, None).expect("recover stop");
    let batch = stop.shutdown_batch(&signal).unwrap().unwrap();
    let worker = authored::stop_hooks(&client, &running, Some(&batch)).expect("private handoff");
    assert_eq!(
        stop.receipt(&signal).unwrap(),
        worker.receipt(&signal).unwrap()
    );
    let mut changed = running.clone();
    changed.host_processes = Some(HostProcesses::Ready {
        receipt: "0".repeat(64),
    });
    assert!(authored::stop_hooks(&client, &changed, None).is_none());
    if mode != "adoption" {
        let row = fs::read_to_string(p.dir.join(".internal/lifecycle/state.json")).unwrap();
        for text in [
            "one argument",
            "APP_ONLY",
            "fixture-only",
            "COPY",
            "OTHER_ONLY",
            "console.example",
            "127.0.0.1:4312",
        ] {
            assert!(!row.contains(text))
        }
        assert!(row.contains("native-authored-"));
        assert!(crate::compose::NativeHooks::retired_processes(&p, branch, &running).is_none());
        assert!(
            crate::compose::NativeHooks::retired_processes(&p, Some("other-branch"), &running)
                .is_some()
        );
        assert!(authored::start_hooks(&client, &review, end).is_none());
    }
    assert!(matches!(
        start.bind(&mut store, true),
        Some(Admission::Resume(_))
    ));
    start
        .start(&store, &running, true)
        .expect("in-place restart");
    drop(external);
    assert!(start.start(&store, &running, true).is_none());
    assert!(worker.receipt(&signal).is_none());
    assert!(
        start
            .bind_after(&mut store, true, || panic!(
                "stale process must precede intent"
            ))
            .is_none()
    );
    lock.release().unwrap();
    signal.store(libc::SIGINT as usize, Ordering::Release);
    owner::serve(&client, &mut store, monitor).expect("cancel and retire only this attempt");
    signal.store(0, Ordering::Release);
    assert!(store.run().unwrap().direct.phase == Phase::Idle);
    let retry =
        crate::compose::NativeHooks::recover_processes(&p, branch, "shop", store.run().unwrap())
            .unwrap();
    assert!(state::down(&client, &mut store, &retry).unwrap().is_ok());
    let journal = p.dir.join(".internal/lifecycle/state.json");
    assert!(
        crate::compose::NativeHooks::retired_processes(&p, branch, store.run().unwrap()).is_some()
    );
    let lines = fs::read_to_string(&events).unwrap();
    let count = |word: &str| lines.lines().filter(|s| *s == word).count();
    for verb in ["check", "enroll", "up", "restart", "stop"] {
        assert_eq!(count(verb), 1, "{verb}");
    }
    assert_eq!(count("duplicate"), 0);
    if mode != "adoption" {
        assert_eq!(count("worker"), 1);
        assert_eq!(count("terminated"), 1);
        let row = fs::read_to_string(p.dir.join(".internal/lifecycle/state.json")).unwrap();
        assert!(!row.contains("native-authored-"));
    }
    // Removing declarations cannot turn a missing cleanup record into
    // positive stop evidence. Admission must fail before publishing intent.
    let file = p.dir.join("hack.project.json");
    let mut without: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    without.as_object_mut().unwrap().remove("host");
    without.as_object_mut().unwrap().remove("host_bindings");
    fs::write(file, without.to_string()).unwrap();
    let review = launch.review(&client).unwrap();
    let mut lock = store.acquire_for(&signal).unwrap();
    let again = Start {
        launch: &launch,
        client: &client,
        review: &review,
        lock: &lock,
    };
    again.current(&store).expect("confirmed prior retirement");
    fs::rename(&journal, journal.with_extension("moved")).unwrap();
    assert!(
        again
            .bind_after(&mut store, true, || panic!(
                "missing cleanup must precede intent"
            ))
            .is_none()
    );
    assert!(
        crate::compose::NativeHooks::recover_processes(&p, branch, "shop", store.run().unwrap())
            .is_none()
    );
    lock.release().unwrap();
}
