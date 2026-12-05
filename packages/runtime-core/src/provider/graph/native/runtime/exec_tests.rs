use super::*;

struct Executing<'a> {
    backend: &'a Fake,
    calls: Cell<usize>,
    restart: bool,
    unknown: bool,
    data_refusal: bool,
    /// HACK-2752: refuse the data witness only after the command ran.
    data_refusal_after_command: bool,
}
impl Backend for Executing<'_> {
    fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, CandidateError> {
        self.backend.request(method, path, body)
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
        if self.data_refusal || (self.data_refusal_after_command && self.calls.get() > 0) {
            return Err(refused());
        }
        self.backend.verify_data(receipt, deadline, fresh)
    }
    fn exec(
        &self,
        id: &str,
        selected: &ExecSelection,
        deadline: Instant,
        fresh: &dyn Fn() -> Result<(), CandidateError>,
    ) -> Result<ExecCompletion, CandidateError> {
        managed_environment::remaining_until(deadline)?;
        fresh()?;
        assert_eq!(
            id,
            self.backend.receipt().resources["container:web"]
                .id
                .as_ref()
                .unwrap()
        );
        assert_eq!(selected.argv, ["tool", "$literal; value", ""]);
        assert_eq!(selected.workdir.as_deref(), Some("/app"));
        self.calls.set(self.calls.get() + 1);
        if self.unknown {
            return Err(refused());
        }
        if self.restart {
            self.backend
                .state
                .borrow_mut()
                .containers
                .values_mut()
                .next()
                .unwrap()["State"]["StartedAt"] = json!("2026-10-09T00:00:01.000000000Z");
        }
        Ok((17, vec![0, 255], b"err\n".to_vec(), Default::default()))
    }
}
fn selected() -> ExecSelection {
    ExecSelection {
        service: "web".into(),
        argv: vec!["tool".into(), "$literal; value".into(), "".into()],
        workdir: Some("/app".into()),
    }
}
fn ready(session: &mut Session<'_, Fake>, graph: &execution::Graph) {
    execution::run(graph, session, RUN_BUDGET).unwrap();
    session
        .backend
        .state
        .borrow_mut()
        .containers
        .values_mut()
        .next()
        .unwrap()["State"]["StartedAt"] = json!("2026-10-09T00:00:00.000000000Z");
}
#[test]
fn finite_exec_uses_exact_live_member_and_one_original_source_data_deadline() {
    let fixture = Fixture::new(basic());
    let (graph, mut session) =
        fixture.session(fixture.prepared(json!({"web":{}}), &BTreeMap::new()));
    ready(&mut session, &graph);
    {
        let mut state = session.backend.state.borrow_mut();
        state.log_source_deadlines.clear();
        state.log_data_deadlines.clear();
    }
    let backend = Executing {
        backend: &session.backend,
        calls: Cell::new(0),
        restart: false,
        unknown: false,
        data_refusal: false,
        data_refusal_after_command: false,
    };
    let original = fs::read(session.root.join("state.json")).unwrap();
    let deadline = Instant::now() + RUN_BUDGET;
    let result =
        exec::execute_with(&backend, session.receipt.clone(), &selected(), deadline).unwrap();
    assert_eq!(result.exit_code, 17);
    assert_eq!(result.stdout_base64, "AP8=");
    assert_eq!(result.stderr_base64, "ZXJyCg==");
    assert_eq!(backend.calls.get(), 1);
    assert_eq!(fs::read(session.root.join("state.json")).unwrap(), original);
    let state = session.backend.state.borrow();
    assert!(state.log_source_deadlines.iter().all(|d| *d == deadline));
    assert!(state.log_data_deadlines.iter().all(|d| *d == deadline));
}
/// HACK-2752: a finite exec proves the persistent-data witness with a full
/// snapshot before its first transport and after its last response (four
/// witness reads, two per snapshot), not before and after every transport. On a
/// real VM that repetition made a storage-backed exec take about 16 s. A witness
/// that fails only after the command still withholds its output.
#[test]
fn finite_exec_proves_the_data_witness_only_before_and_after_its_command() {
    for late_refusal in [false, true] {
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
        let backend = Executing {
            backend: &session.backend,
            calls: Cell::new(0),
            restart: false,
            unknown: false,
            data_refusal: false,
            data_refusal_after_command: late_refusal,
        };
        let result = exec::execute_with(
            &backend,
            session.receipt.clone(),
            &selected(),
            Instant::now() + RUN_BUDGET,
        );
        assert_eq!(backend.calls.get(), 1, "late refusal {late_refusal}");
        if late_refusal {
            assert!(result.is_err(), "output was released");
        } else {
            assert_eq!(result.unwrap().exit_code, 17);
            assert_eq!(session.backend.state.borrow().log_data_deadlines.len(), 4);
        }
    }
}
#[test]
fn finite_exec_refuses_changed_member_or_data_before_command_and_withholds_restart_or_unknown_completion()
 {
    for mode in [
        "owner",
        "image",
        "not-running",
        "paused",
        "restart-state",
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
                _ => {}
            }
        }
        let backend = Executing {
            backend: &session.backend,
            calls: Cell::new(0),
            restart: mode == "restart",
            unknown: mode == "unknown",
            data_refusal: mode == "data",
            data_refusal_after_command: false,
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
            exec::execute_with(&backend, session.receipt.clone(), &request, deadline).is_err(),
            "{mode}"
        );
        assert_eq!(
            backend.calls.get(),
            usize::from(matches!(mode, "restart" | "unknown")),
            "{mode}"
        );
    }
}

/// HACK-2944: a finite exec with fresh values runs only behind the member's
/// current launcher, through the private exec, with the values on that exec's
/// stdin and never in argv. A member started without any launcher, or with an
/// older one, refuses before the command; without values nothing changes.
struct Private<'a> {
    backend: &'a Fake,
    plain: Cell<usize>,
    private: Cell<usize>,
}
impl Backend for Private<'_> {
    fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, CandidateError> {
        self.backend.request(method, path, body)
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
        self.backend.verify_data(receipt, deadline, fresh)
    }
    fn exec(
        &self,
        _id: &str,
        _selected: &ExecSelection,
        _deadline: Instant,
        fresh: &dyn Fn() -> Result<(), CandidateError>,
    ) -> Result<ExecCompletion, CandidateError> {
        fresh()?;
        self.plain.set(self.plain.get() + 1);
        Ok((0, Vec::new(), Vec::new(), Default::default()))
    }
    fn exec_private(
        &self,
        _id: &str,
        command: &PrivateCommand<'_>,
        _deadline: Instant,
        fresh: &dyn Fn() -> Result<(), CandidateError>,
    ) -> Result<ExecCompletion, CandidateError> {
        fresh()?;
        assert_eq!(
            command.argv,
            [
                "/run/hack-environment-launcher",
                "--exec-environment-stdin-v1",
                "tool",
                "$literal; value",
                ""
            ]
        );
        assert!(
            command
                .argv
                .iter()
                .all(|arg| !arg.contains("synthetic-private-canary"))
        );
        assert_eq!(command.workdir, Some("/app"));
        assert_eq!(command.values["TOKEN"], "synthetic-private-canary");
        assert!(command.values_deadline > Instant::now());
        self.private.set(self.private.get() + 1);
        Ok((3, b"out".to_vec(), Vec::new(), Default::default()))
    }
}
#[test]
fn finite_exec_with_fresh_values_runs_privately_behind_the_current_launcher() {
    let source = format!("/storage/hack-environment-launcher/{}", "a".repeat(64));
    let values = BTreeMap::from([("TOKEN".to_owned(), "synthetic-private-canary".to_owned())]);
    for mode in ["current", "plain", "absent", "old"] {
        let fixture = Fixture::new(basic());
        let (graph, mut session) =
            fixture.session(fixture.prepared(json!({"web":{}}), &BTreeMap::new()));
        ready(&mut session, &graph);
        if mode != "absent" {
            let mut state = session.backend.state.borrow_mut();
            let value = state.containers.values_mut().next().unwrap();
            let launcher = if mode == "old" {
                "/storage/hack-environment-launcher/old".to_owned()
            } else {
                source.clone()
            };
            value["HostConfig"]["Mounts"] = json!([{"Type":"bind","Target":"/run/hack-environment-launcher","Source":launcher,"ReadOnly":true}]);
        }
        let backend = Private {
            backend: &session.backend,
            plain: Cell::new(0),
            private: Cell::new(0),
        };
        let fresh = exec::FreshValues {
            values: &values,
            deadline: Instant::now() + Duration::from_secs(60),
            launcher: &source,
        };
        let result = exec::execute_with_environment(
            &backend,
            session.receipt.clone(),
            &selected(),
            Instant::now() + RUN_BUDGET,
            (mode != "plain").then_some(&fresh),
        );
        match mode {
            "current" => {
                let result = result.unwrap();
                assert_eq!(result.exit_code, 3);
                assert_eq!((backend.plain.get(), backend.private.get()), (0, 1));
                let reply = serde_json::to_string(&result).unwrap();
                assert!(!reply.contains("synthetic-private-canary"));
            }
            // Without values: the plain exec, as before.
            "plain" => {
                assert_eq!(result.unwrap().exit_code, 0);
                assert_eq!((backend.plain.get(), backend.private.get()), (1, 0));
            }
            _ => {
                let error = result.err().unwrap();
                assert_eq!(
                    error.code,
                    if mode == "absent" {
                        "graph_service_exec_environment_changed"
                    } else {
                        "graph_service_exec_launcher"
                    },
                    "{mode}"
                );
                assert!(!error.message.contains("synthetic-private-canary"));
                assert_eq!((backend.plain.get(), backend.private.get()), (0, 0));
            }
        }
    }
}

/// HACK-2739 and HACK-2742: only the owner's expired lease wait and its own
/// refused check get pre-effect codes, and those codes pass the requester's
/// closed reply-code filter unchanged.
#[test]
fn the_owners_wait_refusals_have_their_own_pre_effect_codes() {
    use exec::{OwnerCommand, owner_wait_refusal};
    let busy = || CandidateError::new("provider_busy", "held");
    let cases = [
        (
            owner_wait_refusal(busy(), false, OwnerCommand::Exec),
            exec::OWNER_EXEC_LEASE_BUSY,
        ),
        (
            owner_wait_refusal(busy(), false, OwnerCommand::Run),
            exec::OWNER_RUN_LEASE_BUSY,
        ),
        // A refused check wins: the wait ended because of it, before any effect.
        (
            owner_wait_refusal(busy(), true, OwnerCommand::Run),
            exec::OWNER_COMMAND_NOT_STARTED,
        ),
        (
            owner_wait_refusal(refused(), true, OwnerCommand::Exec),
            exec::OWNER_COMMAND_NOT_STARTED,
        ),
    ];
    for (mapped, code) in cases {
        assert_eq!(mapped.code, code);
        assert!(
            (1..=64).contains(&mapped.code.len())
                && mapped
                    .code
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        );
    }
    for code in [
        "provider_acquisition_cancelled",
        "native_graph_foreground",
        "managed_environment_expired",
        "runtime_not_running",
    ] {
        for command in [OwnerCommand::Exec, OwnerCommand::Run] {
            assert_eq!(
                owner_wait_refusal(CandidateError::new(code, "kept"), false, command).code,
                code
            );
        }
    }
}

/// HACK-2739 and HACK-2742: the owner's own wait, on a real flock held as a
/// project stop, ends in each command's lease code (scaled: a 300 ms budget for
/// the owner's 15 s bound).
#[cfg(target_os = "macos")]
#[test]
fn the_owners_lease_wait_expires_with_each_commands_pre_effect_code() {
    use crate::provider::engine::command_lease_tests::{hold_lease_as_project_stop, running_pool};
    let (_home, candidate) = running_pool();
    let (release, holder) = hold_lease_as_project_stop(&candidate, Duration::from_secs(30));
    for (command, code) in [
        (exec::OwnerCommand::Exec, exec::OWNER_EXEC_LEASE_BUSY),
        (exec::OwnerCommand::Run, exec::OWNER_RUN_LEASE_BUSY),
    ] {
        let deadline = Instant::now() + Duration::from_millis(300);
        let refused = exec::owner_command_engine(&candidate, deadline, &|| Ok(()), command)
            .err()
            .unwrap();
        // The exact refusal is asserted only once the deadline has passed (HACK-2741).
        assert!(Instant::now() >= deadline);
        assert_eq!(refused.code, code);
    }
    // HACK-2742 review (L4): each call site passes its own command. `exec::execute`
    // and `exec::interactive` go through `owner_exec_engine`; `run::execute` goes
    // through `run::owner_engine`.
    for (code, refused) in [
        (
            exec::OWNER_EXEC_LEASE_BUSY,
            exec::owner_exec_engine(
                &candidate,
                Instant::now() + Duration::from_millis(300),
                &|| Ok(()),
            )
            .err()
            .unwrap(),
        ),
        (
            exec::OWNER_RUN_LEASE_BUSY,
            run::owner_engine(
                &candidate,
                Instant::now() + Duration::from_millis(300),
                &|| Ok(()),
            )
            .err()
            .unwrap(),
        ),
    ] {
        assert_eq!(refused.code, code);
    }
    release.send(()).unwrap();
    holder.join().unwrap();
}

/// HACK-2742: a pending signal or `hack down` (the owner's check refusing) ends the
/// owner's wait within one backoff step, and the answer says nothing started
/// instead of the plain `refused()` that the CLI reported as "unconfirmed". A
/// check that refuses before the wait gets the same code.
#[cfg(target_os = "macos")]
#[test]
fn a_refused_owner_check_ends_the_wait_as_not_started() {
    use crate::provider::engine::command_lease_tests::{
        hold_lease_as_project_stop, refuses_after, running_pool,
    };
    let (_home, candidate) = running_pool();
    let (release, holder) = hold_lease_as_project_stop(&candidate, Duration::from_secs(30));
    for command in [exec::OwnerCommand::Exec, exec::OwnerCommand::Run] {
        let started = Instant::now();
        let guard = refuses_after(Duration::from_millis(200), "native_graph_foreground");
        let ended = exec::owner_command_engine(
            &candidate,
            started + Duration::from_secs(30),
            &guard,
            command,
        )
        .err()
        .unwrap();
        assert_eq!(ended.code, exec::OWNER_COMMAND_NOT_STARTED);
        assert!(started.elapsed() >= Duration::from_millis(200));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the check did not end the wait: {:?}",
            started.elapsed()
        );
        let at_once = exec::owner_command_engine(
            &candidate,
            Instant::now() + Duration::from_secs(30),
            &|| Err(refused()),
            command,
        )
        .err()
        .unwrap();
        assert_eq!(at_once.code, exec::OWNER_COMMAND_NOT_STARTED);
    }
    release.send(()).unwrap();
    holder.join().unwrap();
}

/// HACK-2742: once the lease is free, a later failure keeps its own code (this
/// fixture's post-acquisition liveness refusal), so only the wait is relabelled.
#[cfg(target_os = "macos")]
#[test]
fn an_owner_failure_after_acquisition_keeps_its_code() {
    use crate::provider::engine::command_lease_tests::{PAST_ACQUISITION, running_pool};
    let (_home, candidate) = running_pool();
    let refused = exec::owner_command_engine(
        &candidate,
        Instant::now() + Duration::from_secs(30),
        &|| Ok(()),
        exec::OwnerCommand::Run,
    )
    .err()
    .unwrap();
    assert_eq!(refused.code, PAST_ACQUISITION, "{}", refused.message);
}
