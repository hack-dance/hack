use super::*;
use crate::native::direct::{
    state::Admission,
    submit::{Launch, Start},
};
use crate::saved::direct::Lifetime;
use hack_runtime_core::{
    Candidate,
    provider::{direct_project, image_policy::ImagePolicy},
};

fn setup(p: &Project, version: &str) {
    fs::write(
        p.dir.join("hack.project.json"),
        json!({
            "schema_version":1,"name":"shop","profiles":["ui","extra"],
            "services":{"web":{"image":"busybox:1.37","profiles":["ui"],"environment":{
                "SOURCE":{"unset":true},"PUBLIC":{"literal":"constant"},
                "DEST":{"env_ref":"SOURCE"},"EXTRA":{"env_ref":"SOURCE"}}},
                "offline":{"image":"busybox:1.37","profiles":["extra"]}}
        })
        .to_string(),
    )
    .unwrap();
    fs::write(p.dir.join("hack.env.qa.yaml"), format!("version: 1\nsecretsprovider: project_key\nvalues:\n  web: {{SOURCE: {version}}}\n  offline: {{OTHER: ignored}}\n")).unwrap();
}

#[cfg(direct_authored_builds)]
#[test]
fn authored_build_selection_sends_only_policy_and_pulls_only_selected_external_bases() {
    let (_root, p, h) = fixture();
    fs::remove_file(p.dir.join("docker-compose.yml")).unwrap();
    let candidate = Candidate::discover_installed(&h).unwrap();
    let signal = AtomicUsize::new(0);
    let api = p.root.join("api");
    fs::create_dir(&api).unwrap();
    let dockerfile = api.join("Localfile");
    fs::write(
        &dockerfile,
        "FROM busybox:1.37 AS base\nFROM base AS app\nCMD [\"true\"]\n",
    )
    .unwrap();
    let mut doc = json!({"schema_version":1,"name":"shop","profiles":["hidden"],"services":{
        "api":{"build":{"context":"api","dockerfile":"Localfile","target":"app"}},
        "inactive":{"profiles":["hidden"],"build":{"context":"absent"}}
    }});
    let file = p.dir.join("hack.project.json");
    fs::write(&file, doc.to_string()).unwrap();
    let request = review::tests::options(&p, h.parent().unwrap());
    let checked = request.review(&candidate, &signal).expect("active build");
    let input::Source::Authored(snapshot) = &checked.input.source else {
        panic!("expected authored");
    };
    let request_json = serde_json::to_value(snapshot.payload(&checked, true)).unwrap();
    assert_eq!(request_json["authored"]["build_policy"], "missing");
    assert!(request_json["authored"].get("builds").is_none());
    assert!(!request_json.to_string().contains("Localfile"));
    let base = pull::references(&p, &checked, &[]).unwrap();
    assert_eq!(base.len(), 1);
    assert_eq!(base[0].canonical(), "docker.io/library/busybox:1.37");
    for raw in [".", ".hack", ".HaCk/controls", "../outside"] {
        doc["services"]["api"]["build"]["context"] = json!(raw);
        fs::write(&file, doc.to_string()).unwrap();
        assert!(request.review(&candidate, &signal).is_none(), "{raw}");
    }
    assert!(snapshot.check(&candidate, &signal).is_none());
}

#[test]
fn authored_input_follows_one_branch_and_no_request_replays() {
    // Use the production offline reader from outside the checkout. No engine,
    // daemon, tmux or in-project command can supply the missing registration.
    const OBSERVE: &str = "HACK_TEST_DIRECT_OBSERVE_HOME";
    if let Some(root) = std::env::var_os(OBSERVE) {
        assert_eq!(std::env::current_dir().unwrap().as_os_str(), root);
        let cmd = CLI
            .parse(&["projects", "--observe", "--summary", "--json"].map(Into::into))
            .unwrap();
        let exe = std::env::current_exe().unwrap();
        assert_eq!(
            crate::projects::observe(&cmd, &exe).unwrap().unwrap(),
            std::process::ExitCode::SUCCESS
        );
        return;
    }
    let (_root, p, h) = fixture();
    let registry = h.join(".hack");
    let observe = || {
        let path = registry.join("projects.json");
        let before = fs::read(&path).ok();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "native::direct::tests::graph::authored_input_follows_one_branch_and_no_request_replays", "--nocapture"])
            .env_clear().env("HOME", &h).env("PATH", "")
            .env("HACK_RUNTIME_BACKEND", "native").env(OBSERVE, &h)
            .current_dir(&h).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(fs::read(&path).ok(), before);
        let start = out.stdout.iter().position(|b| *b == b'{').unwrap();
        let report = serde_json::Deserializer::from_slice(&out.stdout[start..])
            .into_iter::<Value>()
            .next()
            .unwrap()
            .unwrap();
        assert_eq!(report["ok"], true);
        assert_eq!(report["data"]["schema"], "hack.projects.observe.v1");
        report["data"]["projects"].as_array().unwrap().clone()
    };
    fs::remove_file(p.dir.join("docker-compose.yml")).unwrap();
    setup(&p, "before");
    assert!(observe().is_empty());
    let candidate = Candidate::discover_installed(&h).unwrap();
    let signal = AtomicUsize::new(0);
    let path = respond(
        &h,
        r#"
test "$1" = --candidate-root && test "$3" = direct-vmm && test "$4" = project && test "$6" = --json || exit 12
cd "$2"
test -z "${SOURCE-}" && test -z "${DEST-}" || exit 13
printf '%s\n' "$5" >> calls
cat > "request-$5"
case "$5" in
check) echo '{"eligible":true}' ;;
enroll) echo '{"enrolled":true}' ;;
up|ps) cat boot ;;
down) cat stopped ;;
exec) test -e interrupt && { echo '{'; exit 0; }; echo '{"service":"web","exit_code":0,"stdout_bytes":[],"stderr_bytes":[],"truncated":false}' ;;
*) exit 5 ;;
esac"#,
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
    let cmd = CLI
        .parse(
            &[
                "up",
                "-d",
                "--env",
                "qa",
                "--profile",
                "ui",
                "--path",
                p.root.to_str().unwrap(),
            ]
            .map(Into::into),
        )
        .unwrap();
    let doc = definition::settings(&p, &p.root).unwrap();
    assert!(matches!(
        authored::select(&cmd, &client, &doc),
        Some(authored::Decision::Fresh)
    ));
    let launch = Launch {
        candidate: &candidate,
        options: review::Options {
            overlay: Some(Some("qa".into())),
            profiles: Some(vec!["ui".into()]),
            ..review::tests::options(&p, h.parent().unwrap())
        },
        timeout_ms: 300_000,
        shared_source: true,
        tag_mode: None,
    };
    let mut store = Store::open(&p, &h, None, true).unwrap();
    let prior = launch.review(&client).unwrap();
    let pull = CLI
        .parse(&["pull", "--env", "qa", "--profile", "ui"].map(Into::into))
        .unwrap();
    assert!(matches!(
        authored::select(&pull, &client, &doc),
        Some(authored::Decision::Fresh)
    ));
    let names = pull::references(&p, &prior, &[]).unwrap();
    assert_eq!(names.len(), 1);
    assert_eq!(names[0].canonical(), "docker.io/library/busybox:1.37");
    let mut lock = store.acquire_for(&signal).unwrap();
    assert!(authored::select(&pull, &client, &doc).is_none());
    let start = Start {
        launch: &launch,
        client: &client,
        review: &prior,
        lock: &lock,
    };
    setup(&p, "selected");
    assert!(start.bind(&mut store, false).is_none());
    assert!(!h.join("calls").exists());
    let review = launch.review(&client).unwrap();
    let start = Start {
        launch: &launch,
        client: &client,
        review: &review,
        lock: &lock,
    };
    let Some(Admission::Fresh(run)) = start.bind(&mut store, true) else {
        panic!("fresh reservation expected")
    };
    assert_eq!(run.profiles, ["ui"]);
    assert_eq!(run.effective_env_name.as_deref(), Some("qa"));
    let owner = Lifetime::begin(&store, &run).unwrap();
    assert!(
        start
            .remember_authored_up(&registry, &cmd, &store, &doc)
            .is_none()
    );
    assert!(!registry.join("projects.json").exists());
    let mut ready = view();
    ready["services"] = json!(["web"]);
    ready["completed"] = json!([]);
    ready["containers"].as_array_mut().unwrap().truncate(1);
    ready["plan"] = json!(review.id);
    fs::write(h.join("boot"), ready.to_string()).unwrap();
    let (run, reply) = start.boot(&mut store, &run, &owner).unwrap();
    assert!(reply.ready());
    environment::record(&store, &lock, &run, &review.input).unwrap();
    start
        .remember_authored_up(&registry, &cmd, &store, &doc)
        .unwrap();
    lock.release().unwrap();
    let rows = observe();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["name"], "shop");
    assert_eq!(rows[0]["engine"], "native");
    let id = rows[0]["project_id"].as_str().unwrap();
    assert!(!id.is_empty());
    assert!(matches!(
        authored::select(&cmd, &client, &doc),
        Some(authored::Decision::Direct)
    ));
    let bytes = fs::read(h.join("request-check")).unwrap();
    let sent: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(sent.get("input").is_none());
    assert!(sent["authored"].get("normalized_file").is_none());
    assert!(sent["authored"]["environment"] == json!({"web":{"SOURCE":"selected"}}));
    let checked = direct_project::Request::read(&bytes[..], "check").unwrap();
    let policy = ImagePolicy::from_flags(&[]).unwrap();
    let result = direct_project::dispatch(&candidate, "check", &checked, &[], &policy).unwrap();
    assert_eq!(result["eligible"], crate::native::direct::host::pool());
    assert!(
        store
            .environment_record()
            .unwrap()
            .bytes()
            .unwrap()
            .windows(8)
            .all(|v| v != b"selected")
    );
    let active = crate::saved::EnvRecord::read(&p.dir, None).unwrap();
    let receipt = active.bytes().unwrap();
    assert!(crate::authored::valid_environment_record(receipt));
    let parsed: Value = serde_json::from_slice(receipt).unwrap();
    assert_eq!(
        parsed["selection"],
        json!({"overlay":"qa","profiles":["ui"]})
    );
    assert!(
        crate::saved::EnvRecord::read(&p.dir, Some("other"))
            .unwrap()
            .bytes()
            .is_none()
    );
    let exec = CLI
        .parse(&["exec", "web", "--", "true"].map(Into::into))
        .unwrap();
    let op = exec::Command::parse(&exec).unwrap();
    let Some(Reply::Exec(first)) = op.authored(&client, &store, &run) else {
        panic!("exec should succeed")
    };
    assert!(first.warning.is_none());
    let ps = CLI.parse(&["ps", "--json"].map(Into::into)).unwrap();
    let describe = || {
        environment::describe(
            &client,
            &store,
            &run,
            &ps,
            std::collections::HashSet::from(["web"]),
        )
        .unwrap()
    };
    assert!(!describe().stale);
    setup(&p, "{ref: 'op://fixture/source/field'}");
    let Some(Reply::ExternalInput(issue)) = op.authored(&client, &store, &run) else {
        panic!("winning external reference must refuse without dispatch");
    };
    assert!(issue.contains("SOURCE (op)"));
    assert!(!issue.contains("fixture") && !issue.contains("DEST") && !issue.contains("EXTRA"));
    assert_eq!(
        fs::read_to_string(h.join("calls")).unwrap(),
        "check\nenroll\nup\nexec\n"
    );
    setup(&p, "latest");
    let freshness = describe();
    assert_eq!(freshness.stale_services, ["web"]);
    assert_eq!(freshness.reason, Some("fingerprint_changed"));
    let Some(Reply::Exec(next)) = op.authored(&client, &store, &run) else {
        panic!("fresh exec should succeed")
    };
    assert!(
        next.warning
            .as_deref()
            .is_some_and(|text| text.starts_with("WARNING: Env for service \"web\""))
    );
    let wire: Value = serde_json::from_slice(&fs::read(h.join("request-exec")).unwrap()).unwrap();
    assert!(wire["environment"] == json!({"DEST":"latest","EXTRA":"latest"}));
    fs::write(h.join("interrupt"), b"").unwrap();
    assert!(op.authored(&client, &store, &run).is_none());
    assert_eq!(
        fs::read_to_string(h.join("calls")).unwrap(),
        "check\nenroll\nup\nexec\nexec\nexec\n"
    );

    let waits = json!([{"service":"web","waitMs":1250}]);
    let idle = json!({"phase":"idle","boot":null,"plan":null,"running":false,"ready":false,
        "services":["web"],"completed":[],"containers":[],"forwards":[],"routes":[],
        "graceful":true,"killTimeouts":waits});
    fs::write(h.join("stopped"), idle.to_string()).unwrap();
    owner.complete().unwrap();
    let stopped = state::down(&client, &mut store, &Default::default())
        .unwrap()
        .ok()
        .unwrap();
    let after = observe();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0]["project_id"], id);
    let sent: Value = serde_json::from_slice(&fs::read(h.join("request-down")).unwrap()).unwrap();
    assert_eq!(sent["timeout_ms"], 45_000);
    assert_eq!(stopped.graceful, Some(true));
    assert_eq!(
        serde_json::from_str::<Value>(&stopped.summary(true, 8.0)).unwrap(),
        json!({"backend":"native","status":"stopped","run":run.run,"dataPreserved":true,"killTimeouts":waits})
    );
    assert!(
        stopped
            .summary(false, 8.0)
            .contains("! kill timeout  web (1.3s) did not exit on its stop signal")
    );
    let again = state::down(&client, &mut store, &Default::default())
        .unwrap()
        .ok()
        .unwrap();
    assert!(again.kill_timeouts.is_empty());
    assert_eq!(
        fs::read_to_string(h.join("calls")).unwrap(),
        "check\nenroll\nup\nexec\nexec\nexec\nps\ndown\n"
    );
}

#[test]
fn default_and_retained_authored_selectors_share_a_plan_without_branch_aliasing() {
    let (_root, p, h) = fixture();
    fs::remove_file(p.dir.join("docker-compose.yml")).unwrap();
    let candidate = Candidate::discover_installed(&h).unwrap();
    let signal = AtomicUsize::new(0);
    let bad = CLI
        .parse(&["up", "-d", "--branch", "feature/QA"].map(Into::into))
        .unwrap();
    assert!(Instance::authored(&bad).is_none());
    let branch = "feature-qa";
    let cmd = CLI
        .parse(&["up", "-d", "--branch", branch].map(Into::into))
        .unwrap();
    assert_eq!(
        Instance::authored(&cmd).unwrap().branch.as_deref(),
        Some(branch)
    );
    for name in [None, Some("qa".to_owned())] {
        let mut doc =
            json!({"schema_version":1,"name":"shop","services":{"web":{"image":"busybox:1.37"}}});
        if let Some(ref overlay) = name {
            doc["environment"] = json!({"default_overlay":overlay});
            fs::write(
                p.dir.join("hack.env.qa.yaml"),
                "version: 1\nsecretsprovider: project_key\nvalues:\n  web: {SOURCE: sample}\n",
            )
            .unwrap();
        }
        fs::write(p.dir.join("hack.project.json"), doc.to_string()).unwrap();
        let mut options = review::tests::options(&p, h.parent().unwrap());
        options.branch = Some(branch);
        options.overlay = None;
        let first = options
            .review(&candidate, &signal)
            .expect("implicit launch");
        assert_eq!(first.input.name, name);
        options.overlay = Some(name.clone());
        options.profiles = Some(first.profiles.clone());
        let again = options
            .review(&candidate, &signal)
            .expect("retained launch");
        assert_eq!(first.id, again.id);
        assert!(first == again);
        options.branch = Some("feature-qb");
        let other = options.review(&candidate, &signal).expect("another branch");
        assert_ne!(first.namespace, other.namespace);
    }
}

#[path = "../../../../tests/direct_project/graph_input.rs"]
mod installed;

#[test]
fn first_install_reviews_the_real_fixture_before_enrolling_or_fetching_images() {
    first_install(false);
    first_install(true);
}
fn first_install(routed: bool) {
    let (_root, p, bin) = fixture();
    fs::remove_file(p.dir.join("docker-compose.yml")).unwrap();
    installed::write(&p.dir, routed);
    installed::select(&p.dir, "alpha");
    let home = bin.join("new-home");
    let binary = respond(
        &bin,
        r#"
case "$3/$4" in
    direct-vmm/prepare-home)
        mkdir -m 700 "$2"
        echo '{"prepared":true}' ;;
    direct-vmm/project)
        test "$5" = check
        cat > "$2/request"
        echo '{"eligible":true}' ;;
    *) exit 27 ;;
esac"#,
    );
    for tool in ["hack-vmm", "hack-vm-agent", "hack-image-store"] {
        fs::copy(&binary, bin.join(tool)).unwrap();
    }
    let signal = AtomicUsize::new(0);
    let client = Client {
        project: &p,
        branch: None,
        home: &home,
        binary: &binary,
        pin: RuntimeFile::executable(&binary, true).unwrap().0,
        signal: &signal,
        validate: &|| Some(()),
        authority: &|| Some(()),
    };
    let cmd = CLI
        .parse(
            &[
                "up",
                "-d",
                "--profile",
                "ui",
                "--json",
                "--path",
                p.root.to_str().unwrap(),
            ]
            .map(Into::into),
        )
        .unwrap();
    if routed {
        let file = p.dir.join("hack.project.json");
        let mut doc = definition::settings(&p, &p.root).unwrap();
        doc["tools"] = json!({"editor":{"bins":["fixture-only-editor"]}});
        doc["requires"] = json!({"local":{"tools":["editor"],"check":["false"],"login":["false"]}});
        for version in [None, Some("invalid"), Some("9999.0.0")] {
            if let Some(version) = version {
                doc["min_cli_version"] = json!(version);
            }
            fs::write(&file, doc.to_string()).unwrap();
            let selected = definition::settings(&p, &p.root).unwrap();
            assert!(matches!(
                authored::select(&cmd, &client, &selected),
                Some(authored::Decision::Other)
            ));
            assert!(!home.exists());
        }
        doc["min_cli_version"] = json!("0.0.0");
        for key in ["configs", "secrets"] {
            for value in [
                json!({}),
                json!({"config_file":{"file":"config.txt"}}),
                json!([]),
                json!(null),
            ] {
                doc[key] = value;
                fs::write(&file, doc.to_string()).unwrap();
                let selected = definition::settings(&p, &p.root).unwrap();
                assert!(matches!(
                    authored::select(&cmd, &client, &selected),
                    Some(authored::Decision::Other)
                ));
                assert!(!home.exists());
            }
            doc.as_object_mut().unwrap().remove(key);
        }
        fs::write(file, doc.to_string()).unwrap();
    }
    let def = definition::Definition::read(&cmd, &p).unwrap();
    assert!(matches!(
        authored::select(&cmd, &client, def.config()),
        Some(authored::Decision::Fresh)
    ));
    let restart = CLI
        .parse(
            &[
                "restart",
                "--json",
                "--profile",
                "ui",
                "--path",
                p.root.to_str().unwrap(),
            ]
            .map(Into::into),
        )
        .unwrap();
    let inspect_restart = || match authored::select(&restart, &client, def.config()) {
        Some(authored::Decision::InitialRestart(empty)) => Some(empty),
        _ => None,
    };
    let before = inspect_restart().expect("an absent runtime home permits an initial restart");
    before.check().unwrap();
    def.fresh(&client, None)
        .expect("authored startup timeout within the Native limit");
    let selectors = prepare::selectors(&cmd).unwrap();
    let graph = crate::config::GraphPlan::for_start(
        &p,
        None,
        selectors.profiles.as_deref().unwrap(),
        selectors.overlay,
        &signal,
    )
    .expect("preflight");
    assert!(!home.exists());
    prepare::home(&client).expect("prepare the first home");
    assert!(before.check().is_none());
    let installed = inspect_restart().expect("inspect the newly prepared home");
    installed.check().unwrap();
    let candidate = client.candidate().unwrap();
    let store = Store::open(&p, &home, None, true).unwrap();
    assert!(installed.check().is_none());
    let empty = inspect_restart().expect("no owner or generation in this store");
    let mut lock = store.acquire_for(&signal).unwrap();
    assert!(empty.check().is_none());
    assert!(inspect_restart().is_none());
    let mut launch = prepare::launch(
        &cmd,
        &client,
        def.name(),
        def.config(),
        bin.parent().unwrap(),
        None,
        &candidate,
    )
    .unwrap();
    if routed {
        launch.options.https = Some(18443);
    }
    assert_eq!(launch.timeout_ms, 180_000);
    let review = launch.review(&client).expect("review installed graph");
    assert_eq!(review.routes.contains_key("web"), routed);
    graph.check(&signal).unwrap();
    assert_eq!(review.profiles, ["ui"]);
    assert_eq!(review.input.name.as_deref(), Some("qa"));
    let start = Start {
        launch: &launch,
        client: &client,
        review: &review,
        lock: &lock,
    };
    assert!(
        start
            .eligible(&store, &start.proposal(&store, true).unwrap())
            .unwrap()
    );
    let bytes = fs::read(home.join("request")).unwrap();
    let req = direct_project::Request::read(&bytes[..], "check").unwrap();
    let result = direct_project::dispatch(
        &candidate,
        "check",
        &req,
        &[],
        &ImagePolicy::from_flags(&[]).unwrap(),
    )
    .unwrap();
    // Authored projects still need the pool's host. The check stays read-only.
    assert_eq!(result["eligible"], crate::native::direct::host::pool());
    assert!(!candidate.state_root.exists());
    installed::select(&p.dir, "beta");
    assert!(graph.check(&signal).is_none());
    assert!(start.current(&store).is_none());
    let changed = launch
        .review(&client)
        .expect("review the new managed values");
    installed::finite(&p.dir);
    if cfg!(direct_finite) {
        let finite = launch
            .review(&client)
            .expect("review installed finite hooks");
        assert_ne!(changed.id, finite.id);
        let hooks = authored::start_hooks(
            &client,
            &finite,
            std::time::Instant::now() + std::time::Duration::from_secs(60),
        )
        .unwrap();
        assert!(hooks.has_after() && hooks.has_stop());
        assert!(hooks.receipt(&signal).is_some());
    } else {
        assert!(launch.review(&client).is_none());
    }
    if !cfg!(direct_processes) || routed {
        let file = p.dir.join("hack.project.json");
        let mut doc: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        doc["host"] = json!({"processes":{"watch":{"command":{"shell":"exit 94"}}}});
        fs::write(file, doc.to_string()).unwrap();
        if cfg!(direct_processes) {
            let selectors = prepare::selectors(&cmd).unwrap();
            let plan = crate::config::GraphPlan::for_start(
                &p,
                None,
                selectors.profiles.as_deref().unwrap(),
                selectors.overlay,
                &signal,
            )
            .unwrap();
            assert!(plan.route.is_some() && !plan.plan.storage.is_empty());
            assert!(crate::compose::authored::hooks::direct::qualified(&plan));
        } else {
            assert!(launch.review(&client).is_none());
        }
        assert!(!candidate.state_root.exists());
    }
    assert!(!p.root.parent().unwrap().join("events").exists());
    lock.release().unwrap();
    assert!(store.run().is_none());
}

#[cfg(direct_finite)]
mod hooks;
#[cfg(direct_processes)]
mod processes;
mod recovery;
