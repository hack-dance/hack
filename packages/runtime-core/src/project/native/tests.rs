use super::*;
use crate::project::execution::{self, Driver, Event, Health, Observation};
use serde_json::{Value, json};
use std::time::Duration;

fn request(project: &Value, metadata: Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "request_version":1,
        "project":serde_json::to_string(project).unwrap(),
        "env_metadata":{
            "metadata_version":1,"overlay":null,"overlay_exists":false,
            "workloads":metadata,"inactive_scopes":[]
        }
    }))
    .unwrap()
}

fn lower(
    project: &Value,
    metadata: Value,
    values: &ManagedValues,
) -> Result<NativeInputs, CandidateError> {
    compile(CompileOptions {
        request: &request(project, metadata),
        profiles: &[],
        managed_values: values,
    })
}

fn basic() -> Value {
    json!({"schema_version":1,"name":"fixture","services":{"web":{"image":"fixture/web:1"}}})
}

#[test]
fn source_root_subset_refuses_review_before_any_private_copy() {
    let metadata = json!({"web":{"TOKEN":{"scope":"global","secret":true}}});
    let values = BTreeMap::from([(
        "web".into(),
        BTreeMap::from([("TOKEN".into(), "synthetic-private-source-root".into())]),
    )]);
    let mut project = basic();
    project["source"] = json!({"root":".","mode":"host-mounted"});
    let bytes = request(&project, metadata.clone());
    let original = values.clone();
    PRIVATE_COPIES.with(|copies| copies.set(0));
    let inputs = lower(&project, metadata.clone(), &values).unwrap();
    assert_eq!(inputs.source.root, ".");
    assert_eq!(PRIVATE_COPIES.with(std::cell::Cell::get), 1);
    assert!(review(&bytes, &[]).is_ok());

    project["source"]["root"] = json!("subdir");
    let error = review(&request(&project, metadata.clone()), &[]).unwrap_err();
    assert_eq!(error.code, "native_graph_subset");
    PRIVATE_COPIES.with(|copies| copies.set(0));
    refusal(lower(&project, metadata, &values), "native_graph_subset");
    assert_eq!(PRIVATE_COPIES.with(std::cell::Cell::get), 0);
    assert_eq!(values, original);
}

#[test]
fn one_read_only_host_mounted_source_is_lowered_without_snapshot_or_share_effects() {
    let mut project = basic();
    project["source"] = json!({"root":".","mode":"host-mounted"});
    project["services"]["web"]["mounts"] =
        json!([{"source":"src","target":"/app","access":"read-only"}]);
    let selected = lower(&project, json!({"web":{}}), &BTreeMap::new()).unwrap();
    assert_eq!(
        selected.workloads["web"].source_mount,
        Some(SourceMount {
            source: "src".into(),
            target: "/app".into()
        })
    );
    assert!(review(&request(&project, json!({"web":{}})), &[]).is_ok());
    for mounts in [
        json!([{"source":"src","target":"/app","access":"read-write"}]),
        json!([{"source":"src","target":"/app","access":"read-only"},{"source":"other","target":"/other","access":"read-only"}]),
    ] {
        project["services"]["web"]["mounts"] = mounts;
        refusal(
            lower(&project, json!({"web":{}}), &BTreeMap::new()),
            "native_graph_subset",
        );
    }
}

fn refusal(result: Result<NativeInputs, CandidateError>, code: &str) {
    let error = match result {
        Ok(_) => panic!("expected refusal"),
        Err(error) => error,
    };
    assert_eq!(error.code, code);
    let encoded = serde_json::to_string(&error).unwrap();
    assert!(!encoded.contains("synthetic-private"));
    assert!(!encoded.contains("authored-canary"));
}

#[test]
fn authored_file_presence_refuses_before_private_copies_even_empty_or_inactive() {
    let values = BTreeMap::from([(
        "web".into(),
        BTreeMap::from([("TOKEN".into(), "synthetic-private-file".into())]),
    )]);
    for (field, definition) in [
        ("configs", json!({})),
        ("secrets", json!({})),
        ("configs", json!({"unused":{"file":"authored-canary"}})),
        ("secrets", json!({"token":{"env_ref":"TOKEN"}})),
    ] {
        let mut project = basic();
        project[field] = definition;
        let input = request(
            &project,
            json!({"web":{"TOKEN":{"scope":"web","secret":true}}}),
        );
        assert!(hack_config_compiler::environment::plan(&input, &[]).complete());
        PRIVATE_COPIES.with(|copies| copies.set(0));
        refusal(review_inputs(&input, &[]), "native_graph_subset");
        refusal(
            compile(CompileOptions {
                request: &input,
                profiles: &[],
                managed_values: &values,
            }),
            "native_graph_subset",
        );
        assert_eq!(PRIVATE_COPIES.with(std::cell::Cell::get), 0);
    }
    let mut project = basic();
    project["profiles"] = json!(["dev"]);
    project["configs"] = json!({"settings":{"file":"authored-canary"}});
    project["jobs"] = json!({"inactive":{"image":"reader","profiles":["dev"],"mounts":[{"config":"settings","target":"/settings","access":"read-only"}]}});
    let input = request(
        &project,
        json!({"web":{"TOKEN":{"scope":"web","secret":true}},"inactive":{}}),
    );
    assert!(hack_config_compiler::environment::plan(&input, &[]).complete());
    PRIVATE_COPIES.with(|copies| copies.set(0));
    refusal(review_inputs(&input, &[]), "native_graph_subset");
    refusal(
        compile(CompileOptions {
            request: &input,
            profiles: &[],
            managed_values: &values,
        }),
        "native_graph_subset",
    );
    assert_eq!(PRIVATE_COPIES.with(std::cell::Cell::get), 0);
}

#[test]
fn direct_compile_and_review_enforce_owning_byte_bounds_before_raw_file_scan() {
    let mut project = basic();
    project["configs"] = json!({});
    let input = request(&project, json!({"web":{}}));
    assert!(hack_config_compiler::environment::plan(&input, &[]).complete());

    // Valid JSON with trailing whitespace would reach the raw empty-config fence
    // if the owning request-size preflight no longer ran first.
    let mut outer_oversized = input.clone();
    outer_oversized.resize(hack_config_compiler::local::MAX_REQUEST_BYTES + 1, b' ');
    let mut inner_request: Value = serde_json::from_slice(&input).unwrap();
    let mut authored = project.to_string();
    authored.extend(std::iter::repeat_n(
        ' ',
        hack_config_compiler::MAX_INPUT_BYTES + 1 - authored.len(),
    ));
    inner_request["project"] = json!(authored);
    let inner_oversized = serde_json::to_vec(&inner_request).unwrap();
    assert!(inner_oversized.len() < hack_config_compiler::local::MAX_REQUEST_BYTES);
    let values = ManagedValues::new();
    for input in [&outer_oversized, &inner_oversized] {
        PRIVATE_COPIES.with(|copies| copies.set(0));
        refusal(
            compile(CompileOptions {
                request: input,
                profiles: &[],
                managed_values: &values,
            }),
            "native_graph_compile",
        );
        let error = review(input, &[]).unwrap_err();
        assert_eq!(error.code, "native_graph_compile");
        assert_eq!(PRIVATE_COPIES.with(std::cell::Cell::get), 0);
    }
}

#[test]
fn late_workload_and_binding_refusals_never_copy_private_values() {
    let project = json!({"schema_version":1,"name":"fixture","services":{
        "a.first":{"image":"first"},"z.last":{"image":"last"}
    }});
    let metadata = json!({
        "a.first":{"TOKEN":{"scope":"a.first","secret":true}},
        "z.last":{"LATE":{"scope":"z.last","secret":true}}
    });
    let values = BTreeMap::from([
        (
            "a.first".into(),
            BTreeMap::from([("TOKEN".into(), "synthetic-private-first".into())]),
        ),
        (
            "z.last".into(),
            BTreeMap::from([("LATE".into(), "synthetic-private-last".into())]),
        ),
    ]);
    let originals = values.clone();

    // Positive control: real compiler selection reaches the private copy pass.
    PRIVATE_COPIES.with(|copies| copies.set(0));
    let selected = lower(&project, metadata.clone(), &values).unwrap();
    assert_eq!(PRIVATE_COPIES.with(std::cell::Cell::get), 2);
    assert_eq!(selected.managed_environment, values);
    drop(selected);

    let mut unsupported = project.clone();
    unsupported["services"]["z.last"]["entrypoint"] = json!({"exec":[]});
    let mut missing = values.clone();
    missing.get_mut("z.last").unwrap().clear();
    let mut extra = values.clone();
    extra
        .get_mut("z.last")
        .unwrap()
        .insert("UNSELECTED".into(), "synthetic-private-extra".into());
    let mut oversized = values.clone();
    oversized
        .get_mut("z.last")
        .unwrap()
        .insert("LATE".into(), "x".repeat(32 * 1024));
    for (authored, selected, code) in [
        (&unsupported, &values, "native_graph_subset"),
        (&project, &missing, "native_graph_environment"),
        (&project, &extra, "native_graph_environment"),
        (&project, &oversized, "native_graph_environment"),
    ] {
        let request = request(authored, metadata.clone());
        assert!(hack_config_compiler::environment::plan(&request, &[]).complete());
        PRIVATE_COPIES.with(|copies| copies.set(0));
        refusal(
            compile(CompileOptions {
                request: &request,
                profiles: &[],
                managed_values: selected,
            }),
            code,
        );
        assert_eq!(PRIVATE_COPIES.with(std::cell::Cell::get), 0);
    }
    assert_eq!(values, originals);
}

#[derive(Default)]
struct Fake {
    starts: Vec<String>,
    intents: Vec<String>,
    states: BTreeMap<String, Observation>,
    ready: bool,
}

#[test]
fn authored_network_intent_refuses_before_private_copy_even_when_inactive() {
    let metadata = json!({"web":{"TOKEN":{"scope":"web","secret":true}}});
    let values = BTreeMap::from([(
        "web".into(),
        BTreeMap::from([("TOKEN".into(), "synthetic-private-network".into())]),
    )]);
    // Network-free callers still reach the existing private delivery owner.
    PRIVATE_COPIES.with(|copies| copies.set(0));
    let accepted = lower(&basic(), metadata.clone(), &values).unwrap();
    assert_eq!(PRIVATE_COPIES.with(std::cell::Cell::get), 1);
    assert_eq!(accepted.managed_environment, values);
    for field in [
        json!({"networks":{"private":{"internal":true}}}),
        json!({"networks":{}}),
        json!({"services":{"web":{"image":"fixture/web:1","networks":{"default":{}}}}}),
        json!({"profiles":["disabled"],"jobs":{"offline":{"image":"fixture/job:1","profiles":["disabled"],"networks":{"default":{"aliases":["offline-alias"]}}}}}),
    ] {
        let mut project = basic();
        project
            .as_object_mut()
            .unwrap()
            .extend(field.as_object().unwrap().clone());
        let mut declared_metadata = metadata.clone();
        if project["jobs"]["offline"].is_object() {
            // Compiler metadata covers every declaration, including inactive jobs.
            declared_metadata["offline"] = json!({});
        }
        let request = request(&project, declared_metadata);
        assert!(hack_config_compiler::environment::plan(&request, &[]).complete());
        PRIVATE_COPIES.with(|copies| copies.set(0));
        refusal(
            compile(CompileOptions {
                request: &request,
                profiles: &[],
                managed_values: &values,
            }),
            "native_graph_subset",
        );
        assert_eq!(PRIVATE_COPIES.with(std::cell::Cell::get), 0);
        refusal(
            review(&request, &[]).map(|_| unreachable!()),
            "native_graph_subset",
        );
    }
}
impl Driver for Fake {
    fn record(&mut self, event: Event<'_>) -> Result<(), CandidateError> {
        match event {
            Event::StartIntent { service } => self.intents.push(service.into()),
            Event::Ready => self.ready = true,
            _ => {}
        }
        Ok(())
    }
    fn start(&mut self, service: &str) -> Result<(), CandidateError> {
        assert!(self.intents.iter().any(|intent| intent == service));
        assert!(!self.starts.iter().any(|started| started == service));
        self.starts.push(service.into());
        Ok(())
    }
    fn observe(&mut self, service: &str) -> Result<Observation, CandidateError> {
        Ok(self.states[service])
    }
}

#[test]
fn real_compiler_core_matches_nc03_contract_without_compose_escaping() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/native-plan-graph-core.json"
    ))
    .unwrap();
    let compiler = hack_config_compiler::environment::plan(
        &request(&fixture["project"], json!({"a.web":{},"z.seed":{}})),
        &[],
    );
    let PlanResult::Success {
        plan,
        environment_plan,
        ..
    } = compiler
    else {
        panic!("shared fixture must compile")
    };
    assert_eq!(serde_json::to_value(plan).unwrap(), fixture["plan"]);
    assert_eq!(
        serde_json::to_value(environment_plan).unwrap(),
        fixture["environment_plan"]
    );
    let inputs = lower(
        &fixture["project"],
        json!({"a.web":{},"z.seed":{}}),
        &BTreeMap::new(),
    )
    .unwrap();
    let web = &inputs.workloads["a.web"];
    assert_eq!(json!(web.command), fixture["native"]["command"]);
    assert_eq!(json!(web.entrypoint), fixture["native"]["entrypoint"]);
    assert_eq!(json!(web.environment), fixture["native"]["environment"]);
    assert_eq!(
        json!(web.readiness.as_ref().unwrap().test),
        fixture["native"]["health_test"]
    );
    assert_eq!(web.readiness.as_ref().unwrap().interval_ms, 1000);
    assert_eq!(web.readiness.as_ref().unwrap().timeout_ms, 100);
    assert_eq!(
        json!(inputs.workloads["z.seed"].command),
        fixture["native"]["job_command"]
    );
    assert!(matches!(web.kind, WorkloadKind::Service));
    assert!(matches!(inputs.workloads["z.seed"].kind, WorkloadKind::Job));
    assert_eq!(inputs.graph.services["z.seed"].ready, Condition::Completed);
    assert_eq!(
        inputs.graph.services["a.web"].dependencies["z.seed"],
        Condition::Completed
    );
    let mut driver = Fake {
        states: BTreeMap::from([
            ("z.seed".into(), Observation::Exited { code: 0 }),
            (
                "a.web".into(),
                Observation::Running {
                    health: Health::Healthy,
                },
            ),
        ]),
        ..Fake::default()
    };
    execution::run(&inputs.graph, &mut driver, Duration::from_secs(1)).unwrap();
    assert_eq!(driver.starts, ["z.seed", "a.web"]);
    assert_eq!(driver.intents, driver.starts);
    assert!(driver.ready);
}

#[test]
fn failed_job_never_starts_its_dependent() {
    let project = json!({"schema_version":1,"name":"fixture", "jobs":{"seed":{"image":"seed"}},
        "services":{"web":{"image":"web","depends_on":[{"job":"seed","condition":"completed"}]}}});
    let inputs = lower(&project, json!({"web":{},"seed":{}}), &BTreeMap::new()).unwrap();
    let mut driver = Fake {
        states: BTreeMap::from([("seed".into(), Observation::Exited { code: 7 })]),
        ..Fake::default()
    };
    assert!(execution::run(&inputs.graph, &mut driver, Duration::from_secs(1)).is_err());
    assert_eq!(driver.starts, ["seed"]);
    assert!(!driver.ready);
}

#[test]
fn service_started_ready_and_job_completion_remain_distinct() {
    let project = json!({"schema_version":1,"name":"fixture",
    "services":{
        "z.started":{"image":"started"},
        "m.healthy":{"image":"healthy","depends_on":[{"service":"z.started","condition":"started"}],
            "readiness":{"kind":"exec","command":{"exec":["/bin/check"]},"interval":"1s","timeout":"1s","retries":1}},
        "a.consumer":{"image":"consumer","depends_on":[{"service":"m.healthy","condition":"ready"}]}
    }});
    let inputs = lower(
        &project,
        json!({"z.started":{},"m.healthy":{},"a.consumer":{}}),
        &BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(
        inputs.graph.services["m.healthy"].dependencies["z.started"],
        Condition::Started
    );
    assert_eq!(
        inputs.graph.services["a.consumer"].dependencies["m.healthy"],
        Condition::Healthy
    );
    let mut driver = Fake {
        states: BTreeMap::from([
            (
                "z.started".into(),
                Observation::Running {
                    health: Health::None,
                },
            ),
            (
                "m.healthy".into(),
                Observation::Running {
                    health: Health::Healthy,
                },
            ),
            (
                "a.consumer".into(),
                Observation::Running {
                    health: Health::None,
                },
            ),
        ]),
        ..Fake::default()
    };
    execution::run(&inputs.graph, &mut driver, Duration::from_secs(1)).unwrap();
    assert_eq!(driver.starts, ["z.started", "m.healthy", "a.consumer"]);
}

#[test]
fn profiles_are_owned_by_real_compiler_and_inactive_values_refuse() {
    let project = json!({"schema_version":1,"name":"fixture","profiles":["debug"],
        "services":{"web":{"image":"web"},"debug":{"image":"debug","profiles":["debug"]}}});
    let bytes = request(&project, json!({"web":{},"debug":{}}));
    let empty = BTreeMap::new();
    let plain = compile(CompileOptions {
        request: &bytes,
        profiles: &[],
        managed_values: &empty,
    })
    .unwrap();
    assert_eq!(
        plain
            .workloads
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["web"]
    );
    let selected = compile(CompileOptions {
        request: &bytes,
        profiles: &["debug".into()],
        managed_values: &empty,
    })
    .unwrap();
    assert_eq!(selected.selected_profiles, ["debug"]);
    assert!(selected.workloads.contains_key("debug"));
    assert_ne!(selected.semantic_hash, plain.semantic_hash);
    let unexpected = BTreeMap::from([(
        "debug".into(),
        BTreeMap::from([("TOKEN".into(), "synthetic-private".into())]),
    )]);
    refusal(
        compile(CompileOptions {
            request: &bytes,
            profiles: &[],
            managed_values: &unexpected,
        }),
        "native_graph_environment",
    );
    let mut dependent = project.clone();
    dependent["services"]["web"]["depends_on"] = json!([{"service":"debug","condition":"started"}]);
    refusal(
        lower(&dependent, json!({"web":{},"debug":{}}), &empty),
        "native_graph_compile",
    );
}

#[test]
fn compiler_environment_remapping_defaults_and_unset_preserve_private_separation() {
    let mut project = basic();
    project["services"]["web"]["environment"] = json!({
        "TOKEN":{"env_ref":"SOURCE_TOKEN"},"MESSAGE":{"literal":"$literal"},
        "FALLBACK":{"default":"public-default"},"OVERRIDE":{"default":"ignored-default"},"DROP":{"unset":true}
    });
    let metadata = json!({"web":{
        "SOURCE_TOKEN":{"scope":"global","secret":true},
        "OVERRIDE":{"scope":"web","secret":false},"DROP":{"scope":"web","secret":true}
    }});
    let values = BTreeMap::from([(
        "web".into(),
        BTreeMap::from([
            ("SOURCE_TOKEN".into(), "synthetic-private-$token".into()),
            ("OVERRIDE".into(), "selected-private".into()),
        ]),
    )]);
    let first = lower(&project, metadata.clone(), &values).unwrap();
    assert_eq!(
        first.workloads["web"].environment,
        BTreeMap::from([
            ("MESSAGE".into(), "$literal".into()),
            ("FALLBACK".into(), "public-default".into())
        ])
    );
    assert_eq!(
        first.managed_environment["web"],
        BTreeMap::from([
            ("TOKEN".into(), "synthetic-private-$token".into()),
            ("SOURCE_TOKEN".into(), "synthetic-private-$token".into()),
            ("OVERRIDE".into(), "selected-private".into())
        ])
    );
    assert!(!first.managed_environment["web"].contains_key("DROP"));
    let mut rotated = values.clone();
    rotated
        .get_mut("web")
        .unwrap()
        .insert("SOURCE_TOKEN".into(), "rotated-private".into());
    let second = lower(&project, metadata, &rotated).unwrap();
    assert_eq!(first.semantic_hash, second.semantic_hash);
    assert_eq!(
        first.environment_policy_hash,
        second.environment_policy_hash
    );
    assert_eq!(
        first.local_resolution.resolution_hash,
        second.local_resolution.resolution_hash
    );
}

#[test]
fn public_review_requires_no_private_values_and_binds_compiler_metadata_policy() {
    let project = basic();
    let first_metadata = json!({"web":{"TOKEN":{"scope":"web","secret":true}}});
    let bytes = request(&project, first_metadata.clone());
    let reviewed = review(&bytes, &[]).unwrap();
    let values = BTreeMap::from([(
        "web".into(),
        BTreeMap::from([("TOKEN".into(), "synthetic-private".into())]),
    )]);
    assert_eq!(
        lower(&project, first_metadata, &values)
            .unwrap()
            .review_identity(),
        reviewed
    );
    let changed = review(
        &request(
            &project,
            json!({"web":{"TOKEN":{"scope":"global","secret":false}}}),
        ),
        &[],
    )
    .unwrap();
    assert_eq!(reviewed.semantic_hash, changed.semantic_hash);
    assert_eq!(
        reviewed.local_resolution_hash,
        changed.local_resolution_hash
    );
    assert_ne!(
        reviewed.environment_policy_hash,
        changed.environment_policy_hash
    );
    assert!(
        !serde_json::to_string(&reviewed)
            .unwrap()
            .contains("synthetic-private")
    );
}

#[test]
fn policy_hash_uses_real_compiler_directives_and_resolved_endpoints_even_when_execution_refuses() {
    let mut project = basic();
    project["services"]["web"]["environment"] =
        json!({"API":{"endpoint":{"kind":"service","name":"web","port":3000,"protocol":"http"}}});
    let hash = |project: &Value| {
        let PlanResult::Success {
            plan,
            environment_plan,
            ..
        } = hack_config_compiler::environment::plan(&request(project, json!({"web":{}})), &[])
        else {
            panic!("endpoint policy must really compile")
        };
        policy_hash(&plan, &environment_plan).unwrap()
    };
    let first = hash(&project);
    project["services"]["web"]["environment"]["API"]["endpoint"]["port"] = json!(3001);
    assert_ne!(first, hash(&project));
    refusal(
        lower(&project, json!({"web":{}}), &BTreeMap::new()),
        "native_graph_subset",
    );
    refusal(
        review(&request(&project, json!({"web":{}})), &[]).map(|_| unreachable!()),
        "native_graph_subset",
    );
}

#[test]
fn missing_extra_nul_and_oversized_private_values_refuse_without_echo() {
    let mut project = basic();
    project["services"]["web"]["environment"] = json!({"TOKEN":{"env_ref":"SOURCE_TOKEN"}});
    let metadata = json!({"web":{"SOURCE_TOKEN":{"scope":"web","secret":true}}});
    refusal(
        lower(&project, metadata.clone(), &BTreeMap::new()),
        "native_graph_environment",
    );
    for values in [
        BTreeMap::from([
            ("EXTRA".into(), "synthetic-private".into()),
            ("SOURCE_TOKEN".into(), "ok".into()),
        ]),
        BTreeMap::from([("SOURCE_TOKEN".into(), "synthetic-private\0".into())]),
        BTreeMap::from([("SOURCE_TOKEN".into(), "x".repeat(32 * 1024))]),
        BTreeMap::from([("SOURCE_TOKEN".into(), "\n".repeat(16 * 1024))]),
    ] {
        refusal(
            lower(
                &project,
                metadata.clone(),
                &BTreeMap::from([("web".into(), values)]),
            ),
            "native_graph_environment",
        );
    }
}

#[test]
fn private_delivery_budget_matches_json_without_serializing_in_adapter() {
    for value in ["plain", "quote\"slash\\", "\n\t\u{1}", "unicode-字"] {
        assert_eq!(
            json_string_bytes(value),
            serde_json::to_vec(value).unwrap().len()
        );
    }
    let mut project = basic();
    project["services"]["web"]["environment"] = json!({"TOKEN":{"env_ref":"TOKEN"}});
    let metadata = json!({"web":{"TOKEN":{"scope":"web","secret":true}}});
    let mut values = BTreeMap::from([(
        "web".into(),
        BTreeMap::from([("TOKEN".into(), "x".repeat(32 * 1024 - 12))]),
    )]);
    let exact = lower(&project, metadata.clone(), &values).unwrap();
    assert_eq!(
        serde_json::to_vec(&exact.managed_environment["web"])
            .unwrap()
            .len(),
        32 * 1024
    );
    values
        .get_mut("web")
        .unwrap()
        .get_mut("TOKEN")
        .unwrap()
        .push('x');
    refusal(
        lower(&project, metadata, &values),
        "native_graph_environment",
    );
}

#[test]
fn graph_names_remain_exact_and_invalid_targets_refuse_before_driver_effects() {
    for (name, dependency, code) in [
        (".alias", None, "graph_service"),
        ("../alias", None, "graph_service"),
        ("web", Some("missing"), "graph_dependency"),
        ("web", Some("web"), "graph_cycle"),
    ] {
        let dependencies = dependency.map_or_else(BTreeMap::new, |name| {
            BTreeMap::from([(name.into(), Condition::Started)])
        });
        let result = Graph::from_services(BTreeMap::from([(
            name.into(),
            Service {
                dependencies,
                ready: Condition::Started,
            },
        )]));
        assert_eq!(result.unwrap_err().code, code);
    }
}

#[test]
fn explicit_shell_empty_entrypoint_and_process_omissions_survive() {
    let omitted = lower(&basic(), json!({"web":{}}), &BTreeMap::new()).unwrap();
    assert!(omitted.workloads["web"].command.is_none());
    assert!(omitted.workloads["web"].entrypoint.is_none());
    assert!(omitted.workloads["web"].init.is_none());
    assert!(omitted.workloads["web"].restart.is_none());
    let mut project = basic();
    project["services"]["web"]["command"] = json!({"shell":"printf '%s' '$literal'"});
    project["services"]["web"]["entrypoint"] = json!({"shell":"exec \"$@\""});
    project["services"]["web"]["init"] = json!(false);
    project["services"]["web"]["shutdown"] = json!({"signal":"SIGINT","grace":"1001ms"});
    project["services"]["web"]["working_directory"] = json!("/app/./work");
    let explicit = lower(&project, json!({"web":{}}), &BTreeMap::new()).unwrap();
    assert_eq!(
        explicit.workloads["web"].entrypoint.as_ref().unwrap(),
        &["/bin/sh", "-c", "exec \"$@\"", "hack-native-entrypoint"]
    );
    assert_eq!(
        explicit.workloads["web"].command.as_ref().unwrap(),
        &["/bin/sh", "-c", "printf '%s' '$literal'"]
    );
    assert_eq!(explicit.workloads["web"].init, Some(false));
    assert_eq!(
        explicit.workloads["web"]
            .shutdown
            .as_ref()
            .unwrap()
            .grace_ms,
        Some(1001)
    );
    assert!(matches!(
        explicit.workloads["web"].shutdown.as_ref().unwrap().signal,
        Some(ShutdownSignal::Int)
    ));
    assert_eq!(
        explicit.workloads["web"].working_directory.as_deref(),
        Some("/app/work")
    );
}

#[test]
fn entrypoint_overrides_without_authored_command_refuse_until_image_cmd_is_qualified() {
    for entrypoint in [
        json!({"exec":["/bin/entrypoint"]}),
        json!({"exec":[]}),
        json!({"shell":"exec \"$@\""}),
    ] {
        let mut project = basic();
        project["services"]["web"]["entrypoint"] = entrypoint;
        let authored = serde_json::to_vec(&project).unwrap();
        assert!(matches!(
            hack_config_compiler::compile(&authored, &[]),
            hack_config_compiler::CompileResult::Success { .. }
        ));
        refusal(
            lower(&project, json!({"web":{}}), &BTreeMap::new()),
            "native_graph_subset",
        );
    }
}

#[test]
fn unsupported_intent_is_never_dropped() {
    let empty = BTreeMap::new();
    for field in [
        json!({"mounts":[{"source":".","target":"/app","access":"read-write"}]}),
        json!({"pull_policy":"never"}),
        json!({"restart":{"kind":"on-failure","max_retries":2}}),
        json!({"readiness":{"kind":"http","port":8080,"path":"/","interval":"1s","timeout":"1s","retries":1}}),
        json!({"readiness":{"kind":"tcp","port":8080,"interval":"1s","timeout":"1s","retries":1}}),
    ] {
        let mut project = basic();
        project["services"]["web"]
            .as_object_mut()
            .unwrap()
            .extend(field.as_object().unwrap().clone());
        refusal(
            lower(&project, json!({"web":{}}), &empty),
            "native_graph_subset",
        );
    }
    let mut build = basic();
    build["services"]["web"] = json!({"build":{"context":"."}});
    refusal(
        lower(&build, json!({"web":{}}), &empty),
        "native_graph_subset",
    );
    let mut endpoint = basic();
    endpoint["services"]["web"]["environment"] =
        json!({"API":{"endpoint":{"kind":"service","name":"web","port":8080,"protocol":"http"}}});
    refusal(
        lower(&endpoint, json!({"web":{}}), &empty),
        "native_graph_subset",
    );
    for field in [
        json!({"open":{}}),
        json!({"host_bindings":{"database":{"kind":"host","port":5432,"protocol":"tcp"}}}),
        json!({"routes":{"http":{"web":{"service":"web","port":8080,"hostname":"web"}}}}),
    ] {
        let mut project = basic();
        project
            .as_object_mut()
            .unwrap()
            .extend(field.as_object().unwrap().clone());
        refusal(
            lower(&project, json!({"web":{}}), &empty),
            "native_graph_subset",
        );
    }
    let mut host = basic();
    host["host"] = json!({"processes":{"tunnel":{"command":{"exec":["/bin/tunnel"]}}}});
    let mut bytes: Value = serde_json::from_slice(&request(&host, json!({"web":{}}))).unwrap();
    bytes["env_metadata"]["host"] = json!({"default":{},"workloads":{}});
    refusal(
        compile(CompileOptions {
            request: &serde_json::to_vec(&bytes).unwrap(),
            profiles: &[],
            managed_values: &empty,
        }),
        "native_graph_subset",
    );
}

#[test]
fn persistent_storage_is_selected_by_compiler_mounts_without_job_cache_inference() {
    let mut project = basic();
    project["storage"] = json!({"database":{"kind":"persistent","scope":"worktree"},"unused":{"kind":"persistent","scope":"worktree"}});
    project["services"]["web"]["mounts"] =
        json!([{"storage":"database","target":"/data","access":"read-only"}]);
    project["jobs"] = json!({"seed":{"image":"seed","mounts":[{"storage":"database","target":"/seed","access":"read-write"}]}});
    project["services"]["web"]["depends_on"] = json!([{"job":"seed","condition":"completed"}]);
    let lowered = lower(&project, json!({"web":{},"seed":{}}), &BTreeMap::new()).unwrap();
    assert_eq!(lowered.storage, BTreeSet::from(["database".into()]));
    assert!(lowered.workloads["web"].mounts[0].read_only);
    assert!(!lowered.workloads["seed"].mounts[0].read_only);
    assert_eq!(
        lowered.graph.services["web"].dependencies["seed"],
        Condition::Completed
    );
    assert_eq!(lowered.graph.services["seed"].ready, Condition::Completed);
    assert_eq!(lowered.workloads["seed"].mounts[0].target, "/seed");
    for target in ["/", "/data/../other"] {
        let mut bad = project.clone();
        bad["services"]["web"]["mounts"][0]["target"] = json!(target);
        assert!(lower(&bad, json!({"web":{},"seed":{}}), &BTreeMap::new()).is_err());
    }
}

#[test]
fn compiler_refuses_duplicate_keys_cycles_missing_readiness_and_malformed_input() {
    let empty = BTreeMap::new();
    let duplicate = request(&basic(), json!({"web":{}}));
    let mut duplicate: Value = serde_json::from_slice(&duplicate).unwrap();
    duplicate["project"] =
        json!("{\"schema_version\":1,\"name\":\"authored-canary\",\"name\":\"other\"}");
    refusal(
        compile(CompileOptions {
            request: &serde_json::to_vec(&duplicate).unwrap(),
            profiles: &[],
            managed_values: &empty,
        }),
        "native_graph_compile",
    );
    for project in [
        json!({"schema_version":1,"name":"fixture","services":{"web":{"image":"web","depends_on":[{"service":"web","condition":"started"}]}}}),
        json!({"schema_version":1,"name":"fixture","services":{"web":{"image":"web","depends_on":[{"service":"dependency","condition":"ready"}]},"dependency":{"image":"dep"}}}),
    ] {
        let names = project["services"]
            .as_object()
            .unwrap()
            .keys()
            .map(|name| (name.clone(), json!({})))
            .collect::<serde_json::Map<_, _>>();
        refusal(
            lower(&project, Value::Object(names), &empty),
            "native_graph_compile",
        );
    }
    refusal(
        compile(CompileOptions {
            request: b"authored-canary",
            profiles: &[],
            managed_values: &empty,
        }),
        "native_graph_compile",
    );
    refusal(
        lower(
            &json!({"schema_version":1,"name":"empty"}),
            json!({}),
            &empty,
        ),
        "graph_budget",
    );
}

#[test]
fn mixed_live_source_and_persistent_storage_refuses_before_private_copy() {
    let mut project = basic();
    project["storage"] = json!({"database":{"kind":"persistent","scope":"worktree"}});
    project["services"]["web"]["mounts"] =
        json!([{"source":"src","target":"/app","access":"read-only"}]);
    for mounts in [
        json!([{"storage":"database","target":"/data","access":"read-write"}]),
        json!([{"source":"other","target":"/other","access":"read-only"}]),
    ] {
        project["jobs"] = json!({"seed":{"image":"seed","mounts":mounts}});
        PRIVATE_COPIES.with(|copies| copies.set(0));
        refusal(
            lower(&project, json!({"web":{},"seed":{}}), &BTreeMap::new()),
            "native_graph_subset",
        );
        assert_eq!(PRIVATE_COPIES.with(std::cell::Cell::get), 0);
    }
}

#[test]
fn finite_host_intent_requires_exact_frontend_capability_and_remains_ephemeral() {
    let mut project = basic();
    project["host"] = json!({"up":{"before":[{"name":"prepare","command":{"exec":["true"]}}]},"down":{"after":[{"name":"done","command":{"shell":"true"}}]}});
    let host_request = |project: &Value| {
        let mut value: Value =
            serde_json::from_slice(&self::request(project, json!({"web":{}}))).unwrap();
        value["env_metadata"]["host"] = json!({"default":{},"workloads":{}});
        serde_json::to_vec(&value).unwrap()
    };
    let request = host_request(&project);
    refusal(review_inputs(&request, &[]), "native_graph_subset");
    refusal(
        compile(CompileOptions {
            request: &request,
            profiles: &[],
            managed_values: &ManagedValues::new(),
        }),
        "native_graph_subset",
    );
    let PlanResult::Success { semantic_hash, .. } =
        hack_config_compiler::environment::plan(&request, &[])
    else {
        panic!("fixture must compile")
    };
    let permit = FrontendHooks::verified(semantic_hash);
    let inputs = review_frontend(&request, &[], &permit).unwrap();
    assert_eq!(inputs.host.as_ref().unwrap().up.before[0].name, "prepare");
    assert!(
        !serde_json::to_string(&inputs.review_identity())
            .unwrap()
            .contains("prepare")
    );
    refusal(
        review_frontend(&request, &[], &FrontendHooks::verified("f".repeat(64))),
        "native_graph_subset",
    );
    project["host"]["processes"] = json!({"persistent":{"command":{"exec":["sleep","60"]}}});
    let request = host_request(&project);
    let PlanResult::Success { semantic_hash, .. } =
        hack_config_compiler::environment::plan(&request, &[])
    else {
        panic!("fixture must compile")
    };
    refusal(
        review_frontend(&request, &[], &FrontendHooks::verified(semantic_hash)),
        "native_graph_subset",
    );
}

#[test]
fn persistent_host_capability_is_exact_ephemeral_and_keeps_standalone_and_mixed_refusals() {
    let mut project = basic();
    project["host"] = json!({"processes":{"tunnel":{"command":{"exec":["sleep","60"]},"environment":{"API":{"endpoint":{"kind":"host_binding","name":"api"}}}}}});
    project["host_bindings"] = json!({"api":{"kind":"host","port":4321,"protocol":"http"}});
    let host_request = |project: &Value| {
        let mut value: Value =
            serde_json::from_slice(&request(project, json!({"web":{}}))).unwrap();
        value["env_metadata"]["host"] = json!({"default":{},"workloads":{}});
        serde_json::to_vec(&value).unwrap()
    };
    let bytes = host_request(&project);
    let PlanResult::Success { semantic_hash, .. } =
        hack_config_compiler::environment::plan(&bytes, &[])
    else {
        panic!("fixture must compile")
    };
    refusal(review_inputs(&bytes, &[]), "native_graph_subset");
    refusal(
        review_frontend(&bytes, &[], &FrontendHooks::verified(semantic_hash.clone())),
        "native_graph_subset",
    );
    let permit =
        FrontendHooks::verified_processes(semantic_hash.clone(), Some(vec!["tunnel".into()]));
    let selected = review_frontend(&bytes, &[], &permit).unwrap();
    assert_eq!(selected.host.as_ref().unwrap().processes.len(), 1);
    let wire = serde_json::to_string(&selected.review_identity()).unwrap();
    assert!(!wire.contains("tunnel"));
    assert!(!wire.contains("4321"));
    for names in [
        vec![],
        vec!["other".into()],
        vec!["tunnel".into(), "tunnel".into()],
    ] {
        refusal(
            review_frontend(
                &bytes,
                &[],
                &FrontendHooks::verified_processes(semantic_hash.clone(), Some(names)),
            ),
            "native_graph_subset",
        );
    }
    for mutation in ["source", "storage", "network", "tcp", "guest"] {
        let mut changed = project.clone();
        match mutation {
            "source" => {
                changed["source"] = json!({"root":".","mode":"host-mounted"});
                changed["services"]["web"]["mounts"] =
                    json!([{"source":"src","target":"/app","access":"read-only"}]);
            }
            "storage" => {
                changed["storage"] = json!({"data":{"kind":"persistent","scope":"worktree"}});
                changed["services"]["web"]["mounts"] =
                    json!([{"storage":"data","target":"/data","access":"read-write"}]);
            }
            "network" => {
                changed["networks"] = json!({"edge":{"internal":false}});
                changed["services"]["web"]["networks"] = json!({"edge":{}});
            }
            "tcp" => {
                changed["host_bindings"]["api"]["protocol"] = json!("tcp");
            }
            "guest" => {
                changed["services"]["web"]["environment"] =
                    json!({"API":{"endpoint":{"kind":"host_binding","name":"api"}}});
            }
            _ => unreachable!(),
        }
        let bytes = host_request(&changed);
        let PlanResult::Success { semantic_hash, .. } =
            hack_config_compiler::environment::plan(&bytes, &[])
        else {
            panic!("{mutation} must compile before native refusal")
        };
        assert!(
            review_frontend(
                &bytes,
                &[],
                &FrontendHooks::verified_processes(semantic_hash, Some(vec!["tunnel".into()]))
            )
            .is_err(),
            "{mutation}"
        );
    }
}

#[test]
fn generated_runtime_metadata_is_public_environment_below_managed_and_authored_values() {
    let mut project = basic();
    project["services"]["web"]["environment"] =
        json!({"HACK_DEV_URL":{"literal":"https://authored.example"}});
    let metadata = json!({"web":{"HACK_BRANCH":{"scope":"web","secret":true}}});
    let mut wire: Value = serde_json::from_slice(&request(&project, metadata.clone())).unwrap();
    wire["env_metadata"]["runtime"] = json!({"web":{
        "HACK_BRANCH":"generated-branch",
        "HACK_DEV_HOST":"feature.fixture.hack.local",
        "HACK_DEV_URL":"https://feature.fixture.hack.local:8443",
        "HACK_SERVICE_NAME":"web"
    }});
    let bytes = serde_json::to_vec(&wire).unwrap();
    let values = BTreeMap::from([(
        "web".into(),
        BTreeMap::from([("HACK_BRANCH".into(), "synthetic-private-branch".into())]),
    )]);
    let inputs = compile(CompileOptions {
        request: &bytes,
        profiles: &[],
        managed_values: &values,
    })
    .unwrap();
    assert_eq!(
        inputs.workloads["web"].environment,
        BTreeMap::from([
            ("HACK_DEV_HOST".into(), "feature.fixture.hack.local".into()),
            ("HACK_DEV_URL".into(), "https://authored.example".into()),
            ("HACK_SERVICE_NAME".into(), "web".into()),
        ])
    );
    assert_eq!(
        inputs.managed_environment["web"],
        BTreeMap::from([("HACK_BRANCH".into(), "synthetic-private-branch".into())])
    );
    // Generated values are part of the reviewed public policy identity.
    let reviewed = review(&bytes, &[]).unwrap();
    let without = review(&request(&project, metadata), &[]).unwrap();
    assert_eq!(reviewed.semantic_hash, without.semantic_hash);
    assert_ne!(
        reviewed.environment_policy_hash,
        without.environment_policy_hash
    );
}

fn routed(extra: Value) -> Value {
    let mut project = json!({
        "schema_version":1,"name":"fixture",
        "services":{"web":{"image":"fixture/web:1"}},
        "routes":{"http":{"web":{"service":"web","port":80,"hostname":"project"}}}
    });
    merge(&mut project, extra);
    project
}

fn merge(target: &mut Value, extra: Value) {
    match (target, extra) {
        (Value::Object(target), Value::Object(extra)) => {
            for (key, value) in extra {
                merge(target.entry(key).or_insert(Value::Null), value);
            }
        }
        (target, extra) => *target = extra,
    }
}

fn route(project: &Value) -> Result<Option<RouteIntent>, CandidateError> {
    let metadata: serde_json::Map<String, Value> = project["services"]
        .as_object()
        .unwrap()
        .keys()
        .map(|name| (name.clone(), json!({})))
        .collect();
    review_route(&request(project, Value::Object(metadata)), &[])
}

#[test]
fn one_project_hostname_route_lowers_to_the_compose_routing_shape() {
    assert_eq!(route(&basic()).unwrap(), None);
    assert_eq!(
        route(&routed(json!({}))).unwrap(),
        Some(RouteIntent {
            service: "web".into(),
            routing: crate::project::RoutingPlan {
                hostnames: vec!["fixture.hack.local".into(), "web.fixture.localhost".into()],
                port: 80,
            },
        })
    );
    // An authored domain selects the host; the shape is unchanged.
    assert_eq!(
        route(&routed(json!({"routes":{"domain":"dev.test"}})))
            .unwrap()
            .unwrap()
            .routing
            .hostnames,
        vec!["fixture.dev.test".to_owned()]
    );
}

#[test]
fn the_alias_derived_from_oauth_is_published_alongside_dev_and_localhost() {
    // HACK-3048: the project host and the derived alias host, sorted.
    let aliased = route(&routed(json!({"oauth":{"enabled":true}})))
        .unwrap()
        .unwrap();
    assert_eq!(aliased.service, "web");
    assert_eq!(aliased.routing.port, 80);
    assert_eq!(
        aliased.routing.hostnames,
        vec![
            "fixture.hack.gy".to_owned(),
            "fixture.hack.local".to_owned(),
            "web.fixture.localhost".to_owned()
        ]
    );
    // Another alias suffix is still the one derived alias.
    assert_eq!(
        route(&routed(json!({"oauth":{"enabled":true,"tld":"dev"}})))
            .unwrap()
            .unwrap()
            .routing
            .hostnames,
        vec![
            "fixture.hack.dev".to_owned(),
            "fixture.hack.local".to_owned(),
            "web.fixture.localhost".to_owned()
        ]
    );
    // `oauth` that is off, or absent, derives nothing.
    for extra in [json!({"oauth":{"enabled":false}}), json!({"oauth":{}})] {
        assert_eq!(
            route(&routed(extra)).unwrap().unwrap().routing.hostnames,
            vec![
                "fixture.hack.local".to_owned(),
                "web.fixture.localhost".to_owned()
            ]
        );
    }
    // An alias equal to the project origin is the same host, claimed once.
    assert_eq!(
        route(&routed(
            json!({"oauth":{"enabled":true},"routes":{"domain":"hack.gy"}})
        ))
        .unwrap()
        .unwrap()
        .routing
        .hostnames,
        vec!["fixture.hack.gy".to_owned()]
    );
}

#[test]
fn a_derived_alias_is_bound_to_the_authored_plan_and_to_the_route() {
    let compiled = |project: &Value| {
        let PlanResult::Success {
            plan,
            routing_resolution,
            ..
        } = hack_config_compiler::environment::plan(&request(project, json!({"web":{}})), &[])
        else {
            panic!("expected a plan");
        };
        (plan, routing_resolution)
    };
    let (plain, plain_resolution) = compiled(&routed(json!({})));
    let (aliased, aliased_resolution) = compiled(&routed(json!({"oauth":{"enabled":true}})));
    assert_eq!(
        route_intent(&aliased, aliased_resolution.as_deref())
            .unwrap()
            .unwrap()
            .routing
            .hostnames
            .len(),
        3
    );
    // A plan without oauth never takes an alias from another resolution.
    assert_eq!(
        route_intent(&plain, aliased_resolution.as_deref())
            .unwrap_err()
            .code,
        "native_graph_subset"
    );
    // A resolution without the alias adds no host the plan did not resolve.
    assert_eq!(
        route_intent(&aliased, plain_resolution.as_deref())
            .unwrap()
            .unwrap()
            .routing
            .hostnames,
        vec![
            "fixture.hack.local".to_owned(),
            "web.fixture.localhost".to_owned()
        ]
    );
}

#[test]
fn every_other_route_shape_refuses_as_the_native_subset() {
    for extra in [
        // A second route, a service hostname, an HTTPS upstream.
        json!({"services":{"api":{"image":"fixture/api:1"}},
            "routes":{"http":{"api":{"service":"api","port":81,"hostname":"api"}}}}),
        json!({"routes":{"http":{"web":{"hostname":"web"}}}}),
        json!({"routes":{"http":{"web":{"protocol":"https"}}}}),
        // Authored aliases, with and without oauth, and an open preference.
        json!({"routes":{"aliases":{"preview":{"domain":"preview.test"}}}}),
        json!({"oauth":{"enabled":true},
            "routes":{"aliases":{"preview":{"domain":"preview.test"}}}}),
        json!({"oauth":{"enabled":true},
            "routes":{"aliases":{"oauth":{"domain":"login.test"}}}}),
        json!({"open":{"prefer":"dev"}}),
        json!({"oauth":{"enabled":true},"open":{"prefer":"dev"}}),
        // An origin with a port is not a canonical hostname on the default port.
        json!({"routes":{"origin":"https://fixture.dev.test:8443"}}),
    ] {
        let project = routed(extra.clone());
        let error = match route(&project) {
            Ok(value) => panic!("expected refusal for {extra}, got {value:?}"),
            Err(error) => error,
        };
        assert_eq!(error.code, "native_graph_subset", "{extra}");
    }
    // `open` without routes is not a route, and is still unsupported.
    let mut open = basic();
    open["open"] = json!({});
    assert_eq!(route(&open).unwrap_err().code, "native_graph_subset");
}

fn branch_route(project: &Value, branch: &str) -> Result<Option<RouteIntent>, CandidateError> {
    let mut bytes: Value = serde_json::from_slice(&request(project, json!({"web":{}}))).unwrap();
    bytes["branch"] = json!(branch);
    review_route(&serde_json::to_vec(&bytes).unwrap(), &[])
}

#[test]
fn a_branch_instance_routes_on_its_own_branch_qualified_hosts() {
    // HACK-3048: the compiler qualifies the generated project host with the
    // branch, as the Compose backend names a branch instance's hosts.
    let hosts = |project: &Value| {
        branch_route(project, "feature-one")
            .unwrap()
            .unwrap()
            .routing
            .hostnames
    };
    assert_eq!(
        branch_route(&routed(json!({})), "feature-one").unwrap(),
        Some(RouteIntent {
            service: "web".into(),
            routing: crate::project::RoutingPlan {
                hostnames: vec![
                    "feature-one.fixture.hack.local".into(),
                    "web.feature-one.fixture.localhost".into()
                ],
                port: 80,
            },
        })
    );
    // An authored domain and a dev_host are qualified the same way.
    assert_eq!(
        hosts(&routed(json!({"routes":{"domain":"dev.test"}}))),
        vec!["feature-one.fixture.dev.test".to_owned()]
    );
    assert_eq!(
        hosts(&routed(json!({"dev_host":"web.example.test"}))),
        vec!["feature-one.web.example.test".to_owned()]
    );
    // The derived OAuth alias is qualified too: none of these hosts belong to the base.
    assert_eq!(
        hosts(&routed(json!({"oauth":{"enabled":true}}))),
        vec![
            "feature-one.fixture.hack.gy".to_owned(),
            "feature-one.fixture.hack.local".to_owned(),
            "web.feature-one.fixture.localhost".to_owned()
        ]
    );
    // A pinned routes.origin stays pinned for every instance, as on Compose.
    assert_eq!(
        hosts(&routed(
            json!({"routes":{"origin":"https://pinned.example.test"}})
        )),
        vec!["pinned.example.test".to_owned()]
    );
    // Shapes refused for the base instance stay refused for a branch instance.
    for extra in [
        json!({"open":{"prefer":"dev"}}),
        json!({"routes":{"aliases":{"preview":{"domain":"preview.test"}}}}),
        json!({"routes":{"http":{"web":{"hostname":"web"}}}}),
    ] {
        assert_eq!(
            branch_route(&routed(extra.clone()), "feature-one")
                .unwrap_err()
                .code,
            "native_graph_subset",
            "{extra}"
        );
    }
}

#[test]
fn a_branch_resolution_never_admits_another_instance_hosts() {
    let compiled = |branch: Option<&str>| {
        let mut bytes: Value =
            serde_json::from_slice(&request(&routed(json!({})), json!({"web":{}}))).unwrap();
        if let Some(branch) = branch {
            bytes["branch"] = json!(branch);
        }
        let PlanResult::Success {
            plan,
            routing_resolution,
            ..
        } = hack_config_compiler::environment::plan(&serde_json::to_vec(&bytes).unwrap(), &[])
        else {
            panic!("expected a plan");
        };
        (plan, routing_resolution)
    };
    let (base, base_resolution) = compiled(None);
    let (branched, branch_resolution) = compiled(Some("feature-one"));
    // Each instance's plan with its own resolution names only its own host.
    let host = |plan: &Plan, resolution: &Option<Box<RoutingResolution>>| {
        route_intent(plan, resolution.as_deref())
            .unwrap()
            .unwrap()
            .routing
            .hostnames
    };
    assert_eq!(
        host(&base, &base_resolution),
        vec![
            "fixture.hack.local".to_owned(),
            "web.fixture.localhost".to_owned()
        ]
    );
    assert_eq!(
        host(&branched, &branch_resolution),
        vec![
            "feature-one.fixture.hack.local".to_owned(),
            "web.feature-one.fixture.localhost".to_owned()
        ]
    );
    // Each resolution names its own instance.
    assert_eq!(base_resolution.as_deref().unwrap().branch, None);
    assert_eq!(
        branch_resolution.as_deref().unwrap().branch.as_deref(),
        Some("feature-one")
    );
}

#[test]
fn a_disagreeing_resolution_refuses() {
    // A worktree-local open preference is absent from `plan.open` but resolved.
    for local in ["primary_local", "checkout_local"] {
        let mut bytes: Value =
            serde_json::from_slice(&request(&routed(json!({})), json!({"web":{}}))).unwrap();
        bytes[local] = json!(r#"{"schema_version":1,"open":{"prefer":"dev"}}"#);
        assert_eq!(
            review_route(&serde_json::to_vec(&bytes).unwrap(), &[])
                .unwrap_err()
                .code,
            "native_graph_subset",
            "{local}"
        );
    }
    // The pure rule never trusts a plan without its matching resolution.
    let PlanResult::Success {
        plan,
        routing_resolution,
        ..
    } = hack_config_compiler::environment::plan(
        &request(&routed(json!({})), json!({"web":{}})),
        &[],
    )
    else {
        panic!("expected a plan");
    };
    assert!(
        route_intent(&plan, routing_resolution.as_deref())
            .unwrap()
            .is_some()
    );
    assert_eq!(
        route_intent(&plan, None).unwrap_err().code,
        "native_graph_subset"
    );
    // Two compiler outputs that disagree on the hostname: the authored plan wins.
    let PlanResult::Success { plan: other, .. } = hack_config_compiler::environment::plan(
        &request(
            &routed(json!({"routes":{"http":{"web":{"hostname":"web"}}}})),
            json!({"web":{}}),
        ),
        &[],
    ) else {
        panic!("expected a plan");
    };
    assert_eq!(
        route_intent(&other, routing_resolution.as_deref())
            .unwrap_err()
            .code,
        "native_graph_subset"
    );
    let PlanResult::Success { plan: unrouted, .. } =
        hack_config_compiler::environment::plan(&request(&basic(), json!({"web":{}})), &[])
    else {
        panic!("expected a plan");
    };
    assert_eq!(
        route_intent(&unrouted, routing_resolution.as_deref())
            .unwrap_err()
            .code,
        "native_graph_subset"
    );
}

#[test]
fn a_supported_route_still_refuses_execution_until_a_graph_owner_publishes_it() {
    // HACK-2908: lowering the intent does not admit the start.
    let empty = BTreeMap::new();
    let project = routed(json!({}));
    assert!(route(&project).unwrap().is_some());
    refusal(
        lower(&project, json!({"web":{}}), &empty),
        "native_graph_subset",
    );
    assert_eq!(
        review(&request(&project, json!({"web":{}})), &[])
            .unwrap_err()
            .code,
        "native_graph_subset"
    );
}

#[test]
fn only_a_publishing_owner_admits_the_supported_route_into_native_inputs() {
    // HACK-2908: the permit admits exactly the shape `route_intent` lowers.
    let empty = BTreeMap::new();
    let permit = RoutePermit::publishing_owner();
    let project = routed(json!({}));
    let bytes = request(&project, json!({"web":{}}));
    let options = || CompileOptions {
        request: &bytes,
        profiles: &[],
        managed_values: &empty,
    };
    let inputs = compile_routed(options(), &permit).unwrap();
    assert_eq!(inputs.route, route(&project).unwrap());
    assert!(inputs.route.is_some());
    assert_eq!(
        review_routed(&bytes, &[], &permit)
            .unwrap()
            .review_identity(),
        inputs.review_identity()
    );
    // Without the permit the same project refuses, as before.
    refusal(compile(options()), "native_graph_subset");
    // HACK-3048: the alias derived from oauth is part of the admitted shape,
    // and a different review from the same project without it.
    let aliased = request(
        &routed(json!({"oauth":{"enabled":true}})),
        json!({"web":{}}),
    );
    let with_alias = compile_routed(
        CompileOptions {
            request: &aliased,
            profiles: &[],
            managed_values: &empty,
        },
        &permit,
    )
    .unwrap();
    assert_eq!(
        with_alias.route.as_ref().unwrap().routing.hostnames,
        vec![
            "fixture.hack.gy".to_owned(),
            "fixture.hack.local".to_owned(),
            "web.fixture.localhost".to_owned()
        ]
    );
    assert_ne!(with_alias.review_identity(), inputs.review_identity());
    refusal(
        compile(CompileOptions {
            request: &aliased,
            profiles: &[],
            managed_values: &empty,
        }),
        "native_graph_subset",
    );
    // A permit does not widen the shape, and an unrouted project has no route.
    for extra in [
        json!({"routes":{"aliases":{"preview":{"domain":"preview.test"}}}}),
        json!({"open":{"prefer":"dev"}}),
        json!({"routes":{"http":{"web":{"hostname":"web"}}}}),
    ] {
        let other = request(&routed(extra), json!({"web":{}}));
        refusal(
            compile_routed(
                CompileOptions {
                    request: &other,
                    profiles: &[],
                    managed_values: &empty,
                },
                &permit,
            ),
            "native_graph_subset",
        );
    }
    let unrouted = request(&basic(), json!({"web":{}}));
    assert!(
        compile_routed(
            CompileOptions {
                request: &unrouted,
                profiles: &[],
                managed_values: &empty,
            },
            &permit,
        )
        .unwrap()
        .route
        .is_none()
    );
}

#[test]
fn service_urls_reject_ambiguous_loopback_and_numeric_host_names() {
    use hack_config_compiler::endpoint::{EndpointProtocol, EndpointTarget};
    for name in [
        "localhost",
        "LOCALHOST",
        "127",
        "0x7f",
        "127.1",
        "-alias",
        "alias.",
        "web",
    ] {
        let target = EndpointTarget::Service {
            name: name.to_owned(),
            port: 8080,
            protocol: EndpointProtocol::Http,
        };
        let aliases = [name.to_owned(), "WEB".to_owned()];
        assert!(service_url(&target, &aliases).is_err());
    }
}

#[test]
fn a_hook_owner_admits_the_supported_route_and_a_pool_process_owner_refuses_it() {
    // HACK-2947: the hook capability and the route permit combine; neither
    // admits the other's intent, and host processes with a route stay refused.
    let empty = BTreeMap::new();
    let permit = RoutePermit::publishing_owner();
    let host_request = |project: &Value| {
        let mut value: Value =
            serde_json::from_slice(&request(project, json!({"web":{}}))).unwrap();
        value["env_metadata"]["host"] = json!({"default":{},"workloads":{}});
        serde_json::to_vec(&value).unwrap()
    };
    let semantic = |bytes: &[u8]| {
        let PlanResult::Success { semantic_hash, .. } =
            hack_config_compiler::environment::plan(bytes, &[])
        else {
            panic!("fixture must compile")
        };
        semantic_hash
    };
    let project = routed(json!({"host":{
        "up":{"before":[{"name":"prepare","command":{"exec":["true"]}}]},
        "down":{"after":[{"name":"done","command":{"shell":"true"}}]}
    }}));
    let bytes = host_request(&project);
    let hooks = FrontendHooks::verified(semantic(&bytes));
    // Each capability alone still refuses the project.
    refusal(review_frontend(&bytes, &[], &hooks), "native_graph_subset");
    refusal(review_routed(&bytes, &[], &permit), "native_graph_subset");
    refusal(review_inputs(&bytes, &[]), "native_graph_subset");
    let reviewed = review_frontend_routed(&bytes, &[], &hooks, &permit).unwrap();
    assert_eq!(reviewed.host.as_ref().unwrap().up.before[0].name, "prepare");
    assert_eq!(reviewed.route, review_route(&bytes, &[]).unwrap());
    assert!(reviewed.route.is_some());
    let compiled = compile_frontend_routed(
        CompileOptions {
            request: &bytes,
            profiles: &[],
            managed_values: &empty,
        },
        &hooks,
        &permit,
    )
    .unwrap();
    assert_eq!(compiled.route, reviewed.route);
    assert_eq!(compiled.review_identity(), reviewed.review_identity());
    // The hook permit still binds the compiled plan.
    refusal(
        review_frontend_routed(
            &bytes,
            &[],
            &FrontendHooks::verified("f".repeat(64)),
            &permit,
        ),
        "native_graph_subset",
    );
    // The route permit does not widen the route shape for a hook owner.
    let mut widened = project.clone();
    widened["open"] = json!({"prefer":"dev"});
    let other = host_request(&widened);
    refusal(
        review_frontend_routed(
            &other,
            &[],
            &FrontendHooks::verified(semantic(&other)),
            &permit,
        ),
        "native_graph_subset",
    );
    // An unrouted hook project has no route under both capabilities.
    let mut unrouted = project.clone();
    unrouted.as_object_mut().unwrap().remove("routes");
    let plain = host_request(&unrouted);
    assert!(
        review_frontend_routed(
            &plain,
            &[],
            &FrontendHooks::verified(semantic(&plain)),
            &permit,
        )
        .unwrap()
        .route
        .is_none()
    );
    // A pool process permit cannot publish. On the same project, Direct
    // still needs the route permit as well as the process selection.
    let mut persistent = project.clone();
    persistent["host"]["processes"] = json!({"tunnel":{"command":{"exec":["sleep","60"]}}});
    let persistent_bytes = host_request(&persistent);
    let persistent_hash = semantic(&persistent_bytes);
    let processes =
        FrontendHooks::verified_processes(persistent_hash.clone(), Some(vec!["tunnel".into()]));
    assert!(direct_inputs(&persistent_bytes, &[], None, Some(&processes), false).is_err());
    assert!(direct_inputs(&persistent_bytes, &[], None, None, true).is_err());
    let direct = direct_inputs(&persistent_bytes, &[], None, Some(&processes), true).unwrap();
    assert_eq!(direct.route, reviewed.route);
    refusal(
        review_frontend_routed(&persistent_bytes, &[], &processes, &permit),
        "native_graph_subset",
    );
    refusal(
        review_frontend_routed(
            &persistent_bytes,
            &[],
            &FrontendHooks::verified(persistent_hash),
            &permit,
        ),
        "native_graph_subset",
    );
    // The same host-process project without its route is admitted as before,
    // so the refusal above is the route's.
    let mut unrouted_persistent = persistent.clone();
    unrouted_persistent
        .as_object_mut()
        .unwrap()
        .remove("routes");
    let unrouted_bytes = host_request(&unrouted_persistent);
    assert!(
        review_frontend(
            &unrouted_bytes,
            &[],
            &FrontendHooks::verified_processes(
                semantic(&unrouted_bytes),
                Some(vec!["tunnel".into()])
            ),
        )
        .is_ok()
    );
}

#[test]
fn default_init_plain_node_project_passes_native_plan_review() {
    // HACK-3074: the native-format `.hack/hack.config.json` that `hack init --auto`
    // writes for a single-service Node project (no explicit `open`, no disabled
    // `oauth`, read-only checkout mount at `/app`, one route on `project`) must
    // pass the routed native plan check that `hack up` runs.
    let permit = RoutePermit::publishing_owner();
    let empty = BTreeMap::new();
    let pin = BTreeMap::from([(
        "imbios/bun-node:latest".to_owned(),
        format!("sha256:{}", "a".repeat(64)),
    )]);
    let project = json!({
        "schema_version": 1,
        "name": "node-demo",
        "dev_host": "node-demo.hack.local",
        "services": {
            "node-demo": {
                "image": "imbios/bun-node:latest",
                "working_directory": "/app",
                "command": { "shell": "bun run dev -- --port 3000 --host 0.0.0.0" },
                "mounts": [{ "source": ".", "target": "/app", "access": "read-only" }]
            }
        },
        "routes": {
            "http": {
                "node-demo": { "service": "node-demo", "port": 3000, "hostname": "project" }
            }
        }
    });
    let bytes = request(&project, json!({"node-demo":{}}));
    let mut reviewed = review_routed(&bytes, &[], &permit).unwrap();
    let compiled = compile_routed(
        CompileOptions {
            request: &bytes,
            profiles: &[],
            managed_values: &empty,
        },
        &permit,
    )
    .unwrap();
    assert_eq!(reviewed.review_identity(), compiled.review_identity());
    assert_eq!(
        reviewed.workloads["node-demo"].source_mount,
        Some(SourceMount {
            source: ".".into(),
            target: "/app".into(),
        })
    );
    assert_eq!(
        reviewed.route.as_ref().unwrap().routing.hostnames,
        vec![
            "node-demo.hack.local".to_owned(),
            "node-demo.node-demo.localhost".to_owned()
        ]
    );
    reviewed.pin_images(&pin).unwrap();
    assert_eq!(
        reviewed.workloads["node-demo"].image,
        pin["imbios/bun-node:latest"]
    );

    // With `--oauth`, `oauth` is emitted as enabled and still admitted.
    let mut with_oauth = project.clone();
    with_oauth["oauth"] = json!({"enabled": true, "tld": "gy"});
    let oauth_bytes = request(&with_oauth, json!({"node-demo":{}}));
    let mut oauth_reviewed = review_routed(&oauth_bytes, &[], &permit).unwrap();
    assert_eq!(
        oauth_reviewed.route.as_ref().unwrap().routing.hostnames,
        vec![
            "node-demo.hack.gy".to_owned(),
            "node-demo.hack.local".to_owned(),
            "node-demo.node-demo.localhost".to_owned()
        ]
    );
    oauth_reviewed.pin_images(&pin).unwrap();
}
