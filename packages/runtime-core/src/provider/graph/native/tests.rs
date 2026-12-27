use super::*;
use crate::project::native::{CompileOptions, ManagedValues};
use std::time::{Duration, Instant};

const OWNER: &str = "cccccccccccccccccccccccccccccccc";
fn request(project: Value, metadata: Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "request_version":1,"project":project.to_string(),
        "env_metadata":{"metadata_version":1,"overlay":null,"overlay_exists":false,
            "workloads":metadata,"inactive_scopes":[]}
    }))
    .unwrap()
}
fn prepare(project: Value, metadata: Value, values: &ManagedValues) -> native_input::Prepared {
    let request = request(project, metadata);
    let namespace = "a".repeat(64);
    let run = "b".repeat(32);
    let scope = native_input::Scope {
        namespace: &namespace,
        run: &run,
    };
    let review = native_input::review(&request, &[], scope).unwrap();
    native_input::prepare(native_input::PrepareOptions {
        compile: CompileOptions {
            request: &request,
            profiles: &[],
            managed_values: values,
        },
        scope,
        expected_review: &review,
        deadline: Instant::now() + Duration::from_secs(60),
    })
    .unwrap()
}
fn image() -> String {
    format!("sha256:{}", "d".repeat(64))
}
fn basic() -> Value {
    json!({"schema_version":1,"name":"fixture","services":{"web":{"image":image()}}})
}

#[test]
fn direct_election_checks_retained_authored_pool_journals() {
    let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
        "native-history-{}-{}",
        std::process::id(),
        crate::next_test_scratch()
    ));
    struct Scratch(std::path::PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let scratch = Scratch(root);
    state::private_directory(&scratch.0).unwrap();
    let candidate = Candidate::discover(&scratch.0).unwrap();
    state::private_directory(&candidate.state_root).unwrap();
    state::private_directory(&candidate.state_root.join("run")).unwrap();
    let prepared = prepare(basic(), json!({"web":{}}), &ManagedValues::new());
    let config = configuration(&prepared, OWNER).unwrap();
    let mut receipt =
        Receipt::preparing(&config, OWNER, "12345678-abcd-abcd-abcd-123456789abc").unwrap();
    let scope = prepared.review().scope();
    let history = |name| super::super::has_pool_history(&candidate, name);
    let other = "f".repeat(64);
    assert!(!history(scope.namespace).unwrap());
    let active = journal::reserve(&candidate, &receipt).unwrap();
    assert!(history(scope.namespace).unwrap());
    assert!(!history(&other).unwrap());
    for resource in receipt.resources.values_mut() {
        resource.phase = "removed".into();
    }
    receipt.phase = Phase::Removed;
    journal::save(&active, &receipt).unwrap();
    assert!(history(scope.namespace).unwrap());
    let archived = archive::directory(&candidate, scope.run).unwrap();
    state::private_directory(archived.parent().unwrap()).unwrap();
    std::fs::rename(active, &archived).unwrap();
    assert!(history(scope.namespace).unwrap());
    assert!(!history(&other).unwrap());
    std::fs::write(archived.join("state.pending"), b"partial").unwrap();
    assert!(history(scope.namespace).is_err());
    assert!(history(&other).is_err());
}

#[test]
fn retirement_requires_removed_same_owner_and_no_pending_work() {
    let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
        "native-pool-retirement-{}-{}",
        std::process::id(),
        crate::next_test_scratch()
    ));
    struct Scratch(std::path::PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let scratch = Scratch(root);
    state::private_directory(&scratch.0).unwrap();
    let candidate = Candidate::discover(&scratch.0).unwrap();
    state::private_directory(&candidate.state_root).unwrap();
    state::private_directory(&candidate.state_root.join("run")).unwrap();
    let prepared = prepare(basic(), json!({"web":{}}), &ManagedValues::new());
    let config = configuration(&prepared, OWNER).unwrap();
    let mut receipt =
        Receipt::preparing(&config, OWNER, "12345678-abcd-abcd-abcd-123456789abc").unwrap();
    let run = receipt.review.scope().run.to_owned();
    let directory = journal::reserve(&candidate, &receipt).unwrap();
    assert!(!retired(&candidate, &run, OWNER).unwrap());
    for resource in receipt.resources.values_mut() {
        resource.phase = "removed".into();
    }
    receipt.phase = Phase::Removed;
    journal::save(&directory, &receipt).unwrap();
    assert!(retired(&candidate, &run, OWNER).unwrap());
    assert!(retired(&candidate, &run, &"d".repeat(32)).is_err());
    std::fs::write(directory.join("storage-call.pending"), b"pending").unwrap();
    assert!(retired(&candidate, &run, OWNER).is_err());
}

#[test]
fn read_selection_needs_the_exact_ready_run_and_live_membership() {
    let prepared = prepare(basic(), json!({"web":{}}), &ManagedValues::new());
    let config = configuration(&prepared, OWNER).unwrap();
    let mut receipt =
        Receipt::preparing(&config, OWNER, "12345678-abcd-abcd-abcd-123456789abc").unwrap();
    let namespace = "a".repeat(64);
    assert!(receipt.ready_run(&namespace).is_err());
    receipt.phase = Phase::ReadyObserved;
    assert!(receipt.ready_run(&namespace).is_err());
    for (index, (key, resource)) in receipt.resources.iter_mut().enumerate() {
        resource.id = Some(format!("{:064x}", index + 1));
        resource.phase = if key.starts_with("container:") {
            "started"
        } else {
            "created"
        }
        .into();
    }
    assert_eq!(receipt.ready_run(&namespace).unwrap(), "b".repeat(32));
    assert!(receipt.ready_run(&"f".repeat(64)).is_err());
    receipt.verify_observation(&receipt).unwrap();
    let mut next = receipt.clone();
    next.phase = Phase::StopIntent;
    next.verify_observation(&receipt).unwrap();
    assert!(receipt.verify_observation(&next).is_err());
    next.resources.get_mut("container:web").unwrap().id = Some("f".repeat(64));
    assert!(next.verify_observation(&receipt).is_err());
    let mut other = receipt.clone();
    other.boot = "87654321-abcd-abcd-abcd-123456789abc".into();
    assert!(other.verify_observation(&receipt).is_err());
}

#[test]
fn recovery_settled_selection_keeps_never_created_members_but_refuses_pending_effects() {
    let prepared = prepare(basic(), json!({"web":{}}), &ManagedValues::new());
    let config = configuration(&prepared, OWNER).unwrap();
    let original =
        Receipt::preparing(&config, OWNER, "12345678-abcd-abcd-abcd-123456789abc").unwrap();
    assert!(original.require_recovery_settled().is_err());
    for phase in [
        Phase::FailedRetained,
        Phase::StopIntent,
        Phase::Stopped,
        Phase::RemovalIntent,
    ] {
        let mut receipt = original.clone();
        receipt.phase = phase;
        receipt.require_recovery_settled().unwrap();
        for settled in ["created", "started", "stopped", "removed"] {
            let mut next = receipt.clone();
            let resource = next.resources.get_mut("container:web").unwrap();
            resource.id = Some("1".repeat(64));
            resource.phase = settled.into();
            next.require_recovery_settled().unwrap();
        }
        for pending in [
            "create-intent",
            "start-intent",
            "uncertain",
            "stop-intent",
            "remove-intent",
        ] {
            let mut next = receipt.clone();
            let resource = next.resources.get_mut("container:web").unwrap();
            resource.id = Some("1".repeat(64));
            resource.phase = pending.into();
            assert!(next.require_recovery_settled().is_err(), "{pending}");
        }
        let mut wire = serde_json::to_value(&receipt).unwrap();
        wire["failure"] = json!({"service":"web","observation":{"state":"exited","code":7}});
        let failed: Receipt = serde_json::from_value(wire).unwrap();
        failed.require_recovery_settled().unwrap();
    }
    let mut removed = original;
    removed.phase = Phase::Removed;
    assert!(removed.require_recovery_settled().is_err());
    for resource in removed.resources.values_mut() {
        resource.phase = "removed".into();
    }
    removed.require_recovery_settled().unwrap();
}
fn two_bridges() -> Value {
    json!({"schema_version":1,"name":"fixture","networks":{"outbound":{"internal":false},"inside":{"internal":true}},"services":{
        "db":{"image":image(),"networks":{"inside":{"aliases":["db-reader"]}}},
        "web":{"image":image(),"networks":{"inside":{},"outbound":{"aliases":["web-public"]}}}
    }})
}

#[test]
fn selected_two_bridge_aliases_lower_to_distinct_owned_resources_and_receipt_five() {
    let prepared = prepare(
        two_bridges(),
        json!({"db":{},"web":{}}),
        &ManagedValues::new(),
    );
    let config = configuration(&prepared, OWNER).unwrap();
    let resources = config.resources();
    assert_eq!(resources.len(), 4);
    assert!(!resources["network:inside"].outbound);
    assert!(resources["network:outbound"].outbound);
    assert_ne!(
        resources["network:inside"].name,
        resources["network:outbound"].name
    );
    assert_eq!(
        resources["container:db"].networks.as_ref().unwrap(),
        &["inside"]
    );
    assert_eq!(
        resources["container:web"].networks.as_ref().unwrap(),
        &["inside", "outbound"]
    );
    let inside = &resources["network:inside"].name;
    let outbound = &resources["network:outbound"].name;
    assert_eq!(
        config.containers()["db"]["NetworkingConfig"]["EndpointsConfig"][inside]["Aliases"],
        json!(["db", "db-reader"])
    );
    assert_eq!(
        config.containers()["web"]["NetworkingConfig"]["EndpointsConfig"][outbound]["Aliases"],
        json!(["web", "web-public"])
    );
    let receipt =
        Receipt::preparing(&config, OWNER, "12345678-abcd-abcd-abcd-123456789abc").unwrap();
    let wire = serde_json::to_value(&receipt).unwrap();
    assert_eq!(wire["version"], 5);
    assert!(
        wire["resources"]["network:inside"]
            .as_object()
            .unwrap()
            .get("outbound")
            .is_none()
    );
    assert_eq!(wire["resources"]["network:outbound"]["outbound"], true);
    assert!(receipt.validate(receipt.review.scope().run, OWNER).is_ok());
    #[cfg(target_os = "macos")]
    assert!(receipt.require_recovery_ready().is_err());
    let mut crossed = serde_json::to_value(&receipt).unwrap();
    crossed["topology"]["attachments"]["db"]["inside"] = json!(["wrong"]);
    let crossed: Receipt = serde_json::from_value(crossed).unwrap();
    assert!(crossed.check_binding(&receipt).is_err());
    let mut old = serde_json::to_value(&receipt).unwrap();
    old["version"] = json!(2);
    assert!(serde_json::from_value::<Receipt>(old).is_err());
}

struct Fake<'a> {
    configs: &'a BTreeMap<String, Value>,
    intents: Vec<String>,
    started: Vec<String>,
}
impl Driver for Fake<'_> {
    fn record(&mut self, event: Event<'_>) -> Result<(), CandidateError> {
        if let Event::StartIntent { service } = event {
            self.intents.push(service.into());
        }
        Ok(())
    }
    fn start(&mut self, service: &str) -> Result<(), CandidateError> {
        assert_eq!(self.intents.last().map(String::as_str), Some(service));
        assert!(self.configs.contains_key(service));
        self.started.push(service.into());
        Ok(())
    }
    fn observe(&mut self, service: &str) -> Result<Observation, CandidateError> {
        Ok(if matches!(service, "z.seed" | "z.check") {
            Observation::Exited { code: 0 }
        } else {
            Observation::Running {
                health: Health::Healthy,
            }
        })
    }
}

#[test]
fn persistent_sqlite_corpus_preserves_source_commands_drop_all_and_fresh_job_starts() {
    // This executes the real compiler/lowerer and scheduler with observations only.
    // The SQL programs are source-pinned for the later real native acceptance; no
    // test here claims that synthetic observations executed SQLite or Engine effects.
    let project: Value = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/native-persistent-sqlite.json"
    ))
    .unwrap();
    let prepared = prepare(
        project.clone(),
        json!({"a.db":{},"b.web":{},"z.seed":{},"z.check":{}}),
        &ManagedValues::new(),
    );
    let config = configuration(&prepared, OWNER).unwrap();
    assert_eq!(config.storage, BTreeSet::from(["database".into()]));
    assert_eq!(
        config.data_mounts.keys().collect::<Vec<_>>(),
        vec!["a.db", "z.seed"]
    );
    assert_eq!(
        config.graph.services["a.db"].dependencies["z.seed"],
        Condition::Completed
    );
    assert_eq!(
        config.graph.services["b.web"].dependencies["a.db"],
        Condition::Healthy
    );
    assert_eq!(
        config.graph.services["z.check"].dependencies["b.web"],
        Condition::Healthy
    );
    assert_eq!(config.resources.len(), 5);
    assert!(
        config
            .resources
            .values()
            .all(|resource| resource.kind != Kind::Volume)
    );
    for (name, value) in &config.configs {
        let authored = project["services"]
            .get(name)
            .or_else(|| project["jobs"].get(name))
            .unwrap();
        assert_eq!(value["Cmd"], authored["command"]["exec"]);
        assert_eq!(value["Entrypoint"], json!([]));
        assert_eq!(value["HostConfig"]["CapDrop"], json!(["ALL"]));
        assert_eq!(
            value["HostConfig"]["SecurityOpt"],
            json!(["no-new-privileges"])
        );
        assert!(value.get("User").is_none());
        assert!(
            value["HostConfig"]["PortBindings"]
                .as_object()
                .is_none_or(|bindings| bindings.is_empty())
        );
    }
    for _compute_attempt in 0..2 {
        let mut driver = Fake {
            configs: &config.configs,
            intents: vec![],
            started: vec![],
        };
        execution::run(&config.graph, &mut driver, Duration::from_secs(2)).unwrap();
        assert_eq!(
            driver
                .started
                .iter()
                .filter(|name| name.as_str() == "z.seed")
                .count(),
            1
        );
        let position = |name: &str| {
            driver
                .started
                .iter()
                .position(|started| started == name)
                .unwrap()
        };
        assert!(position("z.seed") < position("a.db"));
        assert!(position("a.db") < position("b.web"));
        assert!(position("b.web") < position("z.check"));
    }
}

#[test]
fn real_compiler_native_configs_feed_jobs_readiness_and_exact_process_driver() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/native-plan-graph-core.json"
    ))
    .unwrap();
    let mut project = fixture["project"].clone();
    project["services"]["a.web"]["image"] = json!(image());
    project["jobs"]["z.seed"]["image"] = json!(image());
    let prepared = prepare(
        project,
        json!({"a.web":{},"z.seed":{}}),
        &ManagedValues::new(),
    );
    let lowered = configuration(&prepared, OWNER).unwrap();
    let web = &lowered.containers()["a.web"];
    assert_eq!(web["Cmd"], fixture["native"]["command"]);
    assert_eq!(web["Entrypoint"], json!([]));
    assert_eq!(web["Env"], json!(["MESSAGE=$literal"]));
    assert_eq!(web["Healthcheck"]["Test"], fixture["native"]["health_test"]);
    assert_eq!(web["Healthcheck"]["Interval"], 1_000_000_000u64);
    assert_eq!(web["Healthcheck"]["Timeout"], 100_000_000u64);
    // HACK-2443: authored readiness has no startup cadence, so every check gets the fast one.
    assert_eq!(
        web["Healthcheck"]["StartInterval"],
        crate::project::DEFAULT_START_INTERVAL_NANOS
    );
    assert_eq!(
        web["Healthcheck"]["StartPeriod"],
        crate::project::DEFAULT_START_PERIOD_NANOS
    );
    assert_eq!(
        lowered.containers()["z.seed"]["Cmd"],
        fixture["native"]["job_command"]
    );
    assert_eq!(web["Labels"]["io.hack-local.input-kind"], "native");
    assert_eq!(
        web["Labels"]["io.hack-local.plan"],
        lowered.review().review_id()
    );
    for (key, value) in [
        (
            "NetworkMode",
            json!("hkn-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-network-0"),
        ),
        ("Memory", json!(0)),
        ("NanoCpus", json!(0)),
        ("Mounts", json!([])),
        ("CapDrop", json!(["ALL"])),
        ("SecurityOpt", json!(["no-new-privileges"])),
    ] {
        assert_eq!(web["HostConfig"][key], value);
    }
    assert!(
        lowered
            .resources()
            .values()
            .all(|r| r.name.starts_with("hkn-"))
    );
    let network = &lowered.resources()["network:default"];
    assert_eq!(network.kind, Kind::Network);
    assert!(network.outbound);
    assert_eq!(
        web["NetworkingConfig"]["EndpointsConfig"][&network.name]["Aliases"],
        json!(["a.web"])
    );
    assert_eq!(
        lowered.resources()["container:a.web"].networks,
        Some(vec!["default".into()])
    );
    assert!(
        check_network_request(
            &crate::provider::NetworkIntent::Isolated,
            lowered.resources()
        )
        .is_err()
    );
    check_network_request(
        &crate::provider::NetworkIntent::Internet,
        lowered.resources(),
    )
    .unwrap();
    let mut driver = Fake {
        configs: lowered.containers(),
        intents: Vec::new(),
        started: Vec::new(),
    };
    execution::run(lowered.graph(), &mut driver, Duration::from_secs(1)).unwrap();
    assert_eq!(driver.started, ["z.seed", "a.web"]);
}

#[test]
fn omission_empty_override_and_whole_second_shutdown_remain_distinct() {
    let prepared = prepare(basic(), json!({"web":{}}), &ManagedValues::new());
    let omitted = configuration(&prepared, OWNER).unwrap();
    for key in [
        "Cmd",
        "Entrypoint",
        "Env",
        "StopSignal",
        "StopTimeout",
        "Healthcheck",
        "WorkingDir",
    ] {
        assert!(omitted.containers()["web"].get(key).is_none());
    }
    let mut project = basic();
    project["services"]["web"]["command"] = json!({"exec":["/bin/echo","$X"]});
    project["services"]["web"]["entrypoint"] = json!({"exec":[]});
    project["services"]["web"]["init"] = json!(true);
    project["services"]["web"]["shutdown"] = json!({"signal":"SIGINT","grace":"2s"});
    let prepared = prepare(project, json!({"web":{}}), &ManagedValues::new());
    let configured = configuration(&prepared, OWNER).unwrap();
    let web = &configured.containers()["web"];
    assert_eq!(web["Entrypoint"], json!([]));
    assert_eq!(web["Cmd"], json!(["/bin/echo", "$X"]));
    assert_eq!(web["HostConfig"]["Init"], true);
    assert_eq!(web["StopSignal"], "SIGINT");
    assert_eq!(web["StopTimeout"], 2);
}

#[test]
fn mutable_images_subsecond_shutdown_and_owner_shapes_refuse() {
    for (pointer, value) in [
        ("/services/web/image", json!("latest")),
        ("/services/web/shutdown", json!({"grace":"1500ms"})),
        ("/services/web/shutdown", json!({"grace":"31s"})),
    ] {
        let mut project = basic();
        project["services"]["web"][pointer.rsplit('/').next().unwrap()] = value;
        let prepared = prepare(project, json!({"web":{}}), &ManagedValues::new());
        assert_eq!(
            configuration(&prepared, OWNER).err().unwrap().code,
            "native_graph_admission"
        );
    }
    let prepared = prepare(basic(), json!({"web":{}}), &ManagedValues::new());
    assert_eq!(
        configuration(&prepared, "owner").err().unwrap().code,
        "native_graph_admission"
    );
}

#[test]
fn custom_source_refuses_before_native_private_preparation() {
    let mut project = basic();
    project["services"]["web"]["environment"] = json!({"TOKEN":{"env_ref":"TOKEN"}});
    let metadata = json!({"web":{"TOKEN":{"scope":"global","secret":true}}});
    let namespace = "a".repeat(64);
    let run = "b".repeat(32);
    let scope = native_input::Scope {
        namespace: &namespace,
        run: &run,
    };
    let valid = request(project.clone(), metadata.clone());
    let review = native_input::review(&valid, &[], scope).unwrap();
    project["source"] = json!({"root":"./other"});
    let unsupported = request(project, metadata);
    assert_eq!(
        native_input::review(&unsupported, &[], scope)
            .err()
            .unwrap()
            .code,
        "native_graph_subset"
    );
    let values = BTreeMap::from([(
        "web".into(),
        BTreeMap::from([("TOKEN".into(), "synthetic-source-private-canary".into())]),
    )]);
    let before = values.clone();
    assert_eq!(
        native_input::prepare(native_input::PrepareOptions {
            compile: CompileOptions {
                request: &unsupported,
                profiles: &[],
                managed_values: &values,
            },
            scope,
            expected_review: &review,
            deadline: Instant::now() + Duration::from_secs(60),
        })
        .err()
        .unwrap()
        .code,
        "native_graph_subset"
    );
    assert_eq!(values, before);
}

#[cfg(feature = "environment-launcher")]
#[test]
fn managed_values_never_enter_public_create_configuration() {
    let values = BTreeMap::from([(
        "web".into(),
        BTreeMap::from([("TOKEN".into(), "synthetic-native-private-canary".into())]),
    )]);
    let prepared = prepare(
        basic(),
        json!({"web":{"TOKEN":{"scope":"web","secret":true}}}),
        &values,
    );
    let configured = configuration(&prepared, OWNER).unwrap();
    let bytes = serde_json::to_string(configured.containers()).unwrap();
    assert!(!bytes.contains("synthetic-native-private-canary"));
    assert!(configured.containers()["web"].get("Env").is_none());
    let (_, pending) = prepared.into_parts().unwrap();
    assert_eq!(pending.len(), 1);
}

/// HACK-2908: a routed project prepared for a publishing owner.
fn prepare_routed(project: Value) -> native_input::Prepared {
    let request = request(project, json!({"web":{}, "api":{}}));
    let namespace = "a".repeat(64);
    let run = "b".repeat(32);
    let scope = native_input::Scope {
        namespace: &namespace,
        run: &run,
    };
    let permit = crate::project::native::RoutePermit::publishing_owner();
    let values = ManagedValues::new();
    let review = native_input::Review::new(
        scope,
        crate::project::native::review_routed(&request, &[], &permit)
            .unwrap()
            .review_identity(),
    )
    .unwrap();
    native_input::prepare_routed(
        native_input::PrepareOptions {
            compile: CompileOptions {
                request: &request,
                profiles: &[],
                managed_values: &values,
            },
            scope,
            expected_review: &review,
            deadline: Instant::now() + Duration::from_secs(60),
        },
        &permit,
    )
    .unwrap()
}

#[test]
fn shared_aliases_require_the_current_bridge_and_ready_journal_of_either_format() {
    use super::super::{bridges::Assignment, tests::Fixture};
    use crate::provider::hostname_authority::aliases::Aliases;
    let fixture = Fixture::new();
    let candidate = Candidate::discover(&fixture.0).unwrap();
    state::private_directory(&candidate.state_root).unwrap();
    state::private_directory(&candidate.state_root.join("run")).unwrap();
    let boot = "12345678-abcd-abcd-abcd-123456789abc";
    let prepared = prepare_routed(json!({"schema_version":1,"name":"fixture",
        "services":{"web":{"image":image()},"api":{"image":image()}},
        "routes":{"http":{"web":{"service":"web","port":80,"hostname":"project"}}}}));
    let config = configuration(&prepared, OWNER).unwrap();
    let mut native = Receipt::preparing(&config, OWNER, boot).unwrap();
    let native_root = journal::reserve(&candidate, &native).unwrap();
    native.phase = Phase::ReadyObserved;
    for (index, r) in native.resources.values_mut().enumerate() {
        r.id = Some(format!("{:064x}", index + 1));
        r.phase = if r.kind == Kind::Container {
            "started"
        } else {
            "created"
        }
        .into();
    }
    journal::save(&native_root, &native).unwrap();

    let run = "a".repeat(32);
    let compose_root = directory(&candidate, &run).unwrap();
    state::private_directory(&compose_root).unwrap();
    let compose: super::super::Receipt = serde_json::from_value(json!({
        "version":1,"run":run,"owner":OWNER,"namespace":"c".repeat(64),
        "plan_id":"d".repeat(64),"phase":"ready-observed","readiness":{"web":"started"},
        "resources":{"container:web":{"key":"web","kind":"container",
            "name":format!("hkg-{run}-container-0"),"id":"e".repeat(64),
            "phase":"started","image":image(),"routing":{"port":80,
            "hostnames":["web.shop.hack.local"],"project_host":"shop.hack.local"}}}
    }))
    .unwrap();
    state::write(&compose_root.join("state.json"), &compose).unwrap();
    let mut names = Aliases::default();
    for (run, root, resource) in [
        (
            native.review.scope().run,
            native_root,
            &native.resources["container:web"],
        ),
        (
            run.as_str(),
            compose_root,
            &compose.resources["container:web"],
        ),
    ] {
        let assignment = Assignment {
            run: run.into(),
            reservation: "f".repeat(32),
            service: "web".into(),
            generation: "c".repeat(64),
            container_id: resource.id.clone().unwrap(),
            network_id: "e".repeat(64),
            boot_id: boot.into(),
            phase: "running".into(),
            loopback_port: None,
            relay: Some(relay::Relay {
                transport: relay::Transport::ReservationV1,
                launch_serial: 1,
                target_pid: 42,
                target_start: 123,
                binary_sha256: "f".repeat(64),
                port: 80,
            }),
        };
        let hosts = &resource.routing.as_ref().unwrap().hostnames;
        let read = |owner: &str, boot: &str, hosts: &[String]| {
            assignment.published_route(&candidate, owner, boot, hosts)
        };
        let found = read(OWNER, boot, hosts).unwrap();
        let route = found.routing.unwrap();
        names.add(
            hosts[0].clone(),
            Some(&found.key),
            run,
            route.project_host.as_deref(),
        );
        assert!(read(&"d".repeat(32), boot, hosts).is_none());
        assert!(read(OWNER, "87654321-abcd-abcd-abcd-123456789abc", hosts).is_none());
        assert!(read(OWNER, boot, &["wrong.hack.local".into()]).is_none());
        fs::write(root.join("state.pending"), b"pending").unwrap();
        assert!(read(OWNER, boot, hosts).is_none());
    }
    assert_eq!(
        names.names(),
        ["web.fixture.localhost", "web.shop.localhost"]
    );
}

#[test]
fn a_publishing_owners_route_reaches_its_resource_and_a_valid_receipt() {
    let routed = json!({"schema_version":1,"name":"fixture",
        "services":{"web":{"image":image()},"api":{"image":image()}},
        "routes":{"http":{"web":{"service":"web","port":80,"hostname":"project"}}}});
    let prepared = prepare_routed(routed);
    let config = configuration(&prepared, OWNER).unwrap();
    let expected = crate::project::RoutingPlan {
        project_host: None,
        hostnames: vec!["fixture.hack.local".into()],
        port: 80,
    };
    assert_eq!(
        config.resources()["container:web"].routing.as_ref(),
        Some(&expected)
    );
    assert!(config.resources()["container:api"].routing.is_none());
    assert!(config.resources()["network:default"].routing.is_none());
    let boot = "12345678-abcd-abcd-abcd-123456789abc";
    let receipt = Receipt::preparing(&config, OWNER, boot).unwrap();
    let run = "b".repeat(32);
    receipt.validate(&run, OWNER).unwrap();
    // The journal accepts one reviewed route, never a second or a malformed one.
    let mut second = receipt.clone();
    second.resources.get_mut("container:api").unwrap().routing = Some(expected.clone());
    assert!(second.validate(&run, OWNER).is_err());
    for broken in [
        crate::project::RoutingPlan {
            project_host: None,
            hostnames: vec![],
            port: 80,
        },
        crate::project::RoutingPlan {
            project_host: None,
            hostnames: vec!["Fixture.hack.local".into()],
            port: 80,
        },
        crate::project::RoutingPlan {
            project_host: None,
            hostnames: vec!["fixture.hack.local".into()],
            port: 0,
        },
    ] {
        let mut changed = receipt.clone();
        changed.resources.get_mut("container:web").unwrap().routing = Some(broken);
        assert!(changed.validate(&run, OWNER).is_err());
    }
    let mut network = receipt.clone();
    network
        .resources
        .get_mut("network:default")
        .unwrap()
        .routing = Some(expected);
    assert!(network.validate(&run, OWNER).is_err());
}

#[test]
fn an_ordinary_owner_still_refuses_the_same_routed_project() {
    let routed = json!({"schema_version":1,"name":"fixture",
        "services":{"web":{"image":image()}},
        "routes":{"http":{"web":{"service":"web","port":80,"hostname":"project"}}}});
    let request = request(routed, json!({"web":{}}));
    let namespace = "a".repeat(64);
    let run = "b".repeat(32);
    let scope = native_input::Scope {
        namespace: &namespace,
        run: &run,
    };
    assert_eq!(
        native_input::review(&request, &[], scope).unwrap_err().code,
        "native_graph_subset"
    );
}
