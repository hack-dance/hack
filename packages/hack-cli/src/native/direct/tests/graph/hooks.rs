use super::*;
use crate::{
    compose::{HookFailure, NativeHooks, authored::hooks::direct::Direct},
    config::GraphPlan,
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

fn write(project: &Project, before: &str) {
    let target = json!({"kind":"workload","name":"web"});
    let doc = json!({
        "schema_version":1,"name":"shop",
        "services":{"web":{"image":"busybox:1.37"},"other":{"image":"busybox:1.37"}},
        "host":{
            "up":{
                "before":[
                    {"name":"setup","command":{"shell":before}},
                    {"name":"preflight","env_target":target,"environment":{"COPY":{"env_ref":"APP_ONLY"},"APP_ONLY":{"unset":true}},
                     "command":{"exec":["/bin/sh","-ec",r#"test "$COPY" = service && test -z "$APP_ONLY" && test "$FLAG" = host && test -z "$OTHER_ONLY" || exit 91; echo second >> ../events"#]}}
                ],
                "after":[{"name":"ready","command":{"shell":"echo ready >> ../events"}}]
            },
            "down":{
                "before":[{"name":"drain","command":{"shell":r#"test "$FLAG" = host && echo drain >> ../events"#}}],
                "after":[{"name":"finish","env_target":target,"command":{"shell":r#"test "$FLAG" = host && test "$APP_ONLY" = service && echo finish >> ../events"#}}]
            }
        }
    });
    fs::write(project.dir.join("hack.project.json"), doc.to_string()).unwrap();
    fs::write(project.dir.join("hack.env.qa.yaml"),"version: 1\nenvironment: qa\nsecretsprovider: project_key\nvalues:\n global: {FLAG: global}\n host: {FLAG: host}\n web: {FLAG: shadowed, APP_ONLY: service}\n other: {OTHER_ONLY: private}\n").unwrap();
}
fn graph(p: &Project, signal: &AtomicUsize) -> GraphPlan {
    GraphPlan::for_start(p, None, &[], Some(Some("qa".into())), signal).expect("finite host plan")
}

const FIRST: &str = r#"test "$FLAG" = host && test -z "$APP_ONLY" && test -z "$OTHER_ONLY" && echo first >> ../events"#;

#[test]
fn ordered_authored_hooks_check_targets_and_reopen_the_parent_selection() {
    let (_fixture, p, _) = fixture();
    fs::remove_file(p.dir.join("docker-compose.yml")).unwrap();
    write(&p, FIRST);
    let signal = AtomicUsize::new(0);
    let mut reviewed = graph(&p, &signal);
    reviewed.open_managed(&signal).unwrap();
    let claims = NativeHooks::authored(
        Direct::new(
            Arc::new(reviewed),
            &p.root,
            "one",
            Some(Instant::now() + Duration::from_secs(30)),
            false,
        )
        .unwrap(),
    );
    assert!(claims.has_after() && claims.has_owner_work());
    assert!(claims.before(&signal, || Some(())).is_ok());
    let batch = claims.shutdown_batch(&signal).unwrap().unwrap();
    let bytes = serde_json::to_string(&batch).unwrap();
    assert!(!bytes.contains("FLAG") && !bytes.contains("service") && !bytes.contains("private"));
    let mut other = graph(&p, &signal);
    assert!(other.accept_shutdown("two", &batch, &signal).is_none());
    let mut worker = graph(&p, &signal);
    worker.accept_shutdown("one", &batch, &signal).unwrap();
    let shutdown =
        NativeHooks::authored(Direct::new(Arc::new(worker), &p.root, "one", None, true).unwrap());
    assert!(claims.after(&signal, || Some(())).is_ok());
    assert!(shutdown.down(false, &signal, || Some(())).is_ok());
    assert!(shutdown.down(true, &signal, || Some(())).is_ok());
    let events = p.root.parent().unwrap().join("events");
    assert_eq!(
        fs::read_to_string(&events).unwrap(),
        "first\nsecond\nready\ndrain\nfinish\n"
    );
    write(&p, "exit 92");
    assert!(claims.receipt(&signal).is_none());
    assert!(shutdown.down(false, &signal, || Some(())).is_err());
    assert_eq!(fs::read_to_string(events).unwrap().lines().count(), 5);
}

#[test]
fn late_inputs_cancel_and_exit_stop_the_remaining_authored_phase() {
    for (case, command) in [
        (
            "late",
            "echo once >> ../events; echo '# changed' >> .hack/hack.env.qa.yaml",
        ),
        ("cancel", FIRST),
        ("lost", FIRST),
        ("failed", "echo once >> ../events; exit 19"),
        ("expired", FIRST),
    ] {
        let (_fixture, p, _) = fixture();
        fs::remove_file(p.dir.join("docker-compose.yml")).unwrap();
        write(&p, command);
        let signal = AtomicUsize::new(0);
        let mut reviewed = graph(&p, &signal);
        reviewed.open_managed(&signal).unwrap();
        let end = Instant::now() + Duration::from_secs(if case == "expired" { 0 } else { 30 });
        let hooks = NativeHooks::authored(
            Direct::new(Arc::new(reviewed), &p.root, "one", Some(end), false).unwrap(),
        );
        if case == "cancel" {
            signal.store(libc::SIGINT as usize, Ordering::Relaxed);
        }
        let outcome = hooks.before(&signal, || (case != "lost").then_some(()));
        if case == "failed" {
            assert!(matches!(
                outcome,
                Err(HookFailure::Exit {
                    code: 19,
                    phase: "before",
                    ..
                })
            ));
        } else {
            assert!(matches!(outcome, Err(HookFailure::Changed)), "{case}");
        }
        let events =
            fs::read_to_string(p.root.parent().unwrap().join("events")).unwrap_or_default();
        assert_eq!(
            events,
            if matches!(case, "failed" | "late") {
                "once\n"
            } else {
                ""
            },
            "{case}"
        );
    }
}

// Run the actual check dispatcher under this CLI's lease in a child. The
// enrollment, guest and inventory below are deliberately simulated.
#[test]
fn runtime_checks_the_live_hook_owner_and_only_one_stop_consumes_its_journal() {
    const CHILD: &str = "HACK_TEST_DIRECT_FINITE_REQUEST";
    if let Some(home) = std::env::var_os(CHILD) {
        let h = std::path::PathBuf::from(home);
        let candidate = Candidate::discover_installed(&h).unwrap();
        let bytes = fs::read(h.join("request-check")).unwrap();
        let sent: Value = serde_json::from_slice(&bytes).unwrap();
        let input = &sent["authored"];
        assert_eq!(input["finite_hooks"].as_str().unwrap().len(), 64);
        assert!(
            input["env_metadata"]["host"]["default"]
                .get("FLAG")
                .is_some()
        );
        assert!(input["environment"].get("host").is_none());
        assert_eq!(input["environment"]["web"]["FLAG"], "shadowed");
        assert_eq!(input["environment"]["web"]["APP_ONLY"], "service");
        let req = direct_project::Request::read(&bytes[..], "check").unwrap();
        let policy = ImagePolicy::from_flags(&[]).unwrap();
        let reply = direct_project::dispatch(&candidate, "check", &req, &[], &policy).unwrap();
        assert_eq!(reply["eligible"], crate::native::direct::host::pool());
        return;
    }
    let (_root, p, h) = fixture();
    fs::remove_file(p.dir.join("docker-compose.yml")).unwrap();
    write(&p, FIRST);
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
up) echo boot >> ../events; cat boot ;;
ps) cat boot ;;
down) echo stop >> ../events; echo '{"phase":"idle","boot":null,"plan":null,"running":false,"ready":false,"services":[],"completed":[],"containers":[],"forwards":[],"routes":[],"graceful":true}' ;;
*) exit 92 ;;
esac"#,
    );
    let client = Client {
        project: &p,
        home: &h,
        branch: None,
        binary: &path,
        pin: RuntimeFile::executable(&path, true).unwrap().0,
        signal: &signal,
        validate: &|| Some(()),
        authority: &|| Some(()),
    };
    let launch = Launch {
        candidate: &candidate,
        options: review::Options {
            overlay: Some(Some("qa".into())),
            ..review::tests::options(&p, h.parent().unwrap())
        },
        timeout_ms: 300_000,
        shared_source: true,
        tag_mode: None,
    };
    let mut store = Store::open(&p, &h, None, true).unwrap();
    let mut lock = store.acquire_for(&signal).unwrap();
    let review = launch.review(&client).expect("authored finite review");
    let hooks =
        authored::start_hooks(&client, &review, Instant::now() + Duration::from_secs(30)).unwrap();
    let start = Start {
        launch: &launch,
        client: &client,
        review: &review,
        lock: &lock,
    };
    let Some(Admission::Fresh(run)) = start.bind(&mut store, false) else {
        panic!("expected a fresh reservation")
    };
    let exe = std::env::current_exe().unwrap();
    let child = std::process::Command::new(&exe)
        .args(["--exact", std::thread::current().name().unwrap()])
        .env(CHILD, &h)
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&child.stdout);
    assert!(child.status.success() && log.contains("1 passed"), "{log}");
    let mut ready = view();
    ready["plan"] = json!(review.id);
    ready["services"] = json!(["web", "other"]);
    ready["completed"] = json!([]);
    ready["containers"][1]["id"] = json!("other");
    ready["containers"][1]["state"] = json!("running");
    fs::write(h.join("boot"), ready.to_string()).unwrap();
    let Some(Ok((_, Some(monitor)))) = owner::launch(&exe, &start, &mut store, &run, hooks) else {
        panic!("expected an attached owner")
    };
    lock.release().unwrap();
    signal.store(libc::SIGINT as usize, Ordering::Release);
    owner::serve(&client, &mut store, monitor).unwrap();
    signal.store(0, Ordering::Release);
    let snapshot = store.run().unwrap();
    assert!(snapshot.direct.phase == Phase::Idle);
    let stop = authored::stop_hooks(&client, snapshot, None).unwrap();
    assert!(state::down(&client, &mut store, &stop).unwrap().is_ok());
    assert_eq!(
        fs::read_to_string(h.parent().unwrap().join("events")).unwrap(),
        "check\nenroll\nfirst\nsecond\nboot\nready\ndrain\nstop\nfinish\n"
    );
}
