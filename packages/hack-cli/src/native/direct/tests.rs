use super::*;
mod build;
mod directories;
#[cfg(direct_authored)]
mod graph;
use crate::{
    cli::CLI,
    saved::direct::{
        Binding,
        tests::{fixture, sample},
    },
};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, sync::atomic::Ordering};

const BOOT: &str = "30000000-0000-4000-8000-000000000001";

#[test]
fn direct_runtime_pin_requires_the_original_executable_and_separate_receipts_check_bytes() {
    use std::os::unix::fs::symlink;
    let (_base, _, home) = fixture();
    let binary = home.join("runtime");
    let executable = || RuntimeFile::pin_executable(&binary, true);
    let mode = |bits| fs::set_permissions(&binary, fs::Permissions::from_mode(bits)).unwrap();
    fs::write(&binary, b"").unwrap();
    mode(0o700);
    assert!(executable().is_none());
    fs::write(&binary, b"original").unwrap();
    for bits in [0o600, 0o720, 0o702] {
        mode(bits);
        assert!(executable().is_none());
    }
    mode(0o700);
    let alias = home.join("alias");
    symlink(&binary, &alias).unwrap();
    assert!(RuntimeFile::pin_executable(&alias, true).is_none());
    let other = home.join("other");
    fs::hard_link(&binary, &other).unwrap();
    assert!(executable().is_none());
    let (receipt, digest) = RuntimeFile::executable(&binary, false).unwrap();
    receipt.check_digest(&binary, &digest).unwrap();
    fs::remove_file(&other).unwrap();
    let selected = executable().unwrap();
    selected.check(&binary).unwrap();
    fs::rename(&binary, &other).unwrap();
    fs::write(&binary, b"original").unwrap();
    mode(0o700);
    assert!(selected.check(&binary).is_none());
    fs::write(&binary, b"replaced").unwrap();
    assert!(
        executable()
            .unwrap()
            .check_digest(&binary, &digest)
            .is_none()
    );
}

fn running(store: &mut Store) -> Run {
    let mut run = sample(store);
    for phase in [Phase::Reserving, Phase::Idle, Phase::Starting] {
        if phase == Phase::Starting {
            run.run = "4".repeat(32);
        }
        run.direct.phase = phase;
        store.save(run.clone()).unwrap();
    }
    run.direct = Binding {
        phase: Phase::Running,
        boot: Some(BOOT.into()),
    };
    store.save(run.clone()).unwrap();
    run
}
fn view() -> Value {
    json!({"phase":"running","boot":BOOT,"plan":"3".repeat(64),"running":true,"ready":true,
        "services":["web","migrate"],"completed":["migrate"],
        "containers":[
            {"id":"web","pid":11,"state":"running","exit_code":0,"memory_current_bytes":10},
            {"id":"migrate","pid":12,"state":"exited","exit_code":0,"memory_current_bytes":0}
        ],
        "forwards":[
            {"service_id":"web","guest_port":80,"host_port":18080,"published":true},
            {"service_id":"web","guest_port":81,"host_port":18081,"published":false}
        ],
        "routes":[{"service":"web","hostname":"web.hack.test","port":18081,"target":81}]
    })
}

#[test]
fn only_a_matching_boot_plan_and_complete_service_graph_can_report_ready() {
    let (_base, p, h) = fixture();
    let mut store = Store::open(&p, &h, None, true).unwrap();
    let run = running(&mut store);
    let check = |v| {
        let status: status::Status = serde_json::from_value(v).ok()?;
        status.check(&run)?;
        Some(status)
    };
    let status = check(view()).unwrap();
    assert!(status.ready());
    let report = serde_json::to_value(status.report(&run).unwrap()).unwrap();
    assert_eq!(report["status"], "observed");
    assert_eq!(report["items"][1]["readiness"], "completed");
    assert_eq!(
        report["ports"],
        json!([{"service":"web","port":18080,"target":80,"state":"observed"}])
    );
    for (ptr, value) in [
        ("/boot", json!("40000000-0000-4000-8000-000000000001")),
        ("/boot", Value::Null),
        ("/plan", json!("a".repeat(64))),
        ("/containers/0/id", json!("unknown")),
        ("/containers/0/id", json!("migrate")),
        ("/services/1", json!("web")),
        ("/forwards/0/host_port", json!(0)),
        ("/routes/0/target", json!(82)),
        ("/completed/0", json!("unknown")),
    ] {
        let mut v = view();
        *v.pointer_mut(ptr).unwrap() = value;
        assert!(check(v).is_none(), "{ptr}");
    }
    for (ptr, value) in [
        ("/containers/1/exit_code", json!(1)),
        ("/containers/0/state", json!("exited")),
        ("/containers", json!([])),
    ] {
        let mut v = view();
        *v.pointer_mut(ptr).unwrap() = value;
        let status = check(v).unwrap();
        assert!(!status.ready());
        assert_eq!(
            serde_json::to_value(status.report(&run).unwrap()).unwrap()["status"],
            "runtime_degraded"
        );
    }
}

// Keep the writable descriptor out of the multi-threaded test process.
// A concurrent fork can inherit it until exec, causing ETXTBSY on Linux.
fn copy_binary(source: &std::path::Path, target: &std::path::Path) {
    let status = std::process::Command::new("/bin/cp")
        .env_clear()
        .arg(source)
        .arg(target)
        .status()
        .unwrap();
    assert!(status.success());
}

fn respond(root: &Path, script: &str) -> std::path::PathBuf {
    let path = root.join("fake-runtime");
    let source = root.join("fake-runtime.source");
    fs::write(&source, format!("#!/bin/sh\nset -eu\n{script}\n")).unwrap();
    copy_binary(&source, &path);
    fs::remove_file(source).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    path
}

#[test]
fn an_unconfirmed_service_start_suggests_a_cause_only_after_a_confirmed_stop() {
    const CODE: &str = r#"{"code":"direct_service_unconfirmed","message":"private text"}"#;
    // What `up` prints for this action, runtime error and later saved phase.
    let message = |action: &str, reply: &str, phase: Phase| {
        let (_base, p, h) = fixture();
        let mut store = Store::open(&p, &h, None, true).unwrap();
        let mut run = running(&mut store);
        if action == "up" {
            run.direct.phase = Phase::Idle;
            run.direct.boot = None;
            store.save(run.clone()).unwrap();
            run.run = "5".repeat(32);
            run.direct.phase = Phase::Starting;
            store.save(run.clone()).unwrap();
        }
        fs::write(p.root.join("reply"), reply).unwrap();
        let path = respond(&p.root, "cat > request\ncat reply >&2\nexit 2");
        let signal = AtomicUsize::new(0);
        let client = Client {
            project: &p,
            branch: None,
            home: &h,
            binary: &path,
            pin: RuntimeFile::executable(&path, true).unwrap().0,
            signal: &signal,
            validate: &|| Some(()),
            authority: &|| Some(()),
        };
        let call = Call {
            action,
            details: Details::default(),
            flags: &[],
            timeout_ms: 60_000,
            held: None,
        };
        let sent: Option<Value> = client.send(&store, &run, call, || Some(()));
        assert!(sent.is_none(), "{action} unexpectedly succeeded");
        assert!(
            p.root.join("request").exists(),
            "{action} did not reach the runtime"
        );
        if run.direct.phase != phase {
            run.direct.phase = phase;
            run.direct.boot = None;
            store.save(run).unwrap();
        }
        refusal(Some(&store), false)
    };
    let text = message("up", CODE, Phase::Idle);
    assert_eq!(text, UNCONFIRMED);
    for part in [
        "cannot tell why",
        "One possible cause",
        "image's default directory",
        "working_dir in Compose",
        "working_directory in the native project file",
        "missing working directory",
        "hack up again",
        "user",
    ] {
        assert!(text.contains(part));
    }
    assert!(!text.contains("private") && !text.contains('/'));
    // The stop was not confirmed.
    assert_eq!(message("up", CODE, Phase::Starting), REFUSED);
    // An in-place restart has its own recovery, whatever is saved later.
    assert_eq!(message("restart", CODE, Phase::Running), REFUSED);
    assert_eq!(message("restart", CODE, Phase::Idle), REFUSED);
    for other in [
        r#"{"code":"direct_project_changed","message":""}"#,
        r#"{"code":"direct_stack_failed","message":"direct_service_unconfirmed"}"#,
        r#"{"code":"direct_guest_capabilities","message":""}"#,
        "direct_service_unconfirmed",
        "",
    ] {
        assert_eq!(message("up", other, Phase::Idle), REFUSED, "{other}");
    }
}

#[test]
fn snapshot_keeps_streams_and_rechecks_process_identity_before_output() {
    let (_base, p, h) = fixture();
    let mut store = Store::open(&p, &h, Some("topic-a"), true).unwrap();
    let run = running(&mut store);
    let root = &p.root;
    let path = respond(
        root,
        r#"
test "$#" = 6 && test "$1" = --candidate-root && test "$3" = direct-vmm && test "$4" = project && test "$6" = --json || exit 12
printf '%s\n' "$5" >> calls
cat > "request-$5"
case "$5" in
 ps) if test -e read; then cat after; else cat before; fi ;;
 logs) touch read; cat logs ;;
 *) exit 5 ;;
esac"#,
    );
    let signal = AtomicUsize::new(0);
    let client = Client {
        project: &p,
        branch: Some("topic-a"),
        home: &h,
        binary: &path,
        pin: RuntimeFile::executable(&path, true).unwrap().0,
        signal: &signal,
        validate: &|| Some(()),
        authority: &|| Some(()),
    };
    let before = view();
    fs::write(root.join("before"), before.to_string()).unwrap();
    fs::write(root.join("after"), before.to_string()).unwrap();
    let mut logs = json!({"services":[{"service":"web","stdout":"alpha\n","stderr":"beta","stdout_truncated":false,"stderr_truncated":true,"stdout_dropped_bytes":0,"stderr_dropped_bytes":3}]});
    fs::write(root.join("logs"), logs.to_string()).unwrap();
    let cmd = CLI
        .parse(
            &[
                "logs",
                "--branch",
                "topic-a",
                "web",
                "--no-follow",
                "--tail",
                "25",
            ]
            .map(Into::into),
        )
        .unwrap();
    let op = Operation::select(&cmd).unwrap();
    let Reply::Logs(snapshot) = op.execute(&client, &store, &run).unwrap() else {
        panic!()
    };
    let mut out = vec![];
    let mut err = vec![];
    snapshot.render(false, &mut out, &mut err).unwrap();
    assert_eq!(out, b"alpha\n");
    assert_eq!(
        err,
        b"Native logs: web (truncated; older lines omitted)\nbeta"
    );
    out.clear();
    err.clear();
    snapshot.render(true, &mut out, &mut err).unwrap();
    assert!(err.is_empty());
    let parsed: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(parsed["bytesDropped"], 3);
    assert_eq!(parsed["lines"][1], json!({"stream":"stderr","text":"beta"}));
    let payload: Value =
        serde_json::from_slice(&fs::read(root.join("request-logs")).unwrap()).unwrap();
    assert_eq!(
        payload,
        json!({"scope":{"project":root,"branch":"topic-a","owner":run.owner,"namespace":run.namespace,"run":run.run},
        "boot":BOOT,"timeout_ms":30000,"service":"web","tail":25})
    );
    let mut after = before.clone();
    after["containers"][0]["pid"] = json!(34);
    fs::write(root.join("after"), after.to_string()).unwrap();
    fs::remove_file(root.join("read")).unwrap();
    assert!(op.execute(&client, &store, &run).is_none());
    fs::remove_file(root.join("read")).unwrap();
    logs["services"][0]["service"] = json!("migrate");
    fs::write(root.join("logs"), logs.to_string()).unwrap();
    assert!(op.execute(&client, &store, &run).is_none());
    signal.store(libc::SIGINT as usize, Ordering::Relaxed);
    assert!(op.execute(&client, &store, &run).is_none());
    assert_eq!(
        fs::read_to_string(root.join("calls")).unwrap(),
        "ps\nlogs\nps\nps\nlogs\nps\nps\nlogs\n"
    );
}
#[test]
fn exec_delivers_only_the_selected_values_and_never_retries_an_uncertain_exit() {
    let (_base, p, h) = fixture();
    fs::write(
        p.dir.join("docker-compose.yml"),
        r#"services:
  web:
    image: example/web
    environment:
      MODE: authored
      MESSAGE: "hello ${SHARED}"
      LOCAL_FALLBACK: "${CLI_DIRECT_TEST_UNSET_948123:-demo}"
  db:
    image: example/db
"#,
    )
    .unwrap();
    let file = p.dir.join("hack.env.default.yaml");
    let base = "version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  global:\n    SHARED: fleet\n  web:\n    MODE: selected\n  host:\n    HOST_ONLY: other\n  db:\n    DB_ONLY: sibling\n";
    fs::write(&file, base).unwrap();
    let mut store = Store::open(&p, &h, None, true).unwrap();
    let run = running(&mut store);
    let cmd = CLI
        .parse(
            &[
                "exec",
                "--no-interactive",
                "--workdir",
                "/srv",
                "web",
                "--",
                "demo",
                "two words",
            ]
            .map(Into::into),
        )
        .unwrap();
    let op = exec::Command::parse(&cmd).unwrap();
    let signal = AtomicUsize::new(0);
    let home = h.parent().unwrap().join("settings");
    fs::DirBuilder::new().create(&home).unwrap();
    let absent = CLI
        .parse(&["exec", "missing", "--", "true"].map(Into::into))
        .unwrap();
    let missing = exec::Command::parse(&absent).unwrap();
    assert!(
        missing
            .prepare(&p, &home, &run, &signal)
            .is_err_and(|err| err.contains("selection changed"))
    );
    let initial = op.prepare(&p, &home, &run, &signal).unwrap();
    assert!(initial.selected(&run));
    assert!(initial.services.contains("web"));
    assert_eq!(initial.compose().unwrap().environment.len(), 1);
    let doc = std::str::from_utf8(&initial.compose().unwrap().normalized).unwrap();
    assert!(!doc.contains("fleet") && !doc.contains("selected"));
    let path = respond(
        &p.root,
        r#"
test "$#" = 6 && test "$5" = exec || exit 2
test -z "${MODE-}" && test -z "${SHARED-}" || exit 3
printf 'x' >> calls
cat > request
cat reply
"#,
    );
    let client = Client {
        project: &p,
        branch: None,
        home: &h,
        binary: &path,
        pin: RuntimeFile::executable(&path, true).unwrap().0,
        signal: &signal,
        validate: &|| Some(()),
        authority: &|| Some(()),
    };
    let reply = p.root.join("reply");
    let count = p.root.join("calls");
    fs::write(&reply,json!({"service":"web","exit_code":-2,"stdout_bytes":[0,255],"stderr_bytes":[7],"truncated":false}).to_string()).unwrap();
    fs::write(&file, base.replace("selected", "newer")).unwrap();
    assert!(op.execute(&client, &store, &run, &initial, &home).is_none());
    assert!(!count.exists());
    fs::write(&file, base).unwrap();
    let overlay = p.dir.join("hack.env.dev.yaml");
    fs::write(
        &overlay,
        "version: 1\nenvironment: dev\nsecretsprovider: project_key\nvalues: {}\n",
    )
    .unwrap();
    let changed = op.read(&p, &home, &run, &signal).unwrap();
    assert!(!changed.selected(&run));
    assert!(
        op.prepare(&p, &home, &run, &signal)
            .is_err_and(|err| err.contains("selection changed"))
    );
    assert!(op.execute(&client, &store, &run, &changed, &home).is_none());
    fs::remove_file(&overlay).unwrap();
    let result = op.execute(&client, &store, &run, &initial, &home).unwrap();
    assert_eq!(result.status(), ExitCode::from(130));
    let payload: Value =
        serde_json::from_slice(&fs::read(p.root.join("request")).unwrap()).unwrap();
    assert_eq!(payload["service"], "web");
    assert_eq!(payload["argv"], json!(["demo", "two words"]));
    assert_eq!(payload["workdir"], "/srv");
    assert_eq!(
        payload["environment"],
        json!({"SHARED":"fleet","MODE":"selected","MESSAGE":"hello fleet"})
    );
    fs::write(&reply, "{").unwrap();
    assert!(op.execute(&client, &store, &run, &initial, &home).is_none());
    assert_eq!(fs::read_to_string(count).unwrap(), "xx");
}

#[test]
fn reservation_and_launch_use_one_private_review_and_never_retry_uncertain_replies() {
    use super::state::{Admission, down};
    use super::submit::{Launch, Start};
    use crate::saved::direct::Lifetime;
    use hack_runtime_core::Candidate;
    let (_base, p, h) = fixture();
    review::tests::example(&p);
    let root = &h;
    let path = respond(
        root,
        r#"
        test "$1" = --candidate-root && test "$3" = direct-vmm && test "$4" = project && test "$6" = --json || exit 12
        cd "$2"
        printf '%s\n' "$5" >> calls
        cat > "request-$5"
        case "$5" in
            check) if test -f pool; then echo '{"eligible":false}'; else echo '{"eligible":true}'; fi ;;
            enroll) echo '{"enrolled":true}' ;;
            up|ps) cat boot ;;
            down) cat stopped ;;
            restart) echo '{' ;;
            *) exit 5 ;;
        esac"#,
    );
    let candidate = Candidate::discover_installed(&h).unwrap();
    let signal = AtomicUsize::new(0);
    let client = Client {
        project: &p,
        branch: None,
        home: &h,
        binary: &path,
        pin: RuntimeFile::executable(&path, true).unwrap().0,
        signal: &signal,
        validate: &|| Some(()),
        authority: &|| Some(()),
    };
    let launch = Launch {
        candidate: &candidate,
        options: review::tests::options(&p, h.parent().unwrap()),
        timeout_ms: 600_000,
        shared_source: true,
        tag_mode: Some("offline"),
    };
    let mut store = Store::open(&p, &h, None, true).unwrap();
    let lock = store.acquire().unwrap();
    // Creating .internal affects the source inventory. Acquire it before review.
    let review = launch.review(&client).unwrap();
    let start = Start {
        launch: &launch,
        client: &client,
        review: &review,
        lock: &lock,
    };

    fs::write(root.join("pool"), b"").unwrap();
    assert!(matches!(
        start.bind_after(&mut store, false, || panic!("pool owns intent")),
        Some(Admission::Pool)
    ));
    assert!(store.run().is_none());
    fs::remove_file(root.join("pool")).unwrap();
    let mut publications = 0;
    assert!(
        start
            .bind_after(&mut store, true, || {
                publications += 1;
                None
            })
            .is_none()
    );
    assert_eq!(publications, 1);
    assert_eq!(
        fs::read_to_string(root.join("calls")).unwrap(),
        "check\ncheck\n"
    );
    assert!(store.run().is_none());
    let Some(Admission::Fresh(run)) = start.bind_after(&mut store, true, || {
        publications += 1;
        Some(true)
    }) else {
        panic!("expected a fresh boot")
    };
    assert_eq!(publications, 2);
    assert_eq!(run.direct.phase, Phase::Starting);
    assert!(start.bind(&mut store, true).is_none());
    let owner = Lifetime::begin(&store, &run).unwrap();
    let mut ready = view();
    ready["services"] = json!(["web"]);
    ready["completed"] = json!([]);
    ready["containers"].as_array_mut().unwrap().truncate(1);
    ready["plan"] = json!(review.id);
    fs::write(root.join("boot"), ready.to_string()).unwrap();
    let (run, reply) = start.boot(&mut store, &run, &owner).unwrap();
    assert!(reply.ready());
    let sent: Value = serde_json::from_slice(&fs::read(root.join("request-up")).unwrap()).unwrap();
    assert_eq!(sent["input"]["environment"]["web"]["MODE"], "public-test");
    assert!(sent["input"]["environment"].get("admin").is_none());
    assert_eq!(
        sent["input"]["original"],
        review.input.compose().unwrap().original
    );
    assert_eq!(sent["scope"]["owner"], run.owner);
    assert_eq!(sent["scope"]["run"], run.run);
    assert_eq!(sent["timeout_ms"], 600_000);
    assert!(!Path::new(sent["input"]["normalized_file"].as_str().unwrap()).exists());

    let Some(Admission::Resume(live)) = start.bind(&mut store, false) else {
        panic!("expected a live VM")
    };
    assert_eq!(live, run);
    assert!(start.start(&store, &run, true).is_none());
    let sent: Value =
        serde_json::from_slice(&fs::read(root.join("request-restart")).unwrap()).unwrap();
    assert_eq!(sent["timeout_ms"], 300_000);
    assert_eq!(sent["boot"], BOOT);
    fs::write(p.dir.join("hack.env.default.yaml"),"version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  web:\n    MODE: updated\n").unwrap();
    assert!(start.start(&store, &run, false).is_none());
    assert_eq!(
        fs::read_to_string(root.join("calls")).unwrap(),
        "check\ncheck\ncheck\nenroll\nup\nrestart\n"
    );

    assert_eq!(store.run(), Some(&run));
    drop(lock);
    let mut idle = ready;
    idle["phase"] = json!("idle");
    idle["running"] = json!(false);
    idle["ready"] = json!(false);
    idle["boot"] = Value::Null;
    idle["graceful"] = json!(false);
    fs::write(root.join("stopped"), idle.to_string()).unwrap();
    owner.complete().unwrap();
    let stopped = down(&client, &mut store, &Default::default())
        .unwrap()
        .ok()
        .unwrap();
    assert_eq!(stopped.graceful, Some(false));
    assert_eq!(stopped.run.as_ref(), Some(&run.run));
    // An unconfirmed VM exit is not a service timeout.
    assert_eq!(
        stopped.summary(false, 0.25),
        "✓ services  stopped · data retained · 0.3s"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&stopped.summary(true, 0.25)).unwrap(),
        json!({"backend":"native","status":"stopped","run":run.run,"dataPreserved":true})
    );
    let again = down(&client, &mut store, &Default::default())
        .unwrap()
        .ok()
        .unwrap();
    assert!(again.run.is_none());
    assert_eq!(again.summary(false, 1.0), "✓ nothing changed  1.0s");
    assert_eq!(
        serde_json::from_str::<Value>(&again.summary(true, 1.0)).unwrap(),
        json!({"backend":"native","status":"not_started","dataPreserved":true})
    );
    assert_eq!(store.run().unwrap().direct.phase, Phase::Idle);
    assert_eq!(store.run().unwrap().owner, run.owner);
    assert_eq!(
        fs::read_to_string(root.join("calls")).unwrap(),
        "check\ncheck\ncheck\nenroll\nup\nrestart\nps\ndown\n"
    );
    let reopened = launch.review(&client).unwrap();
    let held = store.acquire().unwrap();
    let start = Start {
        launch: &launch,
        client: &client,
        review: &reopened,
        lock: &held,
    };
    let Some(Admission::Fresh(next)) = start.bind(&mut store, false) else {
        panic!("expected a new run")
    };
    assert_eq!(next.owner, run.owner);
    assert_ne!(next.run, run.run);
    assert_eq!(
        fs::read_to_string(root.join("calls")).unwrap(),
        "check\ncheck\ncheck\nenroll\nup\nrestart\nps\ndown\n"
    );
}

#[test]
fn an_image_tag_or_inactive_profile_does_not_bypass_build_admission() {
    let (_base, project, home) = fixture();
    let file = project.dir.join("docker-compose.yml");
    for key in ["build: ..", "build: { context: .. }"] {
        fs::write(
            &file,
            format!(
                "services:\n  app:\n    image: example:dev\n    profiles: [opt-in]\n    {key}\n"
            ),
        )
        .unwrap();
        let compose = Compose::read(&project, &project.root).unwrap();
        assert!(prepare::fresh_inputs(&project, &home, &compose, None).is_none());
    }
    assert!(!project.dir.join(".internal/native-runs").exists());
}

mod cache;
mod cancellation;
mod files;
mod fingerprint;
mod hooks;
mod intent;
mod observation;
mod paths;

#[test]
fn https_only_acknowledges_the_complete_reviewed_route_set() {
    use hack_runtime_core::project::RoutingPlan;
    use std::collections::BTreeMap;
    let (_base, p, h) = fixture();
    let mut store = Store::open(&p, &h, None, true).unwrap();
    let run = running(&mut store);
    let route = |host: &str| RoutingPlan {
        project_host: None,
        hostnames: vec![host.into()],
        port: 81,
    };
    let status: status::Status = serde_json::from_value(view()).unwrap();
    let expected = BTreeMap::from([("web".into(), route("web.hack.test"))]);
    assert!(status.routes_match(&expected));
    assert!(!status.routes_match(&BTreeMap::new()));
    // Both forwards really exist. Only one has the reviewed guest port.
    let mut other = view();
    other["routes"][0]["target"] = json!(80);
    other["routes"][0]["port"] = json!(18080);
    let wrong: status::Status = serde_json::from_value(other).unwrap();
    wrong.check(&run).unwrap();
    assert!(wrong.ready());
    assert!(!wrong.routes_match(&expected));

    let mut both = expected.clone();
    both.get_mut("web")
        .unwrap()
        .hostnames
        .push("alias.hack.test".into());
    assert!(!status.routes_match(&both));
    let mut with_alias = view();
    let mut alias = with_alias["routes"][0].clone();
    alias["hostname"] = json!("alias.hack.test");
    with_alias["routes"]
        .as_array_mut()
        .unwrap()
        .insert(0, alias);
    let aliases: status::Status = serde_json::from_value(with_alias).unwrap();
    aliases.check(&run).unwrap();
    assert!(aliases.routes_match(&both));
    assert!(!aliases.routes_match(&expected));

    let mut swapped = expected.clone();
    swapped.insert("web".into(), route("different.hack.test"));
    assert!(!status.routes_match(&swapped));
    swapped.insert("migrate".into(), route("web.hack.test"));
    let mut extra = view();
    let route = extra["routes"][0].clone();
    extra["routes"].as_array_mut().unwrap().push(route);
    let duplicate: status::Status = serde_json::from_value(extra).unwrap();
    assert!(!duplicate.routes_match(&swapped));
    assert!(!duplicate.routes_match(&expected));
    assert!(!duplicate.routes_match(&both));
    let mut missing = view();
    missing["routes"] = json!([]);
    let absent: status::Status = serde_json::from_value(missing).unwrap();
    assert!(!absent.routes_match(&expected));
}

#[test]
fn opening_a_site_uses_observed_publications_for_only_the_selected_service() {
    let (_base, p, h) = fixture();
    let mut store = Store::open(&p, &h, None, true).unwrap();
    let run = running(&mut store);
    let mut site = crate::compose::NativeSite {
        url: "https://web.hack.test:8443".into(),
        service: None,
        dev: "web.hack.test".into(),
        upstream: None,
        notice: None,
        local: None,
    };
    let status: status::Status = serde_json::from_value(view()).unwrap();
    status.check(&run).unwrap();
    let report = status.report(&run).unwrap();
    let target = report.site(&site);
    assert_eq!(target.serving, Some(true));
    assert_eq!(target.service, Some("web"));
    assert_eq!(target.direct.as_deref(), Some("http://127.0.0.1:18080"));
    site.upstream = crate::compose::ports::upstream(
        &[
            ("caddy", "web.hack.test"),
            ("caddy.reverse_proxy", "{{upstreams 81}}"),
        ],
        "web.hack.test",
    );
    assert!(site.upstream.is_some());
    assert!(report.site(&site).direct.is_none());
    site.service = Some("migrate".into());
    assert_eq!(report.site(&site).serving, Some(false));
    assert!(report.site(&site).direct.is_none());
    assert_eq!(
        status::Report::empty("runtime_degraded", None)
            .site(&site)
            .serving,
        None
    );
    assert_eq!(
        status::Report::empty("not_started", None)
            .site(&site)
            .serving,
        Some(false)
    );
}

#[test]
fn dashboard_follows_one_boot_and_detects_an_identical_replacement() {
    let (_base, p, h) = fixture();
    let mut store = Store::open(&p, &h, None, true).unwrap();
    let live = running(&mut store);
    let pin = store.dashboard().unwrap();
    let second = Store::open(&p, &h, None, false).unwrap();
    second.dashboard_matches(Some(&pin)).unwrap();
    let mut idle = live;
    idle.direct = Binding {
        phase: Phase::Idle,
        boot: None,
    };
    store.save(idle).unwrap();
    assert!(second.dashboard_matches(Some(&pin)).is_none());
    assert!(store.dashboard_matches(Some(&pin)).is_none());
    let stopped = store.dashboard().unwrap();
    let dir = p.dir.join(".internal/native-runs");
    let path = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|x| x == "json"))
        .unwrap();
    let new = path.with_extension("next");
    fs::copy(&path, &new).unwrap();
    fs::rename(new, &path).unwrap();
    let replacement = Store::open(&p, &h, None, false).unwrap();
    assert!(replacement.dashboard_matches(Some(&stopped)).is_none());
    replacement.dashboard_matches(None).unwrap();
}
