use super::*;
use hack_vm_agent::container::{ContainerHealthProbeInput, ContainerHealthProbeOutcome};

#[derive(Default)]
struct InitializingDatabase {
    events: Mutex<Vec<String>>,
    probing: Condvar,
}

impl ContainerOps for InitializingDatabase {
    fn run_container(&self, _: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn start_container_gen(
        &self,
        input: &ContainerStartInput,
    ) -> io::Result<ContainerStartGenOutcome> {
        self.events
            .lock()
            .unwrap()
            .push(format!("start {}", input.id));
        Ok(ContainerStartGenOutcome {
            pid: 90,
            generation: 7,
            erofs_mount_us: 5,
            overlay_mount_us: 5,
            start_us: 5,
        })
    }

    fn wait_container(
        &self,
        id: &str,
        generation: u64,
        timeout_ms: u32,
    ) -> io::Result<AgentContainerWaitOutcome> {
        assert_eq!(generation, 7);
        let timeout = Duration::from_millis(u64::from(timeout_ms));
        let failed = if id == "deps" {
            // Force failure during initialization, not before the DB is started.
            let (mut events, _) = self
                .probing
                .wait_timeout_while(self.events.lock().unwrap(), timeout, |events| {
                    !events.iter().any(|e| e == "initializing")
                })
                .unwrap();
            let started = events.iter().any(|e| e == "initializing");
            if started {
                events.push("deps failed".into());
            }
            started
        } else {
            assert_eq!(id, "db");
            thread::sleep(timeout);
            false
        };
        Ok(AgentContainerWaitOutcome {
            exited: failed,
            exit_code: if failed { 23 } else { 0 },
            wait_us: 1,
        })
    }

    fn health_probe_container(
        &self,
        input: &ContainerHealthProbeInput,
    ) -> io::Result<ContainerHealthProbeOutcome> {
        assert_eq!((&*input.id, input.generation), ("db", 7));
        let mut events = self.events.lock().unwrap();
        let ready = events.iter().any(|e| e == "deps failed");
        events.push(if ready { "ready" } else { "initializing" }.into());
        self.probing.notify_all();
        Ok(ContainerHealthProbeOutcome {
            exit_code: if ready { 0 } else { 1 },
            timed_out: false,
            container_exited: false,
            exec_us: 1,
        })
    }

    fn stop_container_with_signal(
        &self,
        id: &str,
        grace_ms: u32,
        signal: ContainerStopSignal,
    ) -> io::Result<ContainerStopOutcome> {
        assert_eq!(grace_ms, 350);
        self.events
            .lock()
            .unwrap()
            .push(format!("stop {id} {signal:?}"));
        Ok(ContainerStopOutcome {
            exit_code: 0,
            stop_us: 10,
        })
    }
}

fn run_with_failed_sibling(readonly: bool, cold: bool) -> Vec<String> {
    let dir = short_temp_dir("hvm-rollback");
    let sock = dir.join("agent.sock");
    let db = Arc::new(InitializingDatabase::default());
    let agent = Arc::new(
        Agent::new(
            "00000000-0000-4000-8000-000000000971".into(),
            "00000000-0000-4000-8000-000000000972".into(),
            "6.18.60".into(),
            Arc::new(FakeSystem::new(&dir)),
        )
        .with_bootstrap(Arc::new(MockBootstrap::default()))
        .with_containers(db.clone()),
    );
    let listener = UnixListener::bind(&sock).unwrap();
    let server = thread::spawn(move || {
        let _ = serve_listener(listener, agent);
    });
    let mut manifest = sample_manifest();
    let mut deps = manifest.services[1].clone();
    deps.id = "deps".into();
    deps.ports.clear();
    deps.wait_for_exit = true;
    manifest.services.push(deps);
    let service = &mut manifest.services[1];
    service.ports.clear();
    service.mounts.push(StackServiceMount {
        source: "/workspace".into(),
        target: "/data".into(),
        readonly,
    });
    service.stop_signal = Some("SIGINT".into());
    service.stop_grace_ms = Some(350);
    service.health_exec_argv = Some(vec!["/ready".into()]);
    service.health_timing = Some(StackHealthTiming {
        interval_ms: Some(200),
        start_interval_ms: Some(200),
        start_period_ms: Some(3_000),
        timeout_ms: Some(1_000),
        retries: Some(3),
    });
    // The API needs only db. A late positive probe must not release it.
    let budget = Duration::from_secs(5);
    let stream = connect_ready_agent(&sock, budget).unwrap();
    let mut session = Session::ready(&stream, budget).unwrap();
    let error = if cold {
        bootstrap_stack_session_until(&mut session, Some(&sock), &manifest, &[], budget, None)
            .unwrap_err()
    } else {
        // An in-place restart reuses the share mounted at bootstrap.
        let share = &manifest.shares[0];
        session
            .configure_mount(share.tag.clone(), share.guest_path.clone(), share.readonly)
            .unwrap();
        let mut restarted = Vec::new();
        let error = run_dag_start(
            &mut session,
            Some(&DagPeers::new(&sock)),
            &manifest,
            &[1, 2, 0],
            &[],
            false,
            "stack_restart",
            "restarting",
            Instant::now() + budget,
            None,
            &mut restarted,
        )
        .unwrap_err();
        assert!(restarted.is_empty());
        error
    };
    let _ = session.shutdown(false);
    drop(session);
    drop(stream);
    server.join().unwrap();
    fs::remove_dir_all(dir).unwrap();
    assert!(
        error
            .to_string()
            .contains("init service 'deps' exited with non-zero code 23"),
        "{error}"
    );
    let events = db.events.lock().unwrap().clone();
    assert!(!events.iter().any(|e| e == "start api"), "{events:?}");
    events
}

#[test]
fn sibling_failure_allows_volume_initialization_then_stops_without_dispatch() {
    let events = run_with_failed_sibling(false, true);
    assert!(
        events.ends_with(&["deps failed".into(), "ready".into(), "stop db Int".into()]),
        "{events:?}"
    );
}

#[test]
fn sibling_failure_still_cancels_read_only_and_restart_probes() {
    for (readonly, cold) in [(true, true), (false, false)] {
        let events = run_with_failed_sibling(readonly, cold);
        assert!(
            events.ends_with(&["initializing".into(), "deps failed".into()]),
            "{events:?}"
        );
    }
}

#[test]
fn rollback_respects_deadline_interrupt_and_full_dependency_order_on_original_session() {
    let dir = short_temp_dir("hvm-rollback");
    let mock = Arc::new(MockContainers::default());
    let agent = Agent::new(
        "00000000-0000-4000-8000-000000000973".into(),
        "00000000-0000-4000-8000-000000000974".into(),
        "6.18.60".into(),
        Arc::new(FakeSystem::new(&dir)),
    )
    .with_containers(mock.clone());
    let mut manifest = sample_manifest();
    let mut init = manifest.services[1].clone();
    init.id = "init".into();
    init.depends_on = vec!["db".into()];
    init.wait_for_exit = true;
    init.ports.clear();
    manifest.services[0].depends_on = vec!["init".into()];
    manifest.services.push(init);
    let mut pending = manifest.services[0].clone();
    pending.id = "pending".into();
    pending.depends_on = vec!["api".into()];
    manifest.services.push(pending);
    let order: Vec<_> = topological_service_waves(&manifest.services)
        .unwrap()
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(order, [1, 2, 0, 3]);
    // Completion order is deliberately different from dependency order.
    let started = ["api", "db", "init"].map(|id| StackServiceState {
        id: id.into(),
        pid: 90,
        erofs_mount_us: 1,
        overlay_mount_us: 1,
        start_us: 1,
        health_checked: false,
        completed_init: id == "init",
        stop_signal: None,
    });
    thread::scope(|scope| {
        let (host, guest) = UnixStream::pair().unwrap();
        scope.spawn(|| hack_vm_agent::serve_connection(guest, &agent));
        let budget = Duration::from_secs(5);
        let mut session = Session::ready_owned(host, budget).unwrap();
        let mut stop = |deadline, interrupted| {
            super::super::startup_rollback::stop_ready(
                &mut session,
                &manifest,
                &order,
                &started,
                deadline,
                Some(&AtomicBool::new(interrupted)),
            );
        };
        stop(Instant::now(), false);
        stop(Instant::now() + budget, true);
        assert!(mock.stopped_order.lock().unwrap().is_empty());
        stop(Instant::now() + budget, false);
        assert_eq!(*mock.stopped_order.lock().unwrap(), ["api", "db"]);
    });
    fs::remove_dir_all(dir).unwrap();
}
