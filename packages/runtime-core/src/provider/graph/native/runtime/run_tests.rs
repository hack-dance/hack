use super::*;

/// Stand-in one-off transport over the shared fake engine. One-off containers live
/// in their own map so the canonical member inventory keeps its existing fences.
struct Running<'a> {
    backend: &'a Fake,
    calls: Cell<usize>,
    mode: &'static str,
    one_offs: RefCell<BTreeMap<String, Value>>,
}
impl Running<'_> {
    fn register(&self, name: &str, config: &Value) -> String {
        let id = format!("{:064x}", 0x0ff + self.one_offs.borrow().len());
        let mut process = config.clone();
        process.as_object_mut().unwrap().remove("HostConfig");
        self.one_offs.borrow_mut().insert(
            name.into(),
            json!({"Id":id,"Name":format!("/{name}"),"Image":config["Image"],"Config":process,"HostConfig":config["HostConfig"],"Mounts":[],"State":{"Running":true,"Status":"running","Pid":7,"ExitCode":0,"Paused":false,"Restarting":false}}),
        );
        id
    }
}
impl Backend for Running<'_> {
    fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, CandidateError> {
        if let Some(rest) = path.strip_prefix("/v1.53/containers/") {
            if let Some(selected) = rest.strip_suffix("/json") {
                if let Some(value) = self.one_offs.borrow().values().find(|value| {
                    value["Id"] == selected
                        || value["Name"].as_str().unwrap().trim_start_matches('/') == selected
                }) {
                    return Ok(value.clone());
                }
                if selected.contains("-oneoff-") {
                    return Err(error("engine_not_found", "absent"));
                }
            }
            if let Some(id) = rest.strip_suffix("?force=true&v=true") {
                assert_eq!(method, Method::DELETE);
                let name = self
                    .one_offs
                    .borrow()
                    .iter()
                    .find(|(_, value)| value["Id"] == id)
                    .map(|(name, _)| name.clone())
                    .expect("recorded one-off");
                self.one_offs.borrow_mut().remove(&name);
                self.backend
                    .state
                    .borrow_mut()
                    .effects
                    .push("delete:one-off".into());
                return Ok(Value::Null);
            }
        }
        self.backend.request(method, path, body)
    }
    fn verify_source(&self, receipt: &Receipt, active: bool) -> Result<(), CandidateError> {
        self.backend.verify_source(receipt, active)
    }
    fn verify_source_until(
        &self,
        receipt: &Receipt,
        deadline: Instant,
    ) -> Result<(), CandidateError> {
        self.backend.verify_source_until(receipt, deadline)
    }
    fn verify_data(
        &self,
        receipt: &Receipt,
        deadline: Instant,
        fresh: &dyn Fn() -> Result<(), CandidateError>,
    ) -> Result<(), CandidateError> {
        if self.mode == "data" {
            return Err(refused());
        }
        self.backend.verify_data(receipt, deadline, fresh)
    }
    fn stop(
        &self,
        selected: &[(String, u64)],
        admitted: &BTreeMap<&str, &str>,
    ) -> Result<(), CandidateError> {
        self.backend.stop(selected, admitted)
    }
    fn one_off(
        &self,
        name: &str,
        config: &Value,
        deadline: Instant,
        fresh: &dyn Fn() -> Result<(), CandidateError>,
    ) -> Result<OneOffCompletion, CandidateError> {
        managed_environment::remaining_until(deadline)?;
        fresh()?;
        let member = self.backend.receipt().resources["container:web"]
            .id
            .clone()
            .unwrap();
        assert!(name.starts_with(&format!("hkn-{RUN}-oneoff-")));
        assert_eq!(name.len(), format!("hkn-{RUN}-oneoff-").len() + 32);
        assert_eq!(config["Image"], image());
        assert_eq!(config["Cmd"], json!(["tool", "$literal; value", ""]));
        assert_eq!(config["Entrypoint"], json!(["/bin/entry"]));
        assert_eq!(config["Env"], json!(["EXACT=literal value", "PATH=/bin"]));
        assert_eq!(config["User"], "1000:1000");
        assert_eq!(config["WorkingDir"], "/app");
        assert_eq!(config["Tty"], false);
        assert_eq!(config["OpenStdin"], false);
        assert_eq!(
            config["HostConfig"]["NetworkMode"],
            format!("container:{member}")
        );
        assert_eq!(config["HostConfig"]["AutoRemove"], false);
        assert_eq!(config["HostConfig"]["Mounts"], json!([]));
        assert_eq!(config["HostConfig"]["CapDrop"], json!(["ALL"]));
        assert!(config.get("NetworkingConfig").is_none());
        assert!(config.get("Healthcheck").is_none());
        let labels = &config["Labels"];
        assert_eq!(labels["io.hack-local.kind"], "one-off");
        assert_eq!(labels["io.hack-local.graph"], RUN);
        assert_eq!(labels["io.hack-local.owner"], OWNER);
        assert_eq!(labels["io.hack-local.resource"], "web");
        assert_eq!(labels["io.hack-local.one-off"], &name[name.len() - 32..]);
        self.calls.set(self.calls.get() + 1);
        if self.mode == "unknown" {
            self.register(name, config);
            return Err(refused());
        }
        if self.mode == "restart" {
            self.backend
                .state
                .borrow_mut()
                .containers
                .values_mut()
                .next()
                .unwrap()["State"]["StartedAt"] = json!("2026-10-09T00:00:01.000000000Z");
        }
        let id = self.register(name, config);
        self.one_offs.borrow_mut().remove(name);
        Ok((id, 17, vec![0, 255], b"err\n".to_vec(), Default::default()))
    }
}
fn selected() -> run::RunSelection {
    run::RunSelection {
        service: "web".into(),
        argv: vec!["tool".into(), "$literal; value".into(), "".into()],
        workdir: Some("/app".into()),
    }
}
fn ready(session: &mut Session<'_, Fake>, graph: &execution::Graph) {
    execution::run(graph, session, RUN_BUDGET).unwrap();
    let mut state = session.backend.state.borrow_mut();
    let member = state.containers.values_mut().next().unwrap();
    member["State"]["StartedAt"] = json!("2026-10-09T00:00:00.000000000Z");
    member["Config"]["Entrypoint"] = json!(["/bin/entry"]);
    member["Config"]["Env"] = json!(["EXACT=literal value", "PATH=/bin"]);
    member["Config"]["User"] = json!("1000:1000");
    member["Config"]["WorkingDir"] = json!("/srv");
    member["HostConfig"]["Init"] = json!(false);
}
/// Records are private 0600 files; the secure reader refuses anything else.
fn write_record(path: &Path, value: &Value) {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .unwrap()
        .write_all(value.to_string().as_bytes())
        .unwrap();
}
fn records(root: &Path) -> Vec<String> {
    match fs::read_dir(root.join("one-off")) {
        Ok(entries) => entries
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect(),
        Err(error) => {
            assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
            Vec::new()
        }
    }
}

#[test]
fn finite_one_off_derives_the_exact_member_and_discards_its_record_after_proven_removal() {
    let fixture = Fixture::new(basic());
    let (graph, mut session) =
        fixture.session(fixture.prepared(json!({"web":{}}), &BTreeMap::new()));
    ready(&mut session, &graph);
    {
        let mut state = session.backend.state.borrow_mut();
        state.log_source_deadlines.clear();
        state.log_data_deadlines.clear();
    }
    let backend = Running {
        backend: &session.backend,
        calls: Cell::new(0),
        mode: "ok",
        one_offs: RefCell::new(BTreeMap::new()),
    };
    let original = fs::read(session.root.join("state.json")).unwrap();
    let deadline = Instant::now() + RUN_BUDGET;
    let result = run::execute_with(
        &backend,
        session.receipt.clone(),
        &session.root,
        &selected(),
        deadline,
    )
    .unwrap();
    assert_eq!(result.exit_code, 17);
    assert_eq!(result.stdout_base64, "AP8=");
    assert_eq!(result.stderr_base64, "ZXJyCg==");
    assert_eq!(
        result.member,
        session.receipt.resources["container:web"]
            .id
            .clone()
            .unwrap()
    );
    assert_ne!(result.container, result.member);
    assert!(result.valid(&selected()));
    assert_eq!(backend.calls.get(), 1);
    assert!(backend.one_offs.borrow().is_empty());
    assert!(records(&session.root).is_empty());
    assert_eq!(fs::read(session.root.join("state.json")).unwrap(), original);
    let state = session.backend.state.borrow();
    assert!(state.log_source_deadlines.iter().all(|d| *d == deadline));
    assert!(state.log_data_deadlines.iter().all(|d| *d == deadline));
    let value = serde_json::to_value(&result).unwrap();
    assert_eq!(value["name"], result.name);
    assert!(!value.to_string().contains("literal value"));
}

#[test]
fn finite_one_off_refuses_changed_member_mounts_or_data_before_create_and_retains_its_record_after_unknown_completion()
 {
    for mode in [
        "owner",
        "image",
        "not-running",
        "paused",
        "restart-state",
        "mounts",
        "host-mounts",
        "env",
        "data",
        "restart",
        "unknown",
        "deadline",
        "selection",
    ] {
        let fixture = Fixture::new(basic());
        let (graph, mut session) =
            fixture.session(fixture.prepared(json!({"web":{}}), &BTreeMap::new()));
        ready(&mut session, &graph);
        {
            let mut state = session.backend.state.borrow_mut();
            let value = state.containers.values_mut().next().unwrap();
            match mode {
                "owner" => value["Config"]["Labels"]["io.hack-local.owner"] = json!("f".repeat(32)),
                "image" => value["Image"] = json!(format!("sha256:{}", "f".repeat(64))),
                "not-running" => value["State"]["Running"] = json!(false),
                "paused" => value["State"]["Paused"] = json!("false"),
                "restart-state" => value["State"]["Restarting"] = Value::Null,
                "mounts" => {
                    value["Mounts"] = json!([{"Type":"bind","Source":"/private","Destination":"/run/hack-environment.json"}])
                }
                "host-mounts" => value["HostConfig"]["Mounts"] = json!([{"Type":"bind"}]),
                "env" => value["Config"]["Env"] = json!(["EXACT=literal value", 7]),
                _ => {}
            }
        }
        let backend = Running {
            backend: &session.backend,
            calls: Cell::new(0),
            mode,
            one_offs: RefCell::new(BTreeMap::new()),
        };
        let mut request = selected();
        if mode == "selection" {
            request.service = "foreign".into();
        }
        let deadline = Instant::now()
            + if mode == "deadline" {
                Duration::ZERO
            } else {
                RUN_BUDGET
            };
        assert!(
            run::execute_with(
                &backend,
                session.receipt.clone(),
                &session.root,
                &request,
                deadline
            )
            .is_err(),
            "{mode}"
        );
        let attempted = matches!(mode, "restart" | "unknown");
        assert_eq!(backend.calls.get(), usize::from(attempted), "{mode}");
        assert_eq!(
            records(&session.root).len(),
            usize::from(attempted),
            "{mode}"
        );
        assert_eq!(
            backend.one_offs.borrow().len(),
            usize::from(mode == "unknown"),
            "{mode}"
        );
    }
}

/// HACK-2752: a one-off of a service that mounts persistent storage is refused
/// with its own pre-effect code before anything is recorded or created, instead
/// of the plain refusal the CLI reported as an unconfirmed completion.
#[test]
fn a_one_off_of_a_storage_backed_service_is_refused_as_unsupported_before_any_effect() {
    // Both halves of the refusal: the service mounts persistent storage, or the
    // project has a live source.
    for case in ["storage", "source"] {
        let fixture = Fixture::new(basic());
        let (graph, mut session) =
            fixture.session(fixture.prepared(json!({"web":{}}), &BTreeMap::new()));
        ready(&mut session, &graph);
        let mut receipt = session.receipt.clone();
        if case == "storage" {
            receipt.data_mounts.insert(
                "web".into(),
                vec![crate::project::native::StorageMount {
                    storage: "data".into(),
                    target: "/data".into(),
                    read_only: false,
                }],
            );
        } else {
            // Only its presence is read here, before any validation.
            receipt.source = Some(crate::provider::graph::native::source::Binding {
                version: 1,
                policy: "live".into(),
                share: crate::provider::ProjectShareIntent {
                    project: "/project".into(),
                    guest_path: "/source".into(),
                    device: 1,
                    inode: 1,
                    unfiltered_source: false,
                },
                mounts: BTreeMap::new(),
                anchors: BTreeMap::new(),
            });
        }
        let effects = session.backend.state.borrow().effects.clone();
        let backend = Running {
            backend: &session.backend,
            calls: Cell::new(0),
            mode: "",
            one_offs: RefCell::new(BTreeMap::new()),
        };
        let refused = run::execute_with(
            &backend,
            receipt,
            &session.root,
            &selected(),
            Instant::now() + RUN_BUDGET,
        )
        .err()
        .unwrap();
        assert_eq!(refused.code, run::OWNER_RUN_MOUNTS_UNSUPPORTED, "{case}");
        assert!(
            (1..=64).contains(&refused.code.len())
                && refused
                    .code
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        );
        assert_eq!(backend.calls.get(), 0);
        assert!(records(&session.root).is_empty());
        assert!(backend.one_offs.borrow().is_empty());
        assert_eq!(session.backend.state.borrow().effects, effects);
    }
}

/// HACK-2752: a one-off proves the persistent-data witness with a full snapshot
/// before its first transport and after its last response, not before and after
/// every transport: four witness reads, two per snapshot.
#[test]
fn a_one_off_proves_the_data_witness_only_before_and_after_its_command() {
    let fixture = Fixture::new(basic());
    let (graph, mut session) =
        fixture.session(fixture.prepared(json!({"web":{}}), &BTreeMap::new()));
    ready(&mut session, &graph);
    session
        .backend
        .state
        .borrow_mut()
        .log_data_deadlines
        .clear();
    let backend = Running {
        backend: &session.backend,
        calls: Cell::new(0),
        mode: "",
        one_offs: RefCell::new(BTreeMap::new()),
    };
    run::execute_with(
        &backend,
        session.receipt.clone(),
        &session.root,
        &selected(),
        Instant::now() + RUN_BUDGET,
    )
    .unwrap();
    assert_eq!(backend.calls.get(), 1);
    assert_eq!(session.backend.state.borrow().log_data_deadlines.len(), 4);
}

#[test]
fn cleanup_reaps_a_recorded_one_off_before_stopping_members_and_refuses_foreign_labels() {
    for foreign in [true, false] {
        let fixture = Fixture::new(basic());
        let (graph, mut session) =
            fixture.session(fixture.prepared(json!({"web":{}}), &BTreeMap::new()));
        ready(&mut session, &graph);
        let backend = Running {
            backend: &session.backend,
            calls: Cell::new(0),
            mode: "unknown",
            one_offs: RefCell::new(BTreeMap::new()),
        };
        assert!(
            run::execute_with(
                &backend,
                session.receipt.clone(),
                &session.root,
                &selected(),
                Instant::now() + RUN_BUDGET
            )
            .is_err()
        );
        assert_eq!(records(&session.root).len(), 1);
        assert_eq!(backend.one_offs.borrow().len(), 1);
        if foreign {
            backend.one_offs.borrow_mut().values_mut().next().unwrap()["Config"]["Labels"]["io.hack-local.plan"] =
                json!("f".repeat(64));
            let before = session.backend.state.borrow().effects.clone();
            assert!(cleanup_using(&backend, &mut session.receipt, &session.root).is_err());
            assert_eq!(session.backend.state.borrow().effects, before);
            assert_eq!(records(&session.root).len(), 1);
            assert_eq!(backend.one_offs.borrow().len(), 1);
            assert_eq!(session.receipt.phase, Phase::ReadyObserved);
            continue;
        }
        cleanup_using(&backend, &mut session.receipt, &session.root).unwrap();
        assert_eq!(session.receipt.phase, Phase::Removed);
        assert!(records(&session.root).is_empty());
        assert!(backend.one_offs.borrow().is_empty());
        let effects = session.backend.state.borrow().effects.clone();
        let reaped = effects
            .iter()
            .position(|effect| effect == "delete:one-off")
            .unwrap();
        let stopped = effects
            .iter()
            .position(|effect| effect.starts_with("stop:"))
            .unwrap();
        assert!(reaped < stopped);
        // A stale record for an already absent one-off is discarded without effects.
        let root = session.root.clone();
        let record = json!({"version":1,"kind":"native-graph-one-off","run":RUN,"review":session.receipt.review.review_id(),"service":"web","member":session.receipt.resources["container:web"].id,"name":format!("hkn-{RUN}-oneoff-{}", "a".repeat(32))});
        write_record(
            &root
                .join("one-off")
                .join(format!("{}.json", "a".repeat(32))),
            &record,
        );
        let before = session.backend.state.borrow().effects.clone();
        run::reap(&backend, &session.receipt, &root).unwrap();
        assert_eq!(session.backend.state.borrow().effects, before);
        assert!(records(&root).is_empty());
    }
}

#[test]
fn one_off_records_close_their_kind_run_review_member_and_name() {
    let fixture = Fixture::new(basic());
    let (graph, mut session) =
        fixture.session(fixture.prepared(json!({"web":{}}), &BTreeMap::new()));
    ready(&mut session, &graph);
    let backend = Running {
        backend: &session.backend,
        calls: Cell::new(0),
        mode: "ok",
        one_offs: RefCell::new(BTreeMap::new()),
    };
    let directory = session.root.join("one-off");
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&directory)
        .unwrap();
    let valid = json!({"version":1,"kind":"native-graph-one-off","run":RUN,"review":session.receipt.review.review_id(),"service":"web","member":session.receipt.resources["container:web"].id,"name":format!("hkn-{RUN}-oneoff-{}", "a".repeat(32))});
    for (pointer, value) in [
        ("/version", json!(2)),
        ("/kind", json!("native-graph-runtime")),
        ("/run", json!("f".repeat(32))),
        ("/review", json!("f".repeat(64))),
        ("/service", json!("foreign")),
        ("/member", json!("f".repeat(64))),
        ("/name", json!(format!("hkn-{RUN}-container-0"))),
        (
            "/name",
            json!(format!("hkn-{RUN}-oneoff-{}", "b".repeat(32))),
        ),
    ] {
        let mut bad = valid.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        let path = directory.join(format!("{}.json", "a".repeat(32)));
        write_record(&path, &bad);
        assert!(
            run::reap(&backend, &session.receipt, &session.root).is_err(),
            "{pointer}"
        );
        fs::remove_file(&path).unwrap();
    }
    let path = directory.join(format!("{}.json", "a".repeat(32)));
    // The exact valid record for an absent one-off is discarded without effects.
    write_record(&path, &valid);
    run::reap(&backend, &session.receipt, &session.root).unwrap();
    assert!(records(&session.root).is_empty());
    let mut extra = valid.clone();
    extra["argv"] = json!(["secret"]);
    write_record(&path, &extra);
    assert!(run::reap(&backend, &session.receipt, &session.root).is_err());
    fs::remove_file(&path).unwrap();
    write_record(
        &directory.join(format!("{}.pending", "a".repeat(32))),
        &json!({}),
    );
    assert!(run::reap(&backend, &session.receipt, &session.root).is_err());
}

const CANARY: &str = "synthetic-private-canary";
fn launcher_source() -> String {
    format!("/storage/hack-environment-launcher/{}", "a".repeat(64))
}
fn launcher_bind(source: &str) -> Value {
    json!({"Type":"bind","Source":source,"Target":"/run/hack-environment-launcher","ReadOnly":true,"BindOptions":{"Propagation":"rprivate"}})
}
/// A member started with private delivery, as `launcher::attach` leaves it.
fn wrap_member(session: &Session<'_, Fake>, source: &str) {
    let mut state = session.backend.state.borrow_mut();
    let member = state.containers.values_mut().next().unwrap();
    member["Config"]["Entrypoint"] = json!([
        "/run/hack-environment-launcher",
        "/run/hack-environment.json",
        "/run/hack-environment.expires",
        "/bin/entry",
        "serve"
    ]);
    member["Config"]["Cmd"] = json!([]);
    member["HostConfig"]["Mounts"] = json!([
        {"Type":"bind","Source":"/run/hack-env-lease-x/values.json","Target":"/run/hack-environment.json","ReadOnly":true},
        {"Type":"bind","Source":"/run/hack-env-lease-x/expires","Target":"/run/hack-environment.expires","ReadOnly":true},
        launcher_bind(source)
    ]);
    member["Mounts"] = json!([
        {"Type":"bind","Destination":"/run/hack-environment.json"},
        {"Type":"bind","Destination":"/run/hack-environment.expires"},
        {"Type":"bind","Destination":"/run/hack-environment-launcher"}
    ]);
}
fn started_process() -> WrappedProcess {
    WrappedProcess::of(&json!({"Entrypoint":["/bin/entry"],"Cmd":["serve"]})).unwrap()
}

/// HACK-2948: a one-off of a private-delivery member runs its argv behind the
/// member's current launcher, after the entrypoint the member started with, and
/// its values go only to the private one-off transport: never into its config.
struct PrivateRun<'a> {
    running: Running<'a>,
    private: Cell<usize>,
}
impl Backend for PrivateRun<'_> {
    fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, CandidateError> {
        self.running.request(method, path, body)
    }
    fn verify_source_until(
        &self,
        receipt: &Receipt,
        deadline: Instant,
    ) -> Result<(), CandidateError> {
        self.running.verify_source_until(receipt, deadline)
    }
    fn verify_data(
        &self,
        receipt: &Receipt,
        deadline: Instant,
        fresh: &dyn Fn() -> Result<(), CandidateError>,
    ) -> Result<(), CandidateError> {
        self.running.verify_data(receipt, deadline, fresh)
    }
    fn one_off(
        &self,
        _name: &str,
        _config: &Value,
        _deadline: Instant,
        _fresh: &dyn Fn() -> Result<(), CandidateError>,
    ) -> Result<OneOffCompletion, CandidateError> {
        panic!("a member with private delivery never gets the plain one-off");
    }
    fn one_off_private(
        &self,
        name: &str,
        config: &Value,
        values: &PrivateValues<'_>,
        _deadline: Instant,
        fresh: &dyn Fn() -> Result<(), CandidateError>,
    ) -> Result<OneOffCompletion, CandidateError> {
        fresh()?;
        assert_eq!(
            config["Entrypoint"],
            json!([
                "/run/hack-environment-launcher",
                "--exec-environment-stdin-v1",
                "/bin/entry"
            ])
        );
        // The argv replaces only the started command, as Compose `run` does.
        assert_eq!(config["Cmd"], json!(["tool", "$literal; value", ""]));
        assert_eq!(config["OpenStdin"], true);
        assert_eq!(config["StdinOnce"], true);
        assert_eq!(config["AttachStdin"], true);
        assert_eq!(config["Tty"], false);
        assert_eq!(config["Env"], json!(["EXACT=literal value", "PATH=/bin"]));
        assert_eq!(config["User"], "1000:1000");
        assert_eq!(config["WorkingDir"], "/app");
        // Only the member's own current launcher; never its values slot.
        assert_eq!(
            config["HostConfig"]["Mounts"],
            json!([launcher_bind(&launcher_source())])
        );
        assert!(!config.to_string().contains(CANARY));
        assert_eq!(values.values["TOKEN"], CANARY);
        assert!(values.deadline > Instant::now());
        self.private.set(self.private.get() + 1);
        let id = self.running.register(name, config);
        self.running.one_offs.borrow_mut().remove(name);
        Ok((
            id,
            5,
            b"TOKEN set\n".to_vec(),
            Vec::new(),
            Default::default(),
        ))
    }
}

#[test]
fn a_private_one_off_runs_behind_the_members_launcher_with_values_only_on_its_stdin() {
    let source = launcher_source();
    let values = BTreeMap::from([("TOKEN".to_owned(), CANARY.to_owned())]);
    let process = started_process();
    let fixture = Fixture::new(basic());
    let (graph, mut session) =
        fixture.session(fixture.prepared(json!({"web":{}}), &BTreeMap::new()));
    ready(&mut session, &graph);
    wrap_member(&session, &source);
    let backend = PrivateRun {
        running: Running {
            backend: &session.backend,
            calls: Cell::new(0),
            mode: "",
            one_offs: RefCell::new(BTreeMap::new()),
        },
        private: Cell::new(0),
    };
    let fresh = run::FreshRun {
        values: &values,
        deadline: Instant::now() + Duration::from_secs(60),
        launcher: &source,
        process: Some(&process),
    };
    let result = run::execute_with_environment(
        &backend,
        session.receipt.clone(),
        &session.root,
        &selected(),
        Instant::now() + RUN_BUDGET,
        Some(&fresh),
    )
    .unwrap();
    assert_eq!(result.exit_code, 5);
    assert_eq!(backend.private.get(), 1);
    assert!(records(&session.root).is_empty());
    assert!(!serde_json::to_string(&result).unwrap().contains(CANARY));
}

/// HACK-2949: every one-off that cannot be given its service's values refuses
/// before any record or container, with a named code, never the plain refusal.
#[test]
fn a_one_off_that_cannot_get_its_values_is_refused_by_name_before_any_effect() {
    let source = launcher_source();
    let values = BTreeMap::from([("TOKEN".to_owned(), CANARY.to_owned())]);
    let process = started_process();
    for case in [
        "no-values",
        "no-launcher",
        "old-launcher",
        "writable-launcher",
        "extra-mount",
        "extra-runtime-mount",
        "unknown-process",
        "changed-entrypoint",
        "command",
    ] {
        let fixture = Fixture::new(basic());
        let (graph, mut session) =
            fixture.session(fixture.prepared(json!({"web":{}}), &BTreeMap::new()));
        ready(&mut session, &graph);
        if case != "no-launcher" {
            wrap_member(&session, &source);
        }
        {
            let mut state = session.backend.state.borrow_mut();
            let member = state.containers.values_mut().next().unwrap();
            match case {
                "old-launcher" => {
                    member["HostConfig"]["Mounts"][2]["Source"] =
                        json!("/storage/hack-environment-launcher/old");
                }
                "writable-launcher" => member["HostConfig"]["Mounts"][2]["ReadOnly"] = json!(false),
                "extra-mount" => member["HostConfig"]["Mounts"].as_array_mut().unwrap().push(
                    json!({"Type":"bind","Source":"/run/x","Target":"/etc/secret","ReadOnly":true}),
                ),
                "extra-runtime-mount" => member["Mounts"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"Type":"bind","Destination":"/etc/secret"})),
                "changed-entrypoint" => member["Config"]["Entrypoint"][4] = json!("other"),
                "command" => member["Config"]["Cmd"] = json!(["serve"]),
                _ => {}
            }
        }
        let effects = session.backend.state.borrow().effects.clone();
        let backend = PrivateRun {
            running: Running {
                backend: &session.backend,
                calls: Cell::new(0),
                mode: "",
                one_offs: RefCell::new(BTreeMap::new()),
            },
            private: Cell::new(0),
        };
        let fresh = run::FreshRun {
            values: &values,
            deadline: Instant::now() + Duration::from_secs(60),
            launcher: &source,
            process: match case {
                "unknown-process" => None,
                _ => Some(&process),
            },
        };
        let error = run::execute_with_environment(
            &backend,
            session.receipt.clone(),
            &session.root,
            &selected(),
            Instant::now() + RUN_BUDGET,
            (case != "no-values").then_some(&fresh),
        )
        .err()
        .unwrap();
        assert_eq!(
            error.code,
            if case == "no-launcher" {
                // Values the member did not start with, as for exec (HACK-2740).
                "graph_service_exec_environment_changed"
            } else {
                run::OWNER_RUN_ENVIRONMENT_UNSUPPORTED
            },
            "{case}"
        );
        assert!(!error.message.contains(CANARY));
        assert_eq!(backend.private.get(), 0, "{case}");
        assert!(records(&session.root).is_empty(), "{case}");
        assert_eq!(session.backend.state.borrow().effects, effects, "{case}");
    }
}

/// The process kept at start is exactly what `launcher::attach` wraps: a
/// materialized private config, wrapped, still matches it, so a one-off can
/// split the merged entrypoint back into the started entrypoint and command.
#[test]
fn the_kept_process_matches_its_launcher_wrapped_member() {
    let mut config = json!({"User":"1000:1000","HostConfig":{"Mounts":[]}});
    crate::provider::graph::image_process::apply_private(
        &mut config,
        &json!({"Entrypoint":["docker-entrypoint.sh"],"Cmd":["node", "server.js"]}),
    )
    .unwrap();
    let private = BTreeSet::from(["web".to_owned()]);
    let kept = WrappedProcess::of_private(
        &private,
        &BTreeMap::from([("web".to_owned(), config.clone())]),
    )
    .unwrap();
    crate::provider::graph::launcher::attach(
        &mut config,
        "/run/hack-env-lease-x/values.json",
        &launcher_source(),
    )
    .unwrap();
    let observed = json!({"Config":{"Entrypoint":config["Entrypoint"],"Cmd":config["Cmd"]}});
    assert!(kept["web"].wraps(&observed));
    assert_eq!(
        kept["web"],
        WrappedProcess::of(
            &json!({"Entrypoint":["docker-entrypoint.sh"],"Cmd":["node", "server.js"]})
        )
        .unwrap()
    );
    // The member alone cannot tell another split of the same merged argv apart,
    // which is why the owner keeps the split from its own start.
    let merged = WrappedProcess::of(
        &json!({"Entrypoint":["docker-entrypoint.sh", "node"],"Cmd":["server.js"]}),
    )
    .unwrap();
    assert!(merged.wraps(&observed));
    // A missing service's process refuses.
    assert!(
        WrappedProcess::of_private(&BTreeSet::from(["worker".to_owned()]), &BTreeMap::new())
            .is_err()
    );
}
