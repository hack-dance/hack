//! The compiled service plan authorizes individual values, never a
//! checkout-wide environment. Decode the runtime frame at its receiver.
use super::*;
use crate::authored::environment::{Admission, Inputs};
use std::{io::Read, os::unix::net::UnixStream, sync::Arc};

const BASE: &str = "version: 1\nsecretsprovider: project_key\nvalues:\n  global: {SOURCE: base, COUNT: 001, EMPTY: '', DROP: old, FLAG: true}\n  web: {SOURCE: base-web, OVERRIDE: base}\n  other: {SIBLING: hidden}\n";
const OVERLAY: &str = "version: 1\nsecretsprovider: project_key\nvalues:\n  global: {SOURCE: overlay, DROP: null}\n  web: {SOURCE: overlay-web}\n";
const LOCAL: &str = "version: 1\nsecretsprovider: project_key\nvalues:\n  web: {SOURCE: '003'}\n";
// Independently computed by computeComposeEnvFingerprint on the four
// selected source keys COUNT, EMPTY, FLAG and SOURCE. Remaps are not keys.
const START: &str = "d6fb98d4ec2faecb324a794b4357678176c3943a7f94df6a538be2241a0046a7";
const WARNING: &str = "WARNING: Env for service \"web\" changed since it started; the running service still uses the env it started with. Run `hack restart` to apply the current env.";

pub(super) fn prepare(store: &Store, branch: Option<&str>) -> PathBuf {
    let project = json!({"schema_version":1,"name":"fixture","profiles":["ui"],"environment":{"default_overlay":"different"},
        "services":{"web":{"profiles":["ui"],"image":"web:1","environment":{
            "SOURCE":{"unset":true},"DEST":{"env_ref":"SOURCE"},"ALSO":{"env_ref":"SOURCE"},
            "OVERRIDE":{"literal":"public"},"DEFAULT":{"default":"public"}}},
            "other":{"image":"other:1"}}});
    fs::write(
        store.dir.join("hack.project.json"),
        serde_json::to_vec(&project).unwrap(),
    )
    .unwrap();
    for (name, text) in [("default", BASE), ("qa", OVERLAY), ("qa.local", LOCAL)] {
        write(
            &store.dir.join(format!("hack.env.{name}.yaml")),
            text.as_bytes(),
        );
    }
    let parent = store.dir.join(".internal/native-env-fingerprints");
    mkdir(&parent);
    let branch = serde_json::to_string(&branch).unwrap();
    let key = format!(r#"{{"owner":"authored","branch":{branch}}}"#);
    let path = parent.join(format!("{:x}.json", Hex(Sha256::digest(key))));
    let record = json!({"version":1,"owner":"authored","run":"a".repeat(32),
        "selection":{"overlay":"qa","profiles":["ui"]},
        "fingerprint":{"version":1,"salt":"1".repeat(32),"services":{"web":START}}});
    write(&path, &serde_json::to_vec(&record).unwrap());
    path
}

fn fixture() -> (Store, PathBuf) {
    let store = Store::new();
    store.save();
    write(&store.home.join("hack-native"), b"never execute");
    let record = prepare(&store, None);
    (store, record)
}

fn acquire(session: &mut Session, branch: Option<&str>) -> Option<Inputs> {
    match Inputs::acquire(session, branch, "web", &AtomicUsize::new(0))? {
        Admission::Ready(value) => Some(value),
        Admission::Unrecorded | Admission::External(_) => None,
    }
}

fn frame(inputs: &Inputs, session: &Session) -> Value {
    let receipt = session.saved.receipt.as_ref().unwrap();
    let plan = receipt.review().review_id();
    let run = session.saved.run.as_deref().unwrap();
    let (mut parent, mut child) = UnixStream::pair().unwrap();
    child
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let private = inputs.private.as_ref().expect("missing private frame");
    assert!(
        private
            .send_interactive(&mut parent, plan, run, "other", &AtomicUsize::new(0))
            .is_err()
    );
    private
        .send_interactive(&mut parent, plan, run, "web", &AtomicUsize::new(0))
        .unwrap();
    drop(parent);
    let mut data = Vec::new();
    child.read_to_end(&mut data).unwrap();
    assert_eq!(
        u32::from_be_bytes(data[..4].try_into().unwrap()) as usize,
        data.len() - 4
    );
    let decoded: Value = serde_json::from_slice(&data[4..]).unwrap();
    assert_eq!(
        decoded,
        json!({"version":1,"plan":plan,"run":run,"lifetime_seconds":75,"services":{"web":decoded["services"]["web"]}})
    );
    decoded["services"]["web"].clone()
}

#[test]
fn one_service_receives_each_destination_but_the_digest_counts_sources_once() {
    let (store, record) = fixture();
    let mut session = store.session();
    let inputs = acquire(&mut session, None).unwrap();
    assert_eq!(
        frame(&inputs, &session),
        json!({"ALSO":"003","DEST":"003","COUNT":"1","EMPTY":"","FLAG":"true"})
    );
    let session = Arc::new(session);
    let signals = QuitSignals::default();
    let warning = || environment::warning(&session, None, "web", &signals);
    assert_eq!(warning(), None);
    assert_eq!(
        environment::warning(&session, Some("sibling"), "web", &signals),
        None
    );
    fs::write(
        store.dir.join("hack.env.qa.local.yaml"),
        LOCAL.replace("003", "004"),
    )
    .unwrap();
    assert!(inputs.check(&store.project, &signals.status).is_none());
    assert_eq!(warning().as_deref(), Some(WARNING));
    let mut fresh = store.session();
    let updated = acquire(&mut fresh, None).unwrap();
    assert_eq!(frame(&updated, &fresh)["DEST"], "004");
    // An advisory write after dispatch cannot invalidate a confirmed exit.
    fs::write(&record, b"{}").unwrap();
    assert!(session.check().is_none());
    session.completed().unwrap();
    assert_eq!(warning(), None);
    assert!(acquire(&mut store.session(), None).is_none());
    // The Ready file is still authoritative.
    fs::write(&store.record, b"{}").unwrap();
    assert!(session.completed().is_none());
}

#[test]
fn explicit_base_and_unset_overlay_use_distinct_sources() {
    let (store, path) = fixture();
    write(
        &store.dir.join("hack.env.different.yaml"),
        OVERLAY.as_bytes(),
    );
    let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for (selection, expected) in [
        (json!({"profiles":["ui"],"overlay":null}), Some("base-web")),
        (json!({"profiles":["ui"]}), Some("overlay-web")),
        (json!({"profiles":["ui"],"overlay":"qa"}), Some("003")),
        (json!({"profiles":[],"overlay":"qa"}), None),
        (json!({"profiles":null}), None),
        (json!({"profiles":["ui"],"overlay":"QA"}), None),
        // A missing named overlay is a compiler warning. The base still applies.
        (
            json!({"profiles":["ui"],"overlay":"absent"}),
            Some("base-web"),
        ),
        (json!({"profiles":["ui"],"unknown":false}), None),
    ] {
        record["selection"] = selection;
        fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
        let mut session = store.session();
        let result = acquire(&mut session, None);
        assert_eq!(
            result.is_some(),
            expected.is_some(),
            "{:?}",
            record["selection"]
        );
        if let Some(expected) = expected {
            assert_eq!(frame(&result.unwrap(), &session)["DEST"], expected);
        }
    }
}

#[test]
fn late_inputs_cancel_before_send_and_unsafe_inputs_never_downgrade_to_empty() {
    for path in [
        "hack.local.json",
        "hack.env.local.yaml",
        "hack.env.qa.local.yaml",
        "hack.project.json",
        "hack.env.default.yaml",
    ] {
        let (store, _) = fixture();
        let mut session = store.session();
        let inputs = acquire(&mut session, None).unwrap();
        let clear = AtomicUsize::new(0);
        inputs.check(&store.project, &clear).unwrap();
        assert!(
            inputs
                .check(&store.project, &AtomicUsize::new(libc::SIGTERM as usize))
                .is_none()
        );
        fs::write(store.dir.join(path), b"malformed").unwrap();
        assert!(inputs.check(&store.project, &clear).is_none(), "{path}");
        assert!(acquire(&mut store.session(), None).is_none(), "{path}");
    }
    let (store, _) = fixture();
    let local = store.dir.join("hack.env.qa.local.yaml");
    for raw in [
        "{secure: synthetic}",
        "{ref: synthetic}",
        "null",
        "'unclosed",
        "\"\\0\"",
    ] {
        fs::write(&local, LOCAL.replace("'003'", raw)).unwrap();
        assert!(acquire(&mut store.session(), None).is_none(), "{raw}");
    }
    fs::write(&local, LOCAL.replace("003", &"a".repeat(17_000))).unwrap();
    assert!(acquire(&mut store.session(), None).is_none());
    fs::write(&local, LOCAL).unwrap();
    let doc = store.dir.join("hack.project.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&doc).unwrap()).unwrap();
    config["configs"] = json!({});
    fs::write(doc, serde_json::to_vec(&config).unwrap()).unwrap();
    assert!(acquire(&mut store.session(), None).is_none());
}

fn git(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .current_dir(dir)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "-c",
            "maintenance.auto=false",
            "-c",
            "gc.auto=0",
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.invalid",
        ])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "{args:?}");
}

fn run_worktree_cases(name: &str) -> bool {
    // Never change CI or slim settings in the test runner's other threads.
    const CHILD: &str = "HACK_TEST_SERVICE_WORKTREE";
    if std::env::var_os(CHILD).is_some() {
        return false;
    }
    let sandbox = Store::new();
    for ci in ["0", "true"] {
        let outcome = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("TMPDIR", std::env::temp_dir())
            .env("HOME", &sandbox.home)
            .env(CHILD, "1")
            .env("CI", ci)
            .output()
            .unwrap();
        assert!(outcome.status.success(), "{ci}: {outcome:?}");
        assert!(String::from_utf8_lossy(&outcome.stdout).contains("1 passed"));
    }
    true
}

pub(super) fn nested() -> (Store, Store) {
    let primary = Store::new();
    let base = &primary.project.root;
    git(base, &["init", "-q", "-b", "main"]);
    git(base, &["commit", "--allow-empty", "-qm", "fixture"]);
    let store = Store::checkout(None, |project| {
        let checkout = project.parent().unwrap().to_str().unwrap();
        git(base, &["worktree", "add", "-q", "-b", "topic", checkout]);
        mkdir(project);
    });
    let counterpart = base.join("work/.hack");
    mkdir(&base.join("work"));
    mkdir(&counterpart);
    let project = json!({"schema_version":1,"name":"fixture","worktree":{"inherit_local":true},
        "services":{"web":{"image":"web:1"}}});
    for dir in [&store.dir, &primary.dir, &counterpart] {
        fs::write(
            dir.join("hack.project.json"),
            serde_json::to_vec(&project).unwrap(),
        )
        .unwrap();
    }
    for dir in [&primary.dir, &counterpart] {
        write(&dir.join("hack.env.local.yaml"), LOCAL.as_bytes());
    }
    (store, primary)
}

#[test]
fn nested_unrecorded_run_uses_only_its_own_layers_and_pins_the_checkout() {
    if run_worktree_cases(
        "authored::tests::delivery::nested_unrecorded_run_uses_only_its_own_layers_and_pins_the_checkout",
    ) {
        return;
    }
    let (store, _primary) = nested();
    store.save();
    write(&store.home.join("hack-native"), b"never execute");
    let signal = AtomicUsize::new(0);
    let inputs = acquire(&mut store.session(), None).expect("no selection or nested layer");
    assert!(inputs.private.is_none());
    inputs.check(&store.project, &signal).unwrap();
    let cancelled = AtomicUsize::new(libc::SIGTERM as usize);
    assert!(inputs.check(&store.project, &cancelled).is_none());

    let marker = store.root.join(".git");
    fs::rename(&marker, store.root.join("original")).unwrap();
    assert!(inputs.check(&store.project, &signal).is_none());
    fs::rename(store.root.join("original"), &marker).unwrap();
    let inputs = acquire(&mut store.session(), None).unwrap();
    let original = fs::read(&marker).unwrap();
    fs::write(&marker, b"gitdir: ../missing\n").unwrap();
    assert!(inputs.check(&store.project, &signal).is_none());
    assert!(acquire(&mut store.session(), None).is_none());
    fs::write(&marker, original).unwrap();

    let inputs = acquire(&mut store.session(), None).unwrap();
    let admin =
        crate::worktree::git(&store.root, &["rev-parse", "--absolute-git-dir"], &signal).unwrap();
    let common = Path::new(admin.trim_end()).join("commondir");
    let original = fs::read(&common).unwrap();
    fs::write(&common, b"../missing\n").unwrap();
    assert!(inputs.check(&store.project, &signal).is_none());
    fs::write(&common, original).unwrap();

    let inputs = acquire(&mut store.session(), None).unwrap();
    let closer = store.project.root.join(".git");
    mkdir(&closer);
    assert!(inputs.check(&store.project, &signal).is_none());
    fs::remove_dir(closer).unwrap();

    let inputs = acquire(&mut store.session(), None).unwrap();
    write(&store.dir.join("hack.env.local.yaml"), b"do not open");
    assert!(inputs.check(&store.project, &signal).is_none());
    assert!(matches!(
        Inputs::acquire(&mut store.session(), None, "web", &signal),
        Some(Admission::Unrecorded)
    ));
}

#[test]
fn nested_submodule_checks_the_git_file_and_its_return_path() {
    // An absorbed submodule uses a Git file and a common directory with
    // core.worktree pointing back at the submodule, not a linked primary.
    let admin = Store::new();
    let store = Store::new();
    let dir = admin.root.join("module.git");
    git(
        &store.root,
        &["init", "-q", "--separate-git-dir", dir.to_str().unwrap()],
    );
    git(
        &store.root,
        &["config", "core.worktree", store.root.to_str().unwrap()],
    );
    store.save();
    write(&store.home.join("hack-native"), b"never execute");
    let ready = acquire(&mut store.session(), None).expect("verified submodule");
    assert!(ready.private.is_none());
    let signal = AtomicUsize::new(0);
    ready.check(&store.project, &signal).unwrap();
    git(&store.root, &["config", "--unset", "core.worktree"]);
    assert!(ready.check(&store.project, &signal).is_none());
    assert!(acquire(&mut store.session(), None).is_none());

    git(
        &store.root,
        &["config", "extensions.worktreeConfig", "true"],
    );
    git(
        &store.root,
        &[
            "config",
            "--worktree",
            "core.worktree",
            store.root.to_str().unwrap(),
        ],
    );
    let ready = acquire(&mut store.session(), None).expect("verified per-worktree return path");
    assert!(ready.private.is_none());
    ready.check(&store.project, &signal).unwrap();
    git(
        &store.root,
        &[
            "config",
            "--worktree",
            "core.worktree",
            admin.root.to_str().unwrap(),
        ],
    );
    assert!(ready.check(&store.project, &signal).is_none());
    assert!(acquire(&mut store.session(), None).is_none());
}

fn linked() -> (Store, PathBuf, PathBuf) {
    let store = Store::checkout(Some("topic"), |path| {
        let primary = path.with_file_name("primary");
        mkdir(&primary);
        git(&primary, &["init", "-q", "-b", "main"]);
        git(&primary, &["commit", "--allow-empty", "-qm", "fixture"]);
        git(
            &primary,
            &["worktree", "add", "-q", "-b", "topic", "../work"],
        );
    });
    store.save();
    write(&store.home.join("hack-native"), b"never execute");
    let record = prepare(&store, Some("topic"));
    let dir = store.root.join("primary/.hack");
    mkdir(&dir);
    fs::copy(
        store.dir.join("hack.project.json"),
        dir.join("hack.project.json"),
    )
    .unwrap();
    (store, dir, record)
}

#[test]
fn automatic_native_rechecks_linked_checkout_without_adopting_a_compose_store() {
    use crate::saved::no_compose_store;
    let (store, primary, _) = linked();
    let check = || no_compose_store(&store.project.root).is_some();
    assert!(check());
    let adoption = primary.join(".internal/legacy-compose-adoption-v1");
    fs::create_dir_all(&adoption).unwrap();
    assert!(!check());
    fs::remove_dir(&adoption).unwrap();
    assert!(check());
    let receipt = store.dir.join(".internal/native-compose");
    mkdir(&receipt);
    assert!(!check());
    fs::remove_dir(&receipt).unwrap();
    assert!(check());
    fs::write(store.project.root.join(".git"), b"gitdir: ../missing\n").unwrap();
    assert!(!check());
}

#[test]
fn inherited_inputs_keep_checkout_precedence_and_pin_primary_role() {
    if run_worktree_cases(
        "authored::tests::delivery::inherited_inputs_keep_checkout_precedence_and_pin_primary_role",
    ) {
        return;
    }
    let (store, primary, record) = linked();
    let branch = Some("topic");
    let path = primary.join("hack.env.local.yaml");
    let local = primary.join("hack.env.qa.local.yaml");
    let selected = || {
        let mut session = store.session_for(branch);
        let inputs = acquire(&mut session, branch).unwrap();
        let values = frame(&inputs, &session);
        (inputs, values)
    };
    let signal = AtomicUsize::new(0);
    let (prior, _) = selected();
    write(&path, BASE.replace("base-web", "primary").as_bytes());
    write(&local, LOCAL.replace("003", "primary-overlay").as_bytes());
    let inherits = std::env::var("CI").unwrap() == "0";
    assert_eq!(prior.check(&store.project, &signal).is_none(), inherits);
    let (inputs, values) = selected();
    assert_eq!(values["DEST"], "003");
    assert_eq!(values["ALSO"], "003");
    assert_eq!(values.get("DROP").is_some(), inherits);
    assert!(values.get("SIBLING").is_none());
    fs::remove_file(store.dir.join("hack.env.qa.local.yaml")).unwrap();
    assert!(inputs.check(&store.project, &signal).is_none());
    let (inputs, values) = selected();
    assert_eq!(
        values["DEST"],
        if inherits {
            "primary-overlay"
        } else {
            "overlay-web"
        }
    );
    git(
        primary.parent().unwrap(),
        &["add", ".hack/hack.env.local.yaml"],
    );
    assert_eq!(inputs.check(&store.project, &signal).is_none(), inherits);
    let (inputs, values) = selected();
    assert!(values.get("DROP").is_none());
    fs::write(&local, LOCAL.replace("003", "changed")).unwrap();
    assert_eq!(inputs.check(&store.project, &signal).is_none(), inherits);
    let source = store.dir.join("hack.project.json");
    let mut doc: Value = serde_json::from_slice(&fs::read(&source).unwrap()).unwrap();
    doc["worktree"] = json!({"inherit_local":false});
    fs::write(&source, serde_json::to_vec(&doc).unwrap()).unwrap();
    let (inputs, values) = selected();
    assert_eq!(values["DEST"], "overlay-web");
    fs::write(&local, b"invalid").unwrap();
    inputs.check(&store.project, &signal).unwrap();
    let mut session = store.session_for(branch);
    let _ = acquire(&mut session, branch).unwrap();
    fs::write(&record, b"{}").unwrap();
    assert!(session.check().is_none());
    // The only possible layer now lives in the primary. An invalid
    // overlay must be detected by name without opening it.
    fs::remove_file(record).unwrap();
    for name in ["default", "qa"] {
        fs::remove_file(store.dir.join(format!("hack.env.{name}.yaml"))).unwrap();
    }
    let unknown = || Inputs::acquire(&mut store.session_for(branch), branch, "web", &signal);
    let Some(Admission::Ready(empty)) = unknown() else {
        panic!("opt-out should omit the primary")
    };
    assert!(empty.private.is_none());
    doc["worktree"] = json!({"inherit_local":true});
    fs::write(&source, serde_json::to_vec(&doc).unwrap()).unwrap();
    assert_eq!(empty.check(&store.project, &signal).is_none(), inherits);
    assert_eq!(matches!(unknown(), Some(Admission::Unrecorded)), inherits);
    fs::remove_file(path).unwrap();
    assert_eq!(matches!(unknown(), Some(Admission::Unrecorded)), inherits);
    fs::remove_file(local).unwrap();
    for name in [
        "hack.env.Local.yaml",
        "hack.env.qa.Local.yaml",
        "HACK.ENV.LOCAL.YAML",
    ] {
        let path = primary.join(name);
        write(&path, b"invalid");
        assert_eq!(matches!(unknown(), Some(Admission::Unrecorded)), inherits);
        fs::remove_file(path).unwrap();
    }
    write(
        &primary.join("hack.env.qa.yaml"),
        b"never inherit tracked overlays",
    );
    assert!(matches!(unknown(), Some(Admission::Ready(_))));
    signal.store(130, Ordering::Relaxed);
    assert!(unknown().is_none());
}

#[test]
fn startup_delivers_only_sources_and_the_receiver_binds_the_published_fingerprint() {
    use hack_runtime_core::provider::{
        graph::native::selection, managed_environment::receive_native,
    };
    let store = Store::new();
    mkdir(&store.dir.join(".internal"));
    let path = prepare(&store, None);
    encrypted_overlay(&store);
    let file = store.dir.join("hack.project.json");
    let mut doc: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    for svc in ["other", "web"] {
        doc["services"][svc]["image"] = json!(format!("sha256:{}", "2".repeat(64)));
    }
    fs::write(&file, serde_json::to_vec(&doc).unwrap()).unwrap();
    let requested =
        environment::Requested::parse(&parse(&["up", "-d", "--profile", "ui", "--env", "qa"]))
            .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let signal = AtomicUsize::new(0);
    let mut launch = requested
        .start(&store.project, None, &store.runtime, deadline, &signal)
        .map(Result::unwrap)
        .unwrap()
        .resolve(&store.runtime, &Default::default())
        .unwrap();
    let mut owner = crate::saved::Admission::begin(
        &store.project,
        &store.home,
        None,
        &store.runtime,
        launch.run(),
        &signal,
    )
    .unwrap();
    let source = owner.source(launch.source(), &signal).unwrap();
    let reread = selection::Source::read(&source)
        .unwrap()
        .select(&store.runtime, deadline)
        .unwrap();
    assert_eq!(reread.review(), launch.review());
    owner.reserve(reread.review(), &signal).unwrap();
    let delivery = launch.delivery(&store.runtime, &signal).unwrap();
    assert!(launch.delivery(&store.runtime, &signal).is_none());
    let mut entry: Value = serde_json::from_slice(&delivery.fingerprint).unwrap();
    for (field, value) in [
        ("/run", json!("f".repeat(32))),
        ("/selection/overlay", json!("other")),
        ("/fingerprint/services", json!({})),
    ] {
        let prior = entry.pointer(field).unwrap().clone();
        *entry.pointer_mut(field).unwrap() = value;
        assert!(
            launch
                .accepts(&serde_json::to_vec(&entry).unwrap())
                .is_none()
        );
        *entry.pointer_mut(field).unwrap() = prior;
    }
    let (writer, reader) = UnixStream::pair().unwrap();
    let input = delivery.input.unwrap();
    let send = thread::spawn(move || input.send(writer, &AtomicUsize::new(0)));
    let got = receive_native(reader.into(), launch.review().review_id(), launch.run()).unwrap();
    send.join().unwrap().unwrap();
    let web = &got.values()["web"];
    assert_eq!(web["SOURCE"], "003");
    assert!(!web.contains_key("DEST") && !web.contains_key("ALSO") && !web.contains_key("SIBLING"));
    for bytes in [launch.source(), &delivery.fingerprint] {
        assert!(!String::from_utf8_lossy(bytes).contains("overlay-web"));
        assert!(!String::from_utf8_lossy(bytes).contains("hidden"));
        assert!(!String::from_utf8_lossy(bytes).contains("\"003\""));
    }
    let entry: Value = serde_json::from_slice(&delivery.fingerprint).unwrap();
    assert_eq!(
        entry["selection"],
        json!({"profiles":["ui"],"overlay":"qa"})
    );
    let salt = u128::from_str_radix(entry["fingerprint"]["salt"].as_str().unwrap(), 16)
        .unwrap()
        .to_be_bytes();
    assert_eq!(
        entry["fingerprint"]["services"]["web"],
        crate::compose::service_digest(&salt, web).unwrap()
    );
    fs::write(store.dir.join("hack.env.qa.local.yaml"), BASE).unwrap();
    assert!(launch.check(&store.runtime, &signal).is_none());
    assert!(launch.delivery(&store.runtime, &signal).is_none());
    assert_ne!(fs::read(&path).unwrap(), delivery.fingerprint);
    owner.remember(&delivery.fingerprint).unwrap();
    assert_eq!(fs::read(path).unwrap(), delivery.fingerprint);
}

#[test]
fn startup_resolves_the_selected_tags_before_reserving_or_sending_values() {
    use hack_runtime_core::provider::graph::native::selection;
    let store = Store::new();
    mkdir(&store.dir.join(".internal"));
    prepare(&store, None);
    let cmd = parse(&[
        "up",
        "--json",
        "--profile",
        "ui",
        "--env",
        "qa",
        "--offline",
    ]);
    let requested = environment::Requested::parse(&cmd).unwrap();
    let signal = AtomicUsize::new(0);
    let deadline = Instant::now() + Duration::from_secs(60);
    let review = || {
        requested
            .start(&store.project, None, &store.runtime, deadline, &signal)
            .map(Result::unwrap)
            .unwrap()
    };
    let id = format!("sha256:{}", "8".repeat(64));
    let mut pins = std::collections::BTreeMap::from([("web:1".to_owned(), id.clone())]);
    assert!(review().resolve(&store.runtime, &pins).is_none());
    pins.insert("other:1".to_owned(), id);
    let draft = review();
    let before = draft.review().clone();
    let mut launch = draft.resolve(&store.runtime, &pins).unwrap();
    assert_ne!(launch.review(), &before);
    assert!(
        launch
            .review()
            .compiler_identity()
            .image_pins_hash
            .is_some()
    );
    let mut admission = crate::saved::Admission::begin(
        &store.project,
        &store.home,
        None,
        &store.runtime,
        launch.run(),
        &signal,
    )
    .unwrap();
    let file = admission.source(launch.source(), &signal).unwrap();
    let selected = selection::Source::read(&file)
        .unwrap()
        .select(&store.runtime, deadline)
        .unwrap();
    assert_eq!(selected.review(), launch.review());
    fs::write(
        store.dir.join("hack.env.qa.local.yaml"),
        LOCAL.replace("003", "004").as_bytes(),
    )
    .unwrap();
    assert!(launch.delivery(&store.runtime, &signal).is_none());
    admission.withdraw().unwrap();
    assert!(!file.exists());
}

fn mounted(store: &Store) -> (Candidate, PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let path = store.dir.join("hack.project.json");
    let doc = json!({"schema_version":1,"name":"fixture",
        "storage":{"state":{"kind":"persistent","scope":"worktree"}},
        "services":{"web":{"image":"web:1","mounts":[{"storage":"state","target":"/var/lib/state","access":"read-write"}]}}});
    fs::write(path, serde_json::to_vec(&doc).unwrap()).unwrap();
    let mut candidate = Candidate::discover_installed(&store.home).unwrap();
    candidate.executable = store.home.join("hack-native");
    let file = store.home.join("hack-storage-root-witness");
    let manifest = store.home.join("native-storage-tool.json");
    // A header-only test fixture is admitted to the plan and never executed.
    let mut data = [0; 64];
    data[..6].copy_from_slice(b"\x7fELF\x02\x01");
    data[18] = 183;
    write(&file, &data);
    fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
    let doc = json!({"version":1,"kind":"native-storage-root-witness",
        "platform":"linux","architecture":"arm64","file":"hack-storage-root-witness",
        "bytes":data.len(),"sha256":format!("{:x}",Hex(Sha256::digest(data))),"sourceRevision":"3".repeat(40)});
    write(&manifest, &serde_json::to_vec(&doc).unwrap());
    (candidate, file, manifest)
}

#[test]
fn a_mounted_volume_pins_the_enrolled_witness_until_dispatch() {
    let store = Store::new();
    let (candidate, file, manifest) = mounted(&store);
    let cmd = parse(&["up", "-d"]);
    let req = environment::Requested::parse(&cmd).unwrap();
    let signal = AtomicUsize::new(0);
    let draft = || {
        req.start(
            &store.project,
            None,
            &candidate,
            Instant::now() + Duration::from_secs(60),
            &signal,
        )
        .map(Result::unwrap)
    };
    let start = draft().unwrap();
    let id = start.storage_identity().unwrap();
    assert_eq!(draft().unwrap().storage_identity(), Some(id));
    let pins = std::collections::BTreeMap::from([(
        "web:1".to_owned(),
        format!("sha256:{}", "7".repeat(64)),
    )]);
    let launch = start.resolve(&candidate, &pins).unwrap();
    let mut command = std::process::Command::new(&candidate.executable);
    launch.storage_args(&mut command);
    let args: Vec<_> = command.get_args().collect();
    assert_eq!(args.len(), 4);
    assert_eq!(args[0], "--storage-witness-tool");
    assert_eq!(args[1], file);
    assert_eq!(args[2], "--expect-storage-witness-tool");
    assert_eq!(
        args[3].to_str().unwrap(),
        format!("{:x}", Hex(Sha256::digest(fs::read(&file).unwrap())))
    );
    launch.check(&candidate, &signal).unwrap();
    let copy = manifest.with_extension("new");
    write(&copy, &fs::read(&manifest).unwrap());
    fs::rename(copy, manifest).unwrap();
    assert!(launch.check(&candidate, &signal).is_none());
    let next = draft().unwrap();
    assert_ne!(next.storage_identity(), Some(id));
    let mut bytes = fs::read(&file).unwrap();
    bytes[40] = 17;
    fs::write(&file, bytes).unwrap();
    assert!(next.check(&candidate, &signal).is_none());
    assert!(draft().is_none());
}

#[test]
fn an_unverified_storage_tool_never_reaches_image_or_pool_acquisition() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    for case in [
        "link",
        "hardlink",
        "architecture",
        "digest",
        "size",
        "extra",
        "revision",
        "mode",
        "executable",
        "missing",
        "directory",
    ] {
        let store = Store::new();
        let (candidate, file, manifest) = mounted(&store);
        let mut doc: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        match case {
            "link" => {
                let target = file.with_extension("other");
                fs::rename(&file, &target).unwrap();
                symlink(target, file).unwrap();
            }
            "hardlink" => fs::hard_link(&file, file.with_extension("other")).unwrap(),
            "architecture" => doc["architecture"] = json!("x86_64"),
            "digest" => doc["sha256"] = json!("0".repeat(64)),
            "size" => doc["bytes"] = json!(65),
            "extra" => doc["unrecognized"] = json!(false),
            "revision" => doc["sourceRevision"] = json!("not-a-commit"),
            "mode" => fs::set_permissions(&manifest, fs::Permissions::from_mode(0o620)).unwrap(),
            "executable" => fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap(),
            "missing" => fs::remove_file(&file).unwrap(),
            "directory" => {
                fs::set_permissions(&store.home, fs::Permissions::from_mode(0o755)).unwrap()
            }
            _ => unreachable!(),
        }
        fs::write(&manifest, serde_json::to_vec(&doc).unwrap()).unwrap();
        let cmd = parse(&["restart", "--json"]);
        let req = environment::Requested::parse(&cmd).unwrap();
        let signal = AtomicUsize::new(0);
        assert!(
            req.start(
                &store.project,
                None,
                &candidate,
                Instant::now() + Duration::from_secs(60),
                &signal
            )
            .is_none(),
            "{case}"
        );
    }
}

fn encrypted_overlay(store: &Store) -> PathBuf {
    use aes_gcm::{AeadInOut, Aes256Gcm, KeyInit, Nonce};
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).unwrap();
    let material = STANDARD.encode(bytes);
    let mut nonce = [0u8; 12];
    getrandom::fill(&mut nonce).unwrap();
    let mut body = b"003".to_vec();
    let cipher = Aes256Gcm::new_from_slice(&Sha256::digest(material.as_bytes())).unwrap();
    let tag = cipher
        .encrypt_inout_detached(&Nonce::from(nonce), b"", body.as_mut_slice().into())
        .unwrap();
    let encoded = format!(
        "v1:{}:{}:{}",
        STANDARD.encode(nonce),
        STANDARD.encode(tag),
        STANDARD.encode(body)
    );
    let path = store.project.root.join(".hack.secret.key");
    write(&path, material.as_bytes());
    fs::write(
        store.dir.join("hack.env.qa.local.yaml"),
        LOCAL.replace("'003'", &format!("{{secure: '{encoded}'}}")),
    )
    .unwrap();
    path
}
#[test]
fn encrypted_source_is_verified_before_remapping_and_rechecked_before_send() {
    let (store, _) = fixture();
    let path = encrypted_overlay(&store);
    let mut session = store.session();
    let inputs = acquire(&mut session, None).unwrap();
    let got = frame(&inputs, &session);
    assert_eq!(
        got,
        json!({"ALSO":"003","DEST":"003","COUNT":"1","EMPTY":"","FLAG":"true"})
    );
    let session = Arc::new(session);
    let signals = QuitSignals::default();
    assert_eq!(environment::warning(&session, None, "web", &signals), None);
    fs::write(path, b"unrelated synthetic input").unwrap();
    assert!(inputs.check(&store.project, &signals.status).is_none());
    assert!(acquire(&mut store.session(), None).is_none());
    assert_eq!(environment::warning(&session, None, "web", &signals), None);
}

#[test]
fn explicit_instance_is_part_of_the_startup_review_even_without_routes() {
    use hack_runtime_core::provider::graph::native::selection;
    let store = Store::new();
    mkdir(&store.dir.join(".internal"));
    let branch = Some("topic");
    prepare(&store, branch);
    let file = store.dir.join("hack.project.json");
    let mut doc: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    for svc in ["other", "web"] {
        doc["services"][svc]["image"] = json!(format!("sha256:{}", "2".repeat(64)));
    }
    fs::write(file, serde_json::to_vec(&doc).unwrap()).unwrap();
    let req = environment::Requested::parse(&parse(&[
        "up",
        "-d",
        "--profile",
        "ui",
        "--env",
        "qa",
        "--branch",
        "topic",
    ]))
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let signal = AtomicUsize::new(0);
    let draft = req
        .start(&store.project, branch, &store.runtime, deadline, &signal)
        .map(Result::unwrap)
        .expect("the frontend and runtime must review the same explicit instance");
    let launch = draft.resolve(&store.runtime, &Default::default()).unwrap();
    let mut owner = crate::saved::Admission::begin(
        &store.project,
        &store.home,
        branch,
        &store.runtime,
        launch.run(),
        &signal,
    )
    .unwrap();
    let source = owner.source(launch.source(), &signal).unwrap();
    let reread = selection::Source::read(&source)
        .unwrap()
        .select(&store.runtime, deadline)
        .unwrap();
    assert_eq!(reread.review(), launch.review());
}

#[test]
fn external_names_are_refused_before_any_key_or_runtime_request() {
    let (store, _) = fixture();
    let path = store.dir.join("hack.env.qa.local.yaml");
    let text = "version: 1\nsecretsprovider: project_key\nvalues:\n  global: {A: {ref: 'op://fixture/a/field'}, SEALED: {secure: unset}}\n  other: {B: {ref: 'vault2:hidden-path'}}\n  web: {SOURCE: {ref: 'op://fixture/source/field'}}\n  absent: {MISSING: {ref: 'future:hidden-path'}}\n";
    fs::write(&path, text).unwrap();
    let signal = AtomicUsize::new(0);
    let Some(Admission::External(msg)) =
        Inputs::acquire(&mut store.session(), None, "web", &signal)
    else {
        panic!("external input must refuse before key selection")
    };
    assert!(msg.contains("A (op), B (vault2), SOURCE (op)"));
    assert!(
        !msg.contains("fixture")
            && !msg.contains("hidden-path")
            && !msg.contains("SEALED")
            && !msg.contains("MISSING")
    );
    for op in ["up", "restart"] {
        let req = environment::Requested::parse(&parse(&[
            op,
            "--json",
            "--profile",
            "ui",
            "--env",
            "qa",
        ]))
        .unwrap();
        let result = req
            .start(
                &store.project,
                None,
                &store.runtime,
                Instant::now() + Duration::from_secs(60),
                &signal,
            )
            .unwrap();
        assert_eq!(result.err(), Some(msg.clone()));
    }
    // An overridden reference stays sensitive in its original file but does
    // not require a provider, even when the provider is unknown to this CLI.
    let base = store.dir.join("hack.env.default.yaml");
    fs::write(
        base,
        BASE.replace("base-web", "{ref: 'future:hidden-path'}"),
    )
    .unwrap();
    fs::write(path, LOCAL).unwrap();
    let mut session = store.session();
    let values = acquire(&mut session, None).unwrap();
    assert_eq!(frame(&values, &session)["DEST"], "003");
}
