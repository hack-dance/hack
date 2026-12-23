use super::super::{
    owner, prepare,
    state::Admission,
    submit::{Launch, Start},
};
use super::*;
use crate::compose::{HookFailure, NativeHooks};
use hack_runtime_core::Candidate;
use std::time::{Duration, Instant};

#[test]
fn direct_startup_validates_the_full_lifecycle_before_launch() {
    for config in [
        json!({"logs":{"follow_backend":"compose","snapshot_backend":"loki","clear_on_down":false}}),
        json!({"logs":{"retention_period":"30d"}}),
        json!({"logs":{"clear_on_down":true}}),
        json!({"logs":{"snapshot_backend":"compose"},"lifecycle":{"runner":"supervisor","processes":[],"sharedHelpers":[],"up":{"before":["true"]}}}),
        json!({"lifecycle":{"up":{"before":[{"command":"true","persistent":true}]}}}),
        json!({"lifecycle":{"processes":[{"command":"true","name":"daemon"}]}}),
        json!({"startup":[{"run":"true","persistent":true}]}),
        json!({"lifecycle":{"runner":"mux"}}),
        json!({"lifecycle":{"sharedHelpers":[{"name":"preview","port":3000,"upstreamEnv":"ORIGIN","command":["preview"],"enabled":false}]}}),
        json!({"lifecycle":{"processes":[{"name":"listener","command":"true","singleton":{"ports":[3000,3000],"onConflict":"adopt"}}]}}),
        json!({"lifecycle":{"up":{"before":[{"command":"true","persistent":true,"singleton":{"ports":[3000]}}]}}}),
        json!({"startup":[{"run":"true","persistent":true,"singleton":{"ports":[3000],"onConflict":"fail"}}]}),
        json!({"startup":["true",{"run":"true"}]}),
        json!({"lifecycle":{"down":{"before":["true"]}}}),
        json!({"lifecycle":{"up":{"before":["true"],"after":[{"command":"true","name":"check","cwd":"."}]}}}),
    ] {
        assert!(prepare::ordinary(&config).is_some());
    }
    for config in [
        json!({"lifecycle":{"up":{"before":[{"name":"missing"}]}}}),
        json!({"lifecycle":{"up":{"before":[{"command":"true","singleton":{"ports":[8080]}}]}}}),
        json!({"lifecycle":{"up":{"after":"true"}}}),
        json!({"lifecycle":{"down":{"before":[{"command":"true","persistent":true}]}}}),
        json!({"lifecycle":{"sharedHelpers":[{}]}}),
        json!({"lifecycle":{"runner":"unknown"}}),
        json!({"lifecycle":{"processes":{}}}),
        json!({"lifecycle":{"processes":[{"name":"bad","command":"false","singleton":{"ports":[]}}]}}),
        json!({"lifecycle":{"processes":[{"name":"bad","command":"false","singleton":{"ports":[3000,0]}}]}}),
        json!({"lifecycle":{"processes":[{"name":"bad","command":"false","singleton":{"ports":[3000],"onConflict":"ignore"}}]}}),
        json!({"startup":[{"run":"true","persistent":true,"singleton":{"ports":[65536]}}]}),
        json!({"lifecycle":{"processes":[{"command":"echo missing-name"}]}}),
        json!({"lifecycle":{"processes":[{"name":"duplicate","command":"one"},{"name":"duplicate","command":"two"}]}}),
        json!({"lifecycle":{"sharedHelpers":false}}),
        json!({"logs":{"retention_period":30}}),
        json!({"logs":{"clear_on_down":"true"}}),
        json!({"logs":{"unknown":"loki"}}),
        json!({"logs":{"follow_backend":"other"}}),
        json!({"startup":[{"run":"true","persistent":"yes"}]}),
        json!({"startup":[{"run":"true","command":"false"}]}),
        json!({"lifecycle":{"up":{"after":[{"command":"true","cwd":true}]}}}),
        json!({"lifecycle":{"up":{"before":[{"command":"true","singleton":{}}]}}}),
    ] {
        assert!(prepare::ordinary(&config).is_none());
    }
}

#[test]
fn direct_hooks_use_the_global_host_target_and_settle_only_their_attempt() {
    for mode in [
        "before", "after", "input", "cancel", "stale", "config", "lost", "ok",
    ] {
        let (_base, p, h) = fixture();
        review::tests::example(&p);
        let home = h.parent().unwrap();
        fs::write(p.dir.join("hack.env.default.yaml"),"version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n global:\n  HOOK_MARKER: selected\n web:\n  SERVICE_MARKER: service-only\n").unwrap();
        let before = match mode {
            "before" => "echo 'hack_hint: finish setup' >&2; exit 80",
            "input" => {
                "sed 's/selected/changed/g' .hack/hack.env.default.yaml >edit && mv edit .hack/hack.env.default.yaml"
            }
            "cancel" => "touch ../waiting; exec sleep 30",
            _ => "true",
        };
        let after = match mode {
            "after" => "exit 19",
            "config" => "printf '{}' > .hack/hack.config.json",
            "lost" => "touch ../lost",
            "stale" => "printf '# edit\\n' >>.hack/docker-compose.yml",
            _ => "true",
        };
        let first = format!(
            r#"test "$HOOK_MARKER" = selected && test -z "$SERVICE_MARKER" || exit 97; echo before >> ../actions; {before}"#
        );
        let settings = json!({"name":"shop","dev_host":"shop.hack.local","lifecycle":{"up":{
          "before":[{"name":"prepare","command":first},"echo second >> ../actions"],
          "after":[{"name":"ready","command":format!("echo after >> ../actions; {after}")}],
        },"down":{"before":["echo stopping >> ../actions"],"after":["echo stopped >> ../actions"]}}});
        fs::write(p.dir.join("hack.config.json"), settings.to_string()).unwrap();
        let path = respond(
            &h,
            r#"
cd "$2"
echo "$5" >>calls
cat >/dev/null
case "$5" in
  check) echo '{"eligible":true}' ;;
  enroll) echo '{"enrolled":true}' ;;
  up|ps) if test -f ../lost; then cat unavailable; else cat ready; fi ;;
  down) cat idle ;;
  *) exit 29 ;;
esac"#,
        );
        let signal = AtomicUsize::new(0);
        let candidate = Candidate::discover_installed(&h).unwrap();
        let client = Client {
            project: &p,
            branch: None,
            home: &h,
            binary: &path,
            pin: RuntimeFile::open(&path).unwrap(),
            signal: &signal,
            validate: &|| (Compose::settings(&p, &p.root)? == settings).then_some(()),
            authority: &|| p.unchanged().then_some(()),
        };
        let config = Launch {
            candidate: &candidate,
            options: review::tests::options(&p, home),
            timeout_ms: 60000,
            shared_source: true,
            tag_mode: None,
        };
        let mut store = Store::open(&p, &h, None, true).unwrap();
        let held = store.acquire().unwrap();
        let review = config.review(&client).unwrap();
        let compose = Compose::read(&p, &p.root).unwrap();
        let hooks = NativeHooks::prepare(
            &p,
            home,
            &compose,
            None,
            review.input.name.clone(),
            &signal,
            true,
        )
        .unwrap();
        let change = Start {
            launch: &config,
            client: &client,
            review: &review,
            lock: &held,
        };
        let Some(Admission::Fresh(run)) = change.bind(&mut store, false) else {
            panic!(
                "expected fresh {mode}, phase {:?}, calls {:?}",
                store.run().map(|r| &r.direct.phase),
                fs::read_to_string(h.join("calls")).unwrap_or_default()
            )
        };
        let mut state = view();
        state["services"] = json!(["web"]);
        state["completed"] = json!([]);
        state["containers"].as_array_mut().unwrap().truncate(1);
        state["plan"] = json!(review.id);
        fs::write(h.join("ready"), state.to_string()).unwrap();
        state["ready"] = json!(false);
        fs::write(h.join("unavailable"), state.to_string()).unwrap();
        for key in ["services", "forwards", "routes", "containers", "completed"] {
            state[key] = json!([]);
        }
        state["boot"] = Value::Null;
        state["phase"] = json!("idle");
        state["ready"] = json!(false);
        state["running"] = json!(false);
        fs::write(h.join("idle"), state.to_string()).unwrap();
        let result = std::thread::scope(|scope| {
            if mode == "cancel" {
                scope.spawn(|| {
                    let until = Instant::now() + Duration::from_secs(8);
                    while !home.join("waiting").exists() {
                        assert!(Instant::now() < until);
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    signal.store(libc::SIGTERM as usize, Ordering::Release);
                });
            }
            owner::launch(&h.join("unused"), &change, &mut store, &run, hooks)
        });

        let actions = fs::read_to_string(home.join("actions")).unwrap();
        let calls = fs::read_to_string(h.join("calls")).unwrap();
        let current = store.run().unwrap();
        assert_eq!(current.owner, run.owner);
        assert_eq!(current.run, run.run);
        if mode == "ok" {
            let Some(Ok((_, Some(monitor)))) = result else {
                panic!("startup did not complete")
            };
            assert_eq!(current.direct.phase, Phase::Running);
            assert_eq!(actions, "before\nsecond\nafter\n");
            assert_eq!(calls, "check\nenroll\nup\nps\n");
            assert!(matches!(
                change.bind(&mut store, false),
                Some(Admission::Resume(_))
            ));
            drop(held);
            signal.store(libc::SIGINT as usize, Ordering::Release);
            owner::serve(&client, &mut store, monitor).unwrap();
            assert_eq!(
                fs::read_to_string(home.join("actions")).unwrap(),
                format!("{actions}stopping\nstopped\n")
            );
            continue;
        }
        assert_eq!(current.direct.phase, Phase::Idle, "{mode}");
        let Some(Err(error)) = result else {
            panic!("missing hook refusal {mode}")
        };
        if matches!(mode, "before" | "input" | "cancel") {
            assert_eq!(calls, "check\nenroll\n");
            assert_eq!(actions, "before\n");
        } else {
            assert_eq!(
                calls,
                if mode == "lost" {
                    "check\nenroll\nup\nps\nps\ndown\n"
                } else {
                    "check\nenroll\nup\nps\ndown\n"
                }
            );
            assert_eq!(actions, "before\nsecond\nafter\n");
        }
        match mode {
            "before" => assert!(
                matches!(error,HookFailure::Exit{phase:"before",code:80,hint:Some(hint)} if hint=="finish setup")
            ),
            "after" => assert!(matches!(
                error,
                HookFailure::Exit {
                    phase: "after",
                    code: 19,
                    ..
                }
            )),
            "lost" => assert!(matches!(error, HookFailure::Unavailable)),
            "cancel" => assert!(matches!(error, HookFailure::Exit { code: 143, .. })),
            _ => assert!(matches!(error, HookFailure::Changed)),
        }
    }
}

#[test]
fn direct_external_shutdown_uses_the_saved_selection_and_journals_both_phases() {
    use crate::saved::direct::{
        Lifetime,
        hooks::{Journal, Step},
    };
    for mode in ["before", "after", "lost", "ok"] {
        let (_base, p, h) = fixture();
        review::tests::example(&p);
        let home = h.parent().unwrap();
        let before = if mode == "before" { "exit 17" } else { "true" };
        let after = if mode == "after" { "exit 23" } else { "true" };
        let mut cfg = Compose::settings(&p, &p.root).unwrap();
        cfg["lifecycle"] = json!({"down":{
            "before":[format!(r#"test "$ORIGIN" = base || exit 90; echo before >> ../events; {before}"#)],
            "after":[format!(r#"test "$ORIGIN" = base || exit 91; echo after >> ../events; {after}"#)],
        }});
        fs::write(p.dir.join("hack.config.json"), cfg.to_string()).unwrap();
        for (layer, marker) in [("default", "base"), ("dev", "late")] {
            let text = format!(
                "version: 1\nenvironment: {layer}\nsecretsprovider: project_key\nvalues:\n  global:\n    ORIGIN: {marker}\n"
            );
            fs::write(p.dir.join(format!("hack.env.{layer}.yaml")), text).unwrap();
        }
        let path = respond(
            &h,
            r#"
cd "$2"
echo "$5" >> calls
cat >/dev/null
case "$5" in
  ps) cat ready ;;
  down) if test -f broken; then exit 3; fi;cat idle ;;
  *) exit 32 ;;
esac"#,
        );
        let mut store = Store::open(&p, &h, None, true).unwrap();
        let run = running(&mut store);
        assert!(run.base_only_environment);
        let owner = Lifetime::begin(&store, &run).unwrap();
        owner.complete().unwrap();
        let signal = AtomicUsize::new(0);
        let client = Client {
            project: &p,
            branch: None,
            home: &h,
            binary: &path,
            pin: RuntimeFile::open(&path).unwrap(),
            signal: &signal,
            validate: &|| Some(()),
            authority: &|| Some(()),
        };
        let mut ready = view();
        fs::write(h.join("ready"), ready.to_string()).unwrap();
        ready["phase"] = json!("idle");
        ready["boot"] = Value::Null;
        ready["running"] = json!(false);
        ready["ready"] = json!(false);
        fs::write(h.join("idle"), ready.to_string()).unwrap();
        let compose = Compose::read(&p, &p.root).unwrap();
        let hooks = NativeHooks::for_stop(&p, home, &compose, None, &run, &signal, true).unwrap();
        let events = || fs::read_to_string(home.join("events")).unwrap();
        let journal = |store: &Store| Journal::load(store).unwrap().step();
        if mode == "lost" {
            fs::write(h.join("broken"), "").unwrap();
            assert!(super::super::state::down(&client, &mut store, &hooks).is_none());
            assert!(journal(&store) == Some(Step::AfterOwed));
            assert_eq!(events(), "before\n");
            fs::remove_file(h.join("broken")).unwrap();
        }
        let answer = super::super::state::down(&client, &mut store, &hooks).unwrap();
        if mode == "before" {
            assert!(matches!(
                answer,
                Err(HookFailure::Shutdown {
                    stopped: false,
                    code: Some(17)
                })
            ));
            assert!(journal(&store).is_none());
            assert_eq!(events(), "before\n");
            assert_eq!(fs::read_to_string(h.join("calls")).unwrap(), "ps\n");
            assert_eq!(store.run(), Some(&run));
            continue;
        }
        if mode == "after" {
            assert!(matches!(
                answer,
                Err(HookFailure::Shutdown {
                    stopped: true,
                    code: Some(23)
                })
            ));
        } else {
            assert!(answer.is_ok());
        }
        assert_eq!(store.run().unwrap().direct.phase, Phase::Idle);
        assert!(journal(&store) == Some(Step::Complete));
        assert!(
            super::super::state::down(&client, &mut store, &hooks)
                .unwrap()
                .is_ok()
        );
        assert_eq!(events(), "before\nafter\n");
        let held = store.acquire().unwrap();
        Journal::admit(&store, &held).unwrap();
        assert!(journal(&store).is_none());
    }
}

#[test]
fn recovering_an_interrupted_start_does_not_prepare_shutdown_commands() {
    let (_base, p, h) = fixture();
    review::tests::example(&p);
    let home = h.parent().unwrap();
    let mut compose = Compose::read(&p, &p.root).unwrap();
    compose.settings["lifecycle"] = json!({"down":{"before":["exit 78"]}});
    let mut store = Store::open(&p, &h, None, true).unwrap();
    let mut run = running(&mut store);
    let signal = AtomicUsize::new(0);
    run.base_only_environment = false;
    run.effective_env_name = Some("missing".into());
    let prepare = |run: &crate::saved::direct::Run| {
        NativeHooks::for_stop(&p, home, &compose, None, run, &signal, true)
    };
    assert!(prepare(&run).is_none());
    run.direct.phase = Phase::Starting;
    assert!(!prepare(&run).unwrap().has_owner_work());
}

#[test]
fn provisional_shutdown_reuses_only_the_original_helper_ledger() {
    // Scope the real helper registry to an isolated, private home. No
    // process ever owns or acknowledges a Lifetime for this partial start.
    const CASE: &str = "provisional-helper-retry";
    if !std::env::args().any(|v| v == CASE) {
        let (_guard, project, _) = fixture();
        let root = project.root.parent().unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .env_clear()
            .current_dir(root)
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", root)
            .env("HACK_HOME", root)
            .env("TMPDIR", root)
            .args([
                "--exact",
                concat!(
                    module_path!(),
                    "::provisional_shutdown_reuses_only_the_original_helper_ledger"
                )
                .split_once("::")
                .unwrap()
                .1,
                CASE,
                "--quiet",
            ])
            .status()
            .unwrap();
        assert!(result.success());
        assert!(root.join("verified").exists());
        return;
    }

    use std::os::unix::fs::DirBuilderExt;
    let home = std::env::current_dir().unwrap();
    assert_eq!(
        crate::project::registration::home().as_deref(),
        Some(home.as_path())
    );
    let (_scratch, p, h) = fixture();
    review::tests::example(&p);
    let mut compose = Compose::read(&p, &p.root).unwrap();
    compose.settings["lifecycle"] = json!({"down":{"before":["exit 78"],"after":["exit 79"]}});
    let mut store = Store::open(&p, &h, None, true).unwrap();
    let mut run = sample(&store);
    store.save(run.clone()).unwrap();
    run.direct.phase = Phase::Idle;
    store.save(run.clone()).unwrap();
    run.direct.phase = Phase::Starting;
    run.run = "4".repeat(32);
    store.save(run.clone()).unwrap();
    let path = respond(
        &h,
        r#"
        cd "$2"
        cat >/dev/null
        case "$5" in
          ps) if test ! -f stopped; then cat live; exit; fi ;;
          down) if test ! -f stopped; then echo once >> stopped; fi ;;
          *) exit 75 ;;
        esac
        cat idle"#,
    );
    fs::write(h.join("live"), view().to_string()).unwrap();
    fs::write(
        h.join("idle"),
        json!({"phase":"idle","running":false,"ready":false,"boot":null,"plan":null,
        "services":[],"completed":[],"containers":[],"forwards":[],"routes":[]})
        .to_string(),
    )
    .unwrap();

    let base = home.join("shared-helpers");
    let dir = base.join(".instances");
    let helper = base.join("preview-38761");
    for folder in [&base, &dir, &helper] {
        fs::DirBuilder::new().mode(0o700).create(folder).unwrap();
    }
    let ledger = dir.join("shop.acquired.json");
    let mark = dir.join("shop.operation");
    let generation = dir.join("shop.shutdown-generation");
    let epoch = dir.join("shop.session-epoch");
    let claim = helper.join("preview.claim.json");
    let held = home.join("second-link");
    for (file, text) in [
        (&ledger, r#"[{"name":"preview","port":38761}]"#),
        (&mark, "launch"),
        (&epoch, "initial"),
        (
            &claim,
            r#"{"version":1,"helper":"preview","port":38761,"ownership":"adopted","holders":["shop"]}"#,
        ),
    ] {
        fs::write(file, text).unwrap();
        fs::set_permissions(file, fs::Permissions::from_mode(0o600)).unwrap();
    }
    fs::hard_link(&claim, &held).unwrap();
    let signal = AtomicUsize::new(0);
    let client = Client {
        project: &p,
        branch: None,
        home: &h,
        binary: &path,
        pin: RuntimeFile::open(&path).unwrap(),
        signal: &signal,
        validate: &|| Some(()),
        authority: &|| Some(()),
    };
    let attempt = |store: &mut Store| {
        let hooks = NativeHooks::for_stop(
            &p,
            &home,
            &compose,
            None,
            store.run().unwrap(),
            &signal,
            true,
        )
        .unwrap();
        assert!(!hooks.has_stop());
        assert_eq!(
            hooks.has_owner_work(),
            store.run().unwrap().direct.phase == Phase::Starting
        );
        super::super::state::down(&client, store, &hooks)
    };
    assert!(matches!(
        attempt(&mut store),
        Some(Err(HookFailure::Helper))
    ));
    assert_eq!(store.run(), Some(&run));
    assert_eq!(fs::read_to_string(h.join("stopped")).unwrap(), "once\n");
    let marker = fs::read(&mark).unwrap();
    assert!(marker.starts_with(b"stopping:direct-v1:"));
    let original = fs::read(&generation).unwrap();
    fs::remove_file(held).unwrap();

    // A fresh down snapshots what is there now. It must still reject a
    // superseded stop, even if the newer files do not change during down.
    for file in [&generation, &epoch, &ledger] {
        let saved = fs::read(file).unwrap();
        let replacement = if file == &ledger { "[]" } else { "replaced" };
        fs::write(file, replacement).unwrap();
        assert!(matches!(
            attempt(&mut store),
            Some(Err(HookFailure::Helper))
        ));
        assert_eq!(fs::read(file).unwrap(), replacement.as_bytes());
        assert_eq!(fs::read(&mark).unwrap(), marker);
        assert_eq!(store.run(), Some(&run));
        assert!(claim.is_file());
        fs::write(file, saved).unwrap();
    }
    assert!(matches!(attempt(&mut store), Some(Ok(_))));
    assert_eq!(store.run().unwrap().direct.phase, Phase::Idle);
    assert_eq!(fs::read(&generation).unwrap(), original);
    assert!(!mark.exists() && !ledger.exists() && !claim.exists());
    assert!(matches!(attempt(&mut store), Some(Ok(_))));
    assert_eq!(fs::read_to_string(h.join("stopped")).unwrap(), "once\n");
    fs::write(home.join("verified"), b"").unwrap();
}
