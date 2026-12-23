use super::*;
use crate::cli::CLI;
use hack_runtime_core::{Hex, provider::native_input};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs::{DirBuilder, OpenOptions},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::PathBuf,
    sync::atomic::AtomicUsize,
};

pub(super) fn parse(args: &[&str]) -> Invocation {
    CLI.parse(&args.iter().map(Into::into).collect::<Vec<_>>())
        .unwrap()
}

#[test]
fn provider_observation_never_dispatches_on_cancel_or_waits_for_a_stalled_read() {
    let cancelled = AtomicUsize::new(libc::SIGHUP as usize);
    let (start, started) = mpsc::channel();
    assert_eq!(
        bounded_read(&cancelled, Duration::from_secs(3), move || start
            .send(())
            .unwrap()),
        None
    );
    assert_eq!(
        started.recv_timeout(Duration::from_secs(3)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
    let clear = AtomicUsize::new(0);
    assert_eq!(
        bounded_read(&clear, Duration::from_secs(3), || 42),
        Some(42)
    );
    let (release, wait) = mpsc::channel::<()>();
    let (sent, done) = mpsc::channel();
    let held = bounded_read(&clear, Duration::from_millis(10), move || {
        wait.recv_timeout(Duration::from_secs(3)).unwrap();
        sent.send(()).unwrap();
    });
    assert!(held.is_none());
    release.send(()).unwrap();
    done.recv_timeout(Duration::from_secs(3)).unwrap();
}

#[test]
fn authored_timeout_checks_the_host_range_before_the_native_limit() {
    let parsed = |s: &str| startup_budget(Some(std::ffi::OsStr::new(s)));
    assert_eq!(startup_budget(None), Ok(Duration::from_secs(90)));
    assert_eq!(parsed("0001000"), Ok(Duration::from_secs(1)));
    assert_eq!(parsed("300000"), Ok(Duration::from_secs(300)));
    for value in [
        "",
        "999",
        "+1000",
        " 1000",
        "1e3",
        "3600001",
        "18446744073709551616",
    ] {
        assert!(
            parsed(value)
                .unwrap_err()
                .starts_with("Compose startup timeout")
        );
    }
    for value in ["300001", "3600000"] {
        assert!(
            parsed(value)
                .unwrap_err()
                .starts_with("Native authored startup")
        );
    }
}

#[test]
fn finite_logs_never_observe_a_follow_or_another_contract() {
    assert_eq!(
        Request::parse(
            &parse(&["ps", "--timings", "--timings-file", "out", "--json"]),
            false
        ),
        Some(Request::Status)
    );
    let logs = Request::Logs {
        service: "web".into(),
        tail: 200,
    };
    assert_eq!(
        Request::parse(&parse(&["logs", "web"]), false),
        Some(logs.clone())
    );
    assert_eq!(
        Request::parse(&parse(&["logs", "--no-follow", "web"]), true),
        Some(logs)
    );
    assert_eq!(
        Request::parse(
            &parse(&["logs", "web", "--tail", "2.5e1", "--json", "--branch", "b"]),
            false
        ),
        Some(Request::Logs {
            service: "web".into(),
            tail: 25
        })
    );
    assert_eq!(
        Request::parse(&parse(&["--no-interactive", "logs", "web"]), true),
        Some(Request::Logs {
            service: "web".into(),
            tail: 200
        })
    );
    assert_eq!(Request::parse(&parse(&["logs", "web"]), true), None);
    for args in [
        &["ps", "--copies"][..],
        &["ps", "--profile", "api"],
        &["ps", "--timings", "--copies"],
        &["logs", "--follow", "web"],
        &["logs", "--timestamps", "web"],
        &["logs", "--tail", "0", "web"],
        &["logs", "--tail", "0.5", "web"],
        &["logs", "--since", "1m", "web"],
        &["logs", "--tail", "1001", "web"],
        &["logs", "--loki", "web"],
        &["logs"],
        &["logs", "a/b"],
    ] {
        assert_eq!(Request::parse(&parse(args), false), None, "{args:?}");
    }
}

pub(super) fn mkdir(path: &Path) {
    DirBuilder::new().mode(0o700).create(path).unwrap();
}
pub(super) fn write(path: &Path, bytes: &[u8]) {
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .unwrap()
        .write_all(bytes)
        .unwrap();
}

pub(super) struct Store {
    root: PathBuf,
    home: PathBuf,
    pub(super) dir: PathBuf,
    pub(super) record: PathBuf,
    project: Project,
    runtime: Candidate,
    pub(super) wire: Value,
}
impl Drop for Store {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
impl Store {
    pub(super) fn fresh_admission(&self) -> Option<crate::saved::Admission> {
        crate::saved::Admission::begin(
            &self.project,
            &self.home,
            None,
            &self.runtime,
            &"a".repeat(32),
            &AtomicUsize::new(0),
        )
    }
    pub(super) fn new() -> Self {
        Self::for_branch(None)
    }
    fn for_branch(branch: Option<&str>) -> Self {
        Self::checkout(branch, mkdir)
    }
    fn checkout(branch: Option<&str>, create: impl FnOnce(&Path)) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "h-saved-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        mkdir(&root);
        let home = root.join("runtime");
        let parent = root;
        let root = parent.join("work");
        create(&root);
        let dir = root.join(".hack");
        mkdir(&dir);
        mkdir(&home);
        write(&dir.join("hack.project.json"), b"invalid after startup");
        let project = Project::select(&parse(&["ps", "--path", root.to_str().unwrap()])).unwrap();
        let runtime = Candidate::discover_installed(&home).unwrap();
        let namespace = runtime.plan_with_branch(&root, branch).unwrap().namespace;
        let container = "2".repeat(64);
        let run = "a".repeat(32);
        let image = format!("sha256:{}", "3".repeat(64));
        let request = json!({
            "request_version":1,
            "project":json!({"schema_version":1,"name":"fixture","services":{"web":{"image":image}}}).to_string(),
            "env_metadata":{"metadata_version":1,"overlay":null,"overlay_exists":false,
                "workloads":{"web":{}},"inactive_scopes":[]}
        });
        let review = native_input::review(
            &serde_json::to_vec(&request).unwrap(),
            &[],
            native_input::Scope {
                namespace: &namespace,
                run: &run,
            },
        )
        .unwrap();
        let scope = json!({
            "projectRoot":root, "projectDir": dir, "nativeHome":home, "branch":branch,
            "directories":([&root, &dir, &home]).map(|path|{
                let m = path.metadata().unwrap();
                json!({"dev":m.dev(),"ino":m.ino()})
            })
        });
        let receipt = json!({
            "version":2, "kind":"native-graph-runtime", "owner":"e".repeat(32),
            "boot":"00000000-0000-0000-0000-000000000001", "review":review,
            "phase":"ready-observed", "readiness":{"web":"started"},
            "resources":{
                "network:default":{"kind":"network","key":"default","name":format!("hkn-{run}-network-0"),
                    "id":"1".repeat(64),"image":null,"phase":"created","outbound":true},
                "container:web":{"kind":"container","key":"web","name":format!("hkn-{run}-container-0"),
                    "id":container,"image":image,"phase":"started","networks":["default"]}
            },
        });
        let wire = json!({"scope":scope,"record":{"version":2,"kind":"native-authored-project-run","receipt":receipt,"detached":true}});
        let store = dir.join(".internal/native-authored-runs");
        let record = store.join(format!(
            "{:x}.json",
            Hex(Sha256::digest(serde_json::to_vec(&branch).unwrap()))
        ));
        Self {
            root: parent,
            home,
            dir,
            record,
            project,
            runtime,
            wire,
        }
    }

    pub(super) fn save(&self) {
        let dir = self.record.parent().unwrap();
        mkdir(dir.parent().unwrap());
        mkdir(dir);
        write(&dir.join(".gitignore"), b"*\n");
        write(&self.record, &serde_json::to_vec(&self.wire).unwrap());
    }
    pub(super) fn select(&self) -> Option<Selection> {
        Selection::read(&self.project, &self.home, None, &self.runtime)
    }
    pub(super) fn reply(&self, outcome: Value) -> Value {
        let review = &self.wire["record"]["receipt"]["review"];
        json!({"version":2,"kind":"native-graph-control-reply",
            "run":review["provenance"]["run"], "review":review["review_id"], "result":outcome})
    }
}

#[test]
fn saved_identity_survives_a_request_only_with_the_same_incarnation() {
    let f = Store::new();
    assert!(no_native_state(&f.dir));
    let absent = f.select().unwrap();
    assert!(absent.receipt.is_none());
    f.save();
    assert!(!no_native_state(&f.dir));
    assert!(absent.check().is_none());
    let saved = f.select().unwrap();
    assert_eq!(saved.run, Some("a".repeat(32)));
    assert!(saved.detached);
    let branch = Selection::read(&f.project, &f.home, Some("another"), &f.runtime).unwrap();
    assert!(branch.receipt.is_none());
    fs::rename(&f.record, f.record.with_extension("old")).unwrap();
    write(&f.record, &serde_json::to_vec(&f.wire).unwrap());
    assert!(saved.check().is_none());
    let next = f.select().unwrap();
    write(&next.prefix.with_extension("lock"), b"lock");
    assert!(next.check().is_none());
    assert!(f.select().is_none());
}

#[test]
fn scope_links_recovery_and_replaced_contents_refuse_before_rpc() {
    for key in ["branch", "nativeHome", "directories"] {
        let mut f = Store::new();
        f.wire["scope"][key] = json!("different");
        f.save();
        assert!(f.select().is_none(), "{key}");
    }
    let f = Store::new();
    f.save();
    let saved = f.select().unwrap();
    fs::hard_link(&f.record, f.record.with_extension("alias")).unwrap();
    assert!(saved.check().is_none());
    assert!(f.select().is_none());
    let f = Store::new();
    f.save();
    let saved = f.select().unwrap();
    write(
        &saved.prefix.with_extension("json.recovery.json.pending"),
        b"pending",
    );
    assert!(saved.check().is_none());
    assert!(f.select().is_none());
    let f = Store::new();
    f.save();
    let saved = f.select().unwrap();
    fs::write(&f.record, b"{}").unwrap();
    assert!(saved.check().is_none());
    assert!(f.select().is_none());
}

#[test]
fn status_only_exposes_fresh_exact_member_observations() {
    let f = Store::new();
    f.save();
    let selection = f.select().unwrap();
    let ready = selection.receipt.as_ref().unwrap();
    let run = selection.run.as_ref().unwrap();
    let observed = |value| parsed(&Request::Status, run, ready, value);
    let reply = f.reply(json!({"outcome":"observed","snapshot":{
        "receipt":ready, "observations":{"web":{"state":"running","health":"healthy"}}
    }}));
    let Some(Report::Status(status)) = observed(reply.clone()) else {
        panic!("expected observed status");
    };
    assert_eq!(
        serde_json::to_value(&status).unwrap(),
        json!({
            "backend":"native","status":"observed","run":run,"phase":"ready-observed",
            "items":[{"service":"web","container":"2".repeat(64),"state":"running","health":"healthy","exitCode":null}]
        })
    );
    for value in [
        json!({}),
        json!({"missing":null}),
        json!({"web":null,"api":null}),
        json!({"web":{"state":"running","health":"unverified"}}),
    ] {
        let mut other = reply.clone();
        other["result"]["snapshot"]["observations"] = value;
        assert!(observed(other).is_none());
    }
    let mut changed = reply.clone();
    changed["result"]["snapshot"]["receipt"]["resources"]["container:web"]["id"] =
        json!("c".repeat(64));
    assert!(observed(changed).is_none());
    let mut changed = reply;
    changed["review"] = json!("c".repeat(64));
    assert!(observed(changed).is_none());
}

#[test]
fn logs_are_bound_to_the_owner_member_and_escaped_byte_budget() {
    let f = Store::new();
    f.save();
    let selection = f.select().unwrap();
    let ready = selection.receipt.as_ref().unwrap();
    let run = selection.run.as_ref().unwrap();
    let request = Request::Logs {
        service: "web".into(),
        tail: 1,
    };
    let parse = |value| parsed(&request, run, ready, value);
    let reply = f.reply(
        json!({"outcome":"logs","logs":{"receipt":ready,"service":"web",
        "container":"2".repeat(64),"stdout":"last","stderr":"warning\n","truncated":true}}),
    );
    let Some(Report::Logs(logs)) = parse(reply.clone()) else {
        panic!("expected logs");
    };
    assert_eq!(logs.stdout, "last");
    assert_eq!(logs.stderr, "warning\n");
    assert!(logs.truncated);
    for (key, value) in [
        ("service", json!("db")),
        ("container", json!("f".repeat(64))),
        ("stdout", json!("\n".repeat(8193))),
        ("stderr", json!("\0".repeat(8192))),
    ] {
        let mut changed = reply.clone();
        changed["result"]["logs"][key] = value;
        assert!(parse(changed).is_none());
    }
}

#[test]
fn the_candidate_default_leaves_all_compose_and_ambiguous_state_to_inventory() {
    use crate::saved::no_compose_store;
    let f = Store::new();
    assert!(no_compose_store(&f.project.root).is_some());
    f.save();
    assert!(no_compose_store(&f.project.root).is_some());
    let internal = f.dir.join(".internal");
    for name in ["native-compose", "legacy-compose-adoption-v1"] {
        let path = internal.join(name);
        mkdir(&path);
        assert!(no_compose_store(&f.project.root).is_none(), "{name}");
        fs::remove_dir(path).unwrap();
    }
    std::os::unix::fs::symlink("missing", internal.join("native-compose")).unwrap();
    assert!(no_compose_store(&f.project.root).is_none());
}

impl Store {
    fn session(&self) -> Session {
        self.session_for(None)
    }
    fn session_for(&self, branch: Option<&str>) -> Session {
        let mut candidate = Candidate::discover_installed(&self.home).unwrap();
        candidate.executable = self.home.join("hack-native");
        Session {
            binary: RuntimeFile::open(&candidate.executable).unwrap(),
            project: Project::select(&parse(&[
                "ps",
                "--path",
                self.project.root.to_str().unwrap(),
            ]))
            .unwrap(),
            saved: Selection::read(&self.project, &self.home, branch, &candidate).unwrap(),
            candidate,
        }
    }
}

#[test]
fn replacing_or_rewriting_the_selected_runtime_invalidates_the_session() {
    let store = Store::new();
    store.save();
    let path = store.home.join("hack-native");
    write(&path, b"first");
    let session = store.session();
    session.check().unwrap();
    fs::write(&path, b"different").unwrap();
    assert!(session.check().is_none());
    let session = store.session();
    fs::rename(&path, path.with_extension("old")).unwrap();
    write(&path, b"different");
    assert!(session.check().is_none());
}

#[test]
fn an_enclosing_worktree_can_inherit_managed_inputs() {
    let store = Store::new();
    store.save();
    write(&store.home.join("hack-native"), b"binary");
    let mut session = store.session();
    let environment::Admission::Ready(inputs) =
        environment::Inputs::acquire(&mut session, None, "web", &AtomicUsize::new(0)).unwrap()
    else {
        panic!("unexpected refusal")
    };
    write(
        &store.root.join(".git"),
        b"gitdir: ../primary/.git/worktrees/other\n",
    );
    assert!(inputs.check(&store.project, &AtomicUsize::new(0)).is_none());
    assert!(
        environment::Inputs::acquire(&mut store.session(), None, "web", &AtomicUsize::new(0))
            .is_none()
    );
}

#[test]
fn no_private_wire_requires_the_same_run_selection_and_empty_managed_inputs() {
    let store = Store::new();
    store.save();
    write(&store.home.join("hack-native"), b"binary");
    let mut session = store.session();
    let environment::Admission::Ready(missing) =
        environment::Inputs::acquire(&mut session, None, "web", &AtomicUsize::new(0)).unwrap()
    else {
        panic!("unexpected refusal")
    };
    missing.check(&store.project, &AtomicUsize::new(0)).unwrap();
    let parent = store.dir.join(".internal/native-env-fingerprints");
    mkdir(&parent);
    assert!(session.check().is_none());
    // Independently computed by the TypeScript writer, including the key
    // order in the path and the zero byte before the HMAC payload.
    let file = parent.join("896b549e03e38481d584860b6394de698b0e3d3a5eaa6494e95ee9e31bbf83bf.json");
    let mut entry = json!({
        "version":1,"run":"a".repeat(32),"owner":"authored","selection":{},
        "fingerprint":{"version":1,"salt":"0123456789abcdef0123456789abcdef",
            "services":{"web":"2751526a6eabf60ece6ce4e2acefa53fa55200a1d32d59615844d347d95ac329"}}
    });
    write(&file, &serde_json::to_vec(&entry).unwrap());
    assert!(
        environment::Inputs::acquire(&mut store.session(), None, "web", &AtomicUsize::new(0))
            .is_none()
    );
    let source = store.dir.join("hack.project.json");
    fs::write(&source, serde_json::to_vec(&json!({
        "schema_version":1,"name":"fixture","services":{"web":{"image":format!("sha256:{}", "3".repeat(64))}}
    })).unwrap()).unwrap();
    let mut current = store.session();
    let environment::Admission::Ready(admitted) =
        environment::Inputs::acquire(&mut current, None, "web", &AtomicUsize::new(0)).unwrap()
    else {
        panic!("unexpected refusal")
    };
    current.check().unwrap();
    assert!(admitted.private.is_none());
    admitted
        .check(&store.project, &AtomicUsize::new(0))
        .unwrap();
    entry["selection"] = json!({"profiles":["non-default"]});
    fs::write(&file, serde_json::to_vec(&entry).unwrap()).unwrap();
    assert!(current.check().is_none());
    assert!(
        environment::Inputs::acquire(&mut store.session(), None, "web", &AtomicUsize::new(0))
            .is_none()
    );
    entry["selection"] = json!({});
    entry["fingerprint"]["services"]["web"] = json!("0".repeat(64));
    fs::write(&file, serde_json::to_vec(&entry).unwrap()).unwrap();
    let mut changed = store.session();
    let environment::Admission::Ready(empty) =
        environment::Inputs::acquire(&mut changed, None, "web", &AtomicUsize::new(0)).unwrap()
    else {
        panic!("current selection")
    };
    assert!(empty.private.is_none());
    let changed = std::sync::Arc::new(changed);
    let warning = environment::warning(&changed, None, "web", &QuitSignals::default()).unwrap();
    assert_eq!(
        warning,
        "WARNING: Env for service \"web\" changed since it started; the running service still uses the env it started with. Run `hack restart` to apply the current env."
    );
    fs::remove_file(&file).unwrap();
    assert!(changed.check().is_none());
    changed.completed().unwrap();
    assert!(environment::warning(&changed, None, "web", &QuitSignals::default()).is_none());
    write(&store.dir.join("hack.env.default.yaml"), b"");
    assert!(
        admitted
            .check(&store.project, &AtomicUsize::new(0))
            .is_none()
    );
    assert!(matches!(
        environment::Inputs::acquire(&mut store.session(), None, "web", &AtomicUsize::new(0)),
        Some(environment::Admission::Unrecorded)
    ));
}

#[test]
fn restart_notice_is_advisory_private_bounded_and_specific_to_the_branch() {
    let store = Store::new();
    let dir = store.home.join("log-restart-notices");
    mkdir(&dir);
    let root = &store.project.root;
    let digest = Hex(Sha256::digest(format!(r#"["{}","api"]"#, root.display())));
    let file = dir.join(format!("{digest:x}.json"));
    let active = |branch, when| crate::saved::log_restart_pending(&store.home, root, branch, when);
    let data = br#"{"version":1,"createdAt":1500,"expiresAt":31500,"token":"fixture"}"#;
    write(&file, data);
    assert!(active(Some("api"), 1500));
    assert!(!active(Some("api"), 1499));
    assert!(!active(Some("api"), 31500));
    assert!(!active(None, 2500));
    assert!(!active(Some("other"), 2500));
    fs::write(&file, br#"{"version":1,"createdAt":0,"expiresAt":330001}"#).unwrap();
    assert!(!active(Some("api"), 1500));
    fs::remove_file(&file).unwrap();
    let other = dir.join("other.json");
    write(&other, data);
    std::os::unix::fs::symlink(&other, &file).unwrap();
    assert!(!active(Some("api"), 1500));
}

mod delivery;
mod interactive;
#[cfg(direct_authored)]
mod recovery;
mod routes;
mod selection;

#[test]
fn pending_requires_the_selected_intent_without_a_ready_receipt_or_recovery() {
    let f = Store::new();
    let inspect = || Selection::inspect(&f.project, &f.home, None, &f.runtime);
    let initial = inspect().unwrap();
    assert!(!initial.pending() && initial.run.is_none());
    let dir = f.record.parent().unwrap();
    mkdir(dir.parent().unwrap());
    mkdir(dir);
    write(&dir.join(".gitignore"), b"*\n");
    let start = f.record.with_extension("start.json");
    let scope = &f.wire["scope"];
    let review: native_input::Review =
        serde_json::from_value(f.wire["record"]["receipt"]["review"].clone()).unwrap();
    // Match the TypeScript writer's field order without changing the
    // process-wide serde_json map representation.
    let text = format!(
        r#"{{"scope":{{"projectRoot":{},"projectDir":{},"nativeHome":{},"branch":null,"directories":{}}},"record":{{"version":2,"kind":"native-authored-project-start","review":{}}}}}"#,
        scope["projectRoot"],
        scope["projectDir"],
        scope["nativeHome"],
        scope["directories"],
        serde_json::to_string(&review).unwrap()
    );
    write(&start, text.as_bytes());
    assert!(initial.check().is_none());
    let pending = inspect().unwrap();
    assert!(pending.pending() && pending.run.is_none() && pending.receipt.is_none());
    assert!(
        f.select().is_none(),
        "the launch reader must decline a pending start"
    );
    let different = Selection::inspect(&f.project, &f.home, Some("another"), &f.runtime).unwrap();
    assert!(!different.pending() && different.receipt.is_none());
    let admission = f.record.with_extension("admission.lock");
    write(&admission, b"busy");
    assert!(inspect().unwrap().pending());
    let recovery = f.record.with_extension("admission.recovery");
    write(&recovery, b"retained");
    assert!(pending.check().is_none() && inspect().is_none());
    fs::remove_file(&recovery).unwrap();
    for bad in [
        text.replace(review.review_id(), &"0".repeat(64)),
        text.replace("\"branch\":null", "\"branch\":\"other\""),
        text.replace("\"version\":2", "\"version\":1"),
        text.replace("native-authored-project-start", "other"),
        text.replace("\"review\":", "\"extra\":1,\"review\":"),
    ] {
        assert_ne!(bad, text);
        fs::write(&start, bad).unwrap();
        assert!(inspect().is_none());
    }
    fs::write(&start, &text).unwrap();
    let held = inspect().unwrap();
    fs::rename(&start, dir.join("prior")).unwrap();
    write(&start, text.as_bytes());
    assert!(held.check().is_none());
    let held = inspect().unwrap();
    write(&f.record, &serde_json::to_vec(&f.wire).unwrap());
    assert!(held.check().is_none());
    let ready = f.select().unwrap();
    assert!(ready.receipt.is_some() && !ready.pending());
    fs::remove_file(&f.record).unwrap();
    fs::remove_file(&start).unwrap();
    assert!(
        inspect().is_none(),
        "an admission alone cannot prove absence"
    );
    fs::remove_file(admission).unwrap();
    assert!(!inspect().unwrap().pending());
}

#[test]
fn a_fresh_admission_is_interoperable_and_cannot_retire_on_a_status_reply() {
    use crate::saved::Admission;
    let f = Store::new();
    let signal = AtomicUsize::new(0);
    let run = "a".repeat(32);
    let begin = || Admission::begin(&f.project, &f.home, None, &f.runtime, &run, &signal);
    let mut held = begin().unwrap();
    assert!(begin().is_none());
    let path = held.source(b"{}", &signal).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    assert!(f.select().is_none());
    let ready: Receipt = serde_json::from_value(f.wire["record"]["receipt"].clone()).unwrap();
    assert!(held.ready(&ready, true, &signal, || Some(())).is_none());
    held.reserve(ready.review(), &signal).unwrap();
    assert!(held.withdraw().is_none());
    assert!(
        Selection::inspect(&f.project, &f.home, None, &f.runtime)
            .unwrap()
            .pending()
    );
    assert!(held.ready(&ready, true, &signal, || None).is_none());
    assert!(!f.record.exists());
    held.ready(&ready, true, &signal, || Some(())).unwrap();
    let saved = f.select().unwrap();
    assert_eq!(saved.run.as_deref(), Some(run.as_str()));
    assert!(saved.detached);
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&f.record).unwrap()).unwrap(),
        f.wire
    );
    assert!(held.retire(&f.runtime, None, &ready, |_| None).is_none());
    let owner = f.record.with_extension("admission.lock").join("owner");
    let previous = fs::read(&owner).unwrap();
    assert!(held.release().is_none());
    assert_eq!(fs::read(&owner).unwrap(), previous);
    assert!(f.record.is_file());
    assert!(begin().is_none());
}

#[test]
fn withdrawing_an_unreserved_start_preserves_competing_evidence() {
    use crate::saved::Admission;
    let f = Store::new();
    let signal = AtomicUsize::new(0);
    let run = "b".repeat(32);
    let begin = || Admission::begin(&f.project, &f.home, None, &f.runtime, &run, &signal);
    let mut owner = begin().unwrap();
    let path = owner.source(b"{}", &signal).unwrap();
    owner.withdraw().unwrap();
    owner.release().unwrap();
    assert!(!path.exists());
    let mut next = begin().unwrap();
    next.source(b"{}", &signal).unwrap();
    fs::rename(&path, path.with_extension("previous")).unwrap();
    write(&path, b"{}");
    assert!(next.withdraw().is_none());
    drop(next);
    assert_eq!(fs::read(&path).unwrap(), b"{}");
    let recovery = f.record.with_extension("admission.recovery");
    write(&recovery, b"pending");
    assert!(begin().is_none());
    assert_eq!(fs::read(&recovery).unwrap(), b"pending");
}

#[test]
fn reissued_admission_lock_is_never_removed_on_drop() {
    let f = Store::new();
    let signal = AtomicUsize::new(0);
    let owner = crate::saved::Admission::begin(
        &f.project,
        &f.home,
        None,
        &f.runtime,
        &"d".repeat(32),
        &signal,
    )
    .unwrap();
    let dir = f.record.with_extension("admission.lock");
    let prior = dir.join("owner");
    let bytes = fs::read(&prior).unwrap();
    let doc: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(doc["version"], 1);
    assert_eq!(doc["pid"], std::process::id());
    assert_eq!(doc["token"].as_str().unwrap().len(), 32);
    fs::rename(&prior, f.record.with_extension("replaced")).unwrap();
    write(&prior, &bytes);
    assert!(owner.check().is_none());
    drop(owner);
    assert_eq!(fs::read(&prior).unwrap(), bytes);
}

#[test]
fn retirement_needs_the_same_owner_and_a_complete_terminal_journal() {
    let f = Store::new();
    let signal = AtomicUsize::new(0);
    let run = "a".repeat(32);
    let mut held =
        crate::saved::Admission::begin(&f.project, &f.home, None, &f.runtime, &run, &signal)
            .unwrap();
    let source = held.source(b"{}", &signal).unwrap();
    let mut wire = f.wire["record"]["receipt"].clone();
    let ready: Receipt = serde_json::from_value(wire.clone()).unwrap();
    held.reserve(ready.review(), &signal).unwrap();
    held.ready(&ready, true, &signal, || Some(())).unwrap();
    wire["phase"] = json!("removed");
    for value in wire["resources"].as_object_mut().unwrap().values_mut() {
        value["phase"] = json!("removed");
    }
    let removed: Receipt = serde_json::from_value(wire.clone()).unwrap();
    assert!(held.retire(&f.runtime, None, &removed, |_| None).is_none());
    let mut dir = f.runtime.state_root.clone();
    mkdir(&dir);
    for part in ["run", "native-graphs", &run] {
        dir.push(part);
        mkdir(&dir);
    }
    held.inventory(&f.runtime).unwrap();
    let inventory = dir.join("inventory-owner.json");
    let owner: Value = serde_json::from_slice(&fs::read(&inventory).unwrap()).unwrap();
    assert_eq!(
        owner,
        json!({"version":1,"run":run,"projectRoot":f.project.root,"projectDir":f.project.dir,"branch":null})
    );
    assert_eq!(fs::metadata(&inventory).unwrap().mode() & 0o777, 0o600);
    fs::write(&inventory, b"successor").unwrap();
    assert!(held.inventory(&f.runtime).is_none());
    assert_eq!(fs::read(&inventory).unwrap(), b"successor");
    let state = dir.join("state.json");
    let mut foreign = wire.clone();
    foreign["owner"] = json!("f".repeat(32));
    write(&state, &serde_json::to_vec(&foreign).unwrap());
    assert!(held.retire(&f.runtime, None, &removed, |_| None).is_none());
    fs::write(&state, serde_json::to_vec(&wire).unwrap()).unwrap();
    let pending = dir.join("state.pending");
    write(&pending, b"pending");
    assert!(held.retire(&f.runtime, None, &removed, |_| None).is_none());
    assert!(f.record.exists());
    fs::remove_file(pending).unwrap();
    held.retire(&f.runtime, None, &removed, |_| None).unwrap();
    held.release().unwrap();
    assert!(
        !f.record.exists() && !source.exists() && !f.record.with_extension("start.json").exists()
    );
    assert!(f.select().unwrap().run.is_none());
    assert!(state.is_file());
}

#[test]
fn the_restart_stop_requires_both_ack_and_removal_before_a_replacement() {
    use crate::{
        authored::down::transport::Budget,
        saved::{Admission, StopOwner},
    };
    use std::{
        os::unix::process::CommandExt,
        process::{Command, Stdio},
    };
    for (settled, ack) in [(false, false), (false, true), (true, false), (true, true)] {
        let f = Store::new();
        let signal = AtomicUsize::new(0);
        let run = "a".repeat(32);
        let mut owner =
            Admission::begin(&f.project, &f.home, None, &f.runtime, &run, &signal).unwrap();
        owner.source(b"{}", &signal).unwrap();
        let mut wire = f.wire["record"]["receipt"].clone();
        let ready: Receipt = serde_json::from_value(wire.clone()).unwrap();
        owner.reserve(ready.review(), &signal).unwrap();
        owner.ready(&ready, true, &signal, || Some(())).unwrap();
        let binary = Path::new("/bin/sleep");
        let mut cmd = Command::new(binary);
        cmd.env_clear()
            .arg("10")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: setsid is async-signal-safe.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        let mut child = cmd.spawn().unwrap();
        let observed = StopOwner::capture(&mut child, binary, &run, &signal);
        let _ = child.kill();
        child.wait().unwrap();
        let mut listener = observed.unwrap();
        owner.publish_stop(&listener, &signal, || Some(())).unwrap();
        let mut selected = f.select().unwrap();
        let endpoint = selected.live_stop().unwrap();
        let budget = Budget {
            end: Instant::now() + Duration::from_secs(5),
            signal: &signal,
        };
        let socket = budget.connect(endpoint.port()).unwrap();
        let confirmed = thread::scope(|scope| {
            let request = scope.spawn(|| budget.stop_generation(socket, &selected, &endpoint));
            while !listener.requested().unwrap() {
                assert!(Instant::now() < budget.end);
                thread::sleep(Duration::from_millis(5));
            }
            if settled {
                wire["phase"] = json!("removed");
                for resource in wire["resources"].as_object_mut().unwrap().values_mut() {
                    resource["phase"] = json!("removed");
                }
                let mut dir = f.runtime.state_root.clone();
                mkdir(&dir);
                for part in ["run", "native-graphs", &run] {
                    dir.push(part);
                    mkdir(&dir);
                }
                write(&dir.join("state.json"), &serde_json::to_vec(&wire).unwrap());
                owner
                    .retire(
                        &f.runtime,
                        None,
                        &serde_json::from_value(wire).unwrap(),
                        |_| None,
                    )
                    .unwrap();
                owner.release().unwrap();
            }
            listener.finish(ack);
            request.join().unwrap().is_some()
        });
        assert_eq!(confirmed, settled && ack);
    }
}

#[test]
fn only_a_failed_spawn_can_retract_its_own_reservation_without_a_journal() {
    use crate::saved::Admission;
    for scenario in ["no-child", "replaced-source", "child"] {
        let f = Store::new();
        let signal = AtomicUsize::new(0);
        let run = "a".repeat(32);
        let mut held =
            Admission::begin(&f.project, &f.home, None, &f.runtime, &run, &signal).unwrap();
        let path = held.source(b"{}", &signal).unwrap();
        let ready: Receipt = serde_json::from_value(f.wire["record"]["receipt"].clone()).unwrap();
        let mut attempts = 0;
        let dispatched = held.dispatch(ready.review(), &signal, |selected| {
            attempts += 1;
            selected.check().unwrap();
            assert!(
                Selection::inspect(&f.project, &f.home, None, &f.runtime)
                    .unwrap()
                    .pending()
            );
            if scenario == "replaced-source" {
                fs::rename(&path, path.with_extension("old")).unwrap();
                write(&path, b"{}");
            }
            (scenario == "child").then_some(())
        });
        assert_eq!(attempts, 1);
        assert_eq!(dispatched.is_some(), scenario == "child");
        assert_eq!(path.exists(), scenario != "no-child");
        if scenario == "no-child" {
            held.release().unwrap();
            assert!(f.select().unwrap().run.is_none());
        } else {
            assert!(held.withdraw().is_none());
            assert!(
                Selection::inspect(&f.project, &f.home, None, &f.runtime)
                    .unwrap()
                    .pending()
            );
        }
    }
}

#[test]
fn a_routed_graph_retains_its_lease_until_journal_and_release_are_both_confirmed() {
    use hack_runtime_core::provider::shared_https::Lease;
    let mut f = Store::new();
    let run = "a".repeat(32);
    let signal = AtomicUsize::new(0);
    let mut held =
        crate::saved::Admission::begin(&f.project, &f.home, None, &f.runtime, &run, &signal)
            .unwrap();
    held.source(b"{}", &signal).unwrap();
    let wire = &mut f.wire["record"]["receipt"];
    wire["resources"]["container:web"]["routing"] =
        json!({"hostnames":["fixture.hack.local"],"port":8080});
    let ready: Receipt = serde_json::from_value(wire.clone()).unwrap();
    held.reserve(ready.review(), &signal).unwrap();
    assert!(held.ready(&ready, true, &signal, || Some(())).is_none());
    let mut identity = Lease {
        version: 1,
        owner_generation: "d".repeat(32),
        lease_id: "b".repeat(32),
        owner: ready.owner().into(),
        run: run.clone(),
        attempt: "c".repeat(32),
        namespace: held.namespace().to_owned(),
        plan_id: "f".repeat(64),
    };
    assert!(held.record_https(&identity).is_none());
    identity.plan_id = ready.review().review_id().to_owned();
    held.record_https(&identity).unwrap();
    assert!(held.record_https(&identity).is_none());
    let intent = f.record.with_extension(format!("{run}.https-lease.json"));
    let doc: Value = serde_json::from_slice(&fs::read(&intent).unwrap()).unwrap();
    assert_eq!(
        doc,
        json!({"version":1,"kind":"native-authored-https-lease","identity":identity})
    );
    assert_eq!(intent.metadata().unwrap().mode() & 0o777, 0o600);
    held.ready(&ready, true, &signal, || Some(())).unwrap();
    wire["phase"] = json!("removed");
    for item in wire["resources"].as_object_mut().unwrap().values_mut() {
        item["phase"] = json!("removed");
    }
    let removed: Receipt = serde_json::from_value(wire.clone()).unwrap();
    assert!(
        held.retire(&f.runtime, None, &removed, |_| panic!("no journal"))
            .is_none()
    );
    let mut dir = f.runtime.state_root.clone();
    mkdir(&dir);
    for part in ["run", "native-graphs", &run] {
        dir.push(part);
        mkdir(&dir);
    }
    write(&dir.join("state.json"), &serde_json::to_vec(wire).unwrap());
    let mut contacted = false;
    assert!(
        held.retire(&f.runtime, None, &removed, |request| {
            assert_eq!(request, &identity);
            contacted = true;
            None
        })
        .is_none()
    );
    assert!(contacted && intent.exists() && f.record.exists());
    held.retire(&f.runtime, None, &removed, |request| {
        (request == &identity).then_some(())
    })
    .unwrap();
    held.release().unwrap();
    assert!(!intent.exists() && !f.record.exists());
}

#[test]
fn a_leftover_route_intent_only_blocks_the_selected_branch() {
    let f = Store::new();
    f.save();
    let run = "a".repeat(32);
    let other = "b".repeat(32);
    let active = f.record.with_extension(format!("{run}.https-lease.json"));
    write(&active, b"active");
    write(
        &f.record
            .with_file_name(format!("{}.{other}.https-lease.json", "e".repeat(64))),
        b"another branch",
    );
    f.select().unwrap().route_history_clear().unwrap();
    let stale = f.record.with_extension(format!("{other}.https-lease.json"));
    write(&stale, b"unresolved");
    assert!(f.select().unwrap().route_history_clear().is_none());
    assert!(active.is_file() && stale.is_file());
}
