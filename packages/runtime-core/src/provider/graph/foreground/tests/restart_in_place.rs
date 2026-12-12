//! `graph extend --restart-in-place` against a fixture engine: an unchanged
//! live graph restarts its exact containers (retaining stop, then start, no
//! create or removal); every refusal happens before any write or engine effect.
use super::fixture;
use crate::owned_tmp_root::OwnedTmpRoot;
use crate::provider::engine::fixture::with_provider;
use crate::provider::graph::{self, restart_in_place, startup::Driver as _};
use crate::provider::{Profile, environment::ManagedInput, identity, state};
use crate::{CandidateError, project};
use project::{NormalizedComposeOptions, PlanOptions, execution::Condition};
use reqwest::Method;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

struct ProviderAlias {
    link: PathBuf,
    target: PathBuf,
}

impl Drop for ProviderAlias {
    fn drop(&mut self) {
        if fs::read_link(&self.link).is_ok_and(|target| target == self.target) {
            fs::remove_file(&self.link).unwrap();
        }
    }
}

/// Engine requests other than reads, in order.
type Effects = Rc<RefCell<Vec<String>>>;

fn fake_engine(
    image: String,
    web_id: String,
    web: Rc<RefCell<Value>>,
    effects: Effects,
    case: Case,
) -> impl FnMut(Method, &str, Option<&Value>) -> Result<Value, CandidateError> + use<> {
    let inspect_image = format!("/v1.53/images/{image}/json");
    let inspect_web = format!("/v1.53/containers/{web_id}/json");
    let stop_web = format!("/v1.53/containers/{web_id}/stop?t=");
    let start_web = format!("/v1.53/containers/{web_id}/start");
    move |method, path, _body| match (method, path) {
        (Method::GET, "/version") => Ok(json!({
            "Version": crate::provider::artifact::ENGINE_VERSION, "Os": "linux", "Arch": "arm64", "ApiVersion": "1.53"
        })),
        (Method::GET, path) if path == inspect_image => {
            Ok(json!({"Id": image, "Os": "linux", "Architecture": "arm64", "Config": {}}))
        }
        (Method::GET, path) if path == inspect_web => Ok(web.borrow().clone()),
        (Method::POST, path) if path.starts_with(&stop_web) => {
            effects.borrow_mut().push("stop".into());
            if case == Case::StopFails {
                return Err(CandidateError::new(
                    "engine_rejected",
                    "Fixture engine refused the stop.",
                ));
            }
            assert_eq!(web.borrow()["State"]["Running"], true);
            web.borrow_mut()["State"] = state("exited", false, 0, 143);
            Ok(Value::Null)
        }
        (Method::POST, path) if path == start_web => {
            effects.borrow_mut().push("start".into());
            assert_eq!(web.borrow()["State"]["Status"], "exited");
            if case == Case::StartFails {
                return Err(CandidateError::new(
                    "engine_rejected",
                    "Fixture engine refused the start.",
                ));
            }
            let mut running = state("running", true, 9, 0);
            if case == Case::SlowHealth {
                // The resumed service never reports healthy within the budget.
                running["Health"] = json!({"Status": "starting"});
            }
            web.borrow_mut()["State"] = running;
            Ok(Value::Null)
        }
        (method, path) => {
            effects.borrow_mut().push(format!("{method} {path}"));
            panic!("unexpected fixture Engine request {method} {path}")
        }
    }
}

/// A complete engine state, as shutdown validation requires it.
fn state(status: &str, running: bool, pid: u64, exit: u64) -> Value {
    json!({
        "Status": status, "Running": running, "Paused": false, "Restarting": false,
        "Dead": false, "OOMKilled": false, "Pid": pid, "ExitCode": exit
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Case {
    Unchanged,
    SharedEdit,
    MissingContract,
    ChangedPolicy,
    ChangedReadiness,
    /// The forwarded environment is already expired before any effect.
    Expired,
    /// Private values differ from those the owner started with.
    ManagedChanged,
    /// The owner recorded no digest (for example after an append).
    NoDigest,
    /// The Compose input changed, so the reviewed plan differs.
    ComposeChanged,
    /// The service is paused (a sleeping graph's container state).
    Paused,
    /// The engine refuses the stop after the journal, and again in the
    /// rollback: an uncertain rollback keeps the journal for `hack down`.
    StopFails,
    /// The engine refuses the resumed start (partial resume): the rollback
    /// leaves the service stopped and clears the journal.
    StartFails,
    /// The resumed service stays `starting` past the start budget.
    SlowHealth,
}

#[test]
fn unchanged_graph_restarts_its_containers_in_place() {
    restart_case(Case::Unchanged);
}

#[test]
fn a_shared_edit_restarts_only_with_the_retained_execution_contract() {
    restart_case(Case::SharedEdit);
    restart_case(Case::MissingContract);
    restart_case(Case::ChangedPolicy);
}

#[test]
fn a_changed_readiness_goal_refuses_before_any_effect() {
    restart_case(Case::ChangedReadiness);
}

#[test]
fn expired_delivery_refuses_before_any_effect_with_the_default_budget() {
    restart_case(Case::Expired);
}

#[test]
fn changed_private_values_refuse_before_any_effect() {
    restart_case(Case::ManagedChanged);
}

#[test]
fn an_owner_without_a_recorded_digest_refuses_before_any_effect() {
    restart_case(Case::NoDigest);
}

#[test]
fn changed_compose_input_refuses_before_any_effect() {
    restart_case(Case::ComposeChanged);
}

#[test]
fn a_paused_service_refuses_before_any_effect() {
    restart_case(Case::Paused);
}

#[test]
fn a_stop_failure_after_the_journal_is_a_failure_and_never_resumes() {
    restart_case(Case::StopFails);
}

#[test]
fn a_failed_resume_rolls_back_to_stopped_and_is_never_a_refusal() {
    restart_case(Case::StartFails);
}

#[test]
fn a_service_slower_than_the_start_budget_fails_and_rolls_back() {
    restart_case(Case::SlowHealth);
}

fn restart_case(case: Case) {
    let (_home, candidate, run) = fixture();
    let fixture = graph::tests::Fixture::new();
    let project = &fixture.0;
    let file = Path::new("compose.yaml");
    let image = format!("sha256:{}", "c".repeat(64));
    let web = if case == Case::SlowHealth {
        json!({"image":image,"network_mode":"none","volumes":["./src:/app:ro"],
            "healthcheck":{"test":["CMD","true"],"interval":"1s"}})
    } else {
        json!({"image":image,"network_mode":"none","volumes":["./src:/app:ro"]})
    };
    let goal = if case == Case::SlowHealth {
        Condition::Healthy
    } else {
        Condition::Started
    };
    let old = json!({"services":{"web":web}}).to_string();
    fs::create_dir(project.join("src")).unwrap();
    fs::write(project.join("src/marker"), "source").unwrap();
    fs::write(project.join(file), &old).unwrap();

    let namespace = candidate.plan(project).unwrap().namespace;
    let hash = |bytes: &str| format!("{:x}", crate::Hex(Sha256::digest(bytes.as_bytes())));
    let old_hash = hash(&old);
    let compose = NormalizedComposeOptions {
        project,
        branch: None,
        expected_namespace: &namespace,
        compose_file: file,
        expected_compose_sha256: &old_hash,
        compose_bytes: old.as_bytes(),
        profiles: &[],
    };
    let cold = project::plan_normalized(&candidate, compose).unwrap();
    let old_input = graph::extend::Input::read(compose, &cold.plan).unwrap();
    let old_identity = graph::NormalizedInputIdentity {
        namespace: namespace.clone(),
        original_compose_sha256: old_hash.clone(),
        normalized_compose_sha256: cold.plan.compose_sha256.clone(),
    };

    let share = crate::provider::ProjectShareIntent::approve(project, true).unwrap();
    let mut owner = state::Owner::create_with_project_share(
        &candidate,
        Profile::Research,
        None,
        Default::default(),
        None,
        Some(share),
    )
    .unwrap();
    let approved_share = owner.project_share.as_ref().unwrap();
    let guest_mount = approved_share.guest_path.clone();
    let guest_source = approved_share.bind_path("src").unwrap();
    let _alias = ProviderAlias {
        link: owner.short_home.clone(),
        target: candidate.state_root.join("run/smolvm/home"),
    };
    let boot = "a1234567-1234-4123-8123-a12345678901";
    owner.phase = "running".into();
    owner.guest_boot_id = Some(boot.into());
    owner.save(&candidate).unwrap();
    drop(state::Lock::acquire(&candidate.state_root.join("run/smolvm")).unwrap());
    let _control = OwnedTmpRoot::new(
        graph::startup::process_control_root(
            &candidate.state_root,
            &owner.token,
            boot,
            &run,
            &identity::observe(std::process::id() as i32).unwrap(),
        )
        .unwrap(),
    );
    let root = graph::directory(&candidate, &run).unwrap();
    state::private_directory(&root).unwrap();

    let web_id = "d".repeat(64);
    let mut receipt: graph::Receipt = serde_json::from_value(json!({
        "version": 1, "run": run, "owner": owner.token, "namespace": namespace,
        "plan_id": cold.plan_id, "phase": "ready-observed", "normalized_input": old_identity,
        "readiness": {"web": goal}, "resources": {}
    }))
    .unwrap();
    let web_inspection = Rc::new(RefCell::new(Value::Null));
    let effects: Effects = Rc::new(RefCell::new(Vec::new()));
    // The owner started without private values. Compose declares none, so the
    // compiled input admits none; a value only in the restart request is a
    // change the keyed digest refuses before anything is compiled.
    let started_values: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let restart_values = if case == Case::ManagedChanged {
        BTreeMap::from([(
            "web".to_owned(),
            BTreeMap::from([("TOKEN".to_owned(), "two".to_owned())]),
        )])
    } else {
        started_values.clone()
    };
    let (outcome, writes) = with_provider(
        &candidate,
        root.join("state.json"),
        fake_engine(
            image.clone(),
            web_id.clone(),
            Rc::clone(&web_inspection),
            Rc::clone(&effects),
            case,
        ),
        move |script, args, input| {
            assert!(input.is_none());
            assert_eq!(args.len(), 1);
            if script.contains("startup-absent-v1") {
                assert!(args[0].starts_with("/storage/hack-graph-startup/"));
                "startup-absent-v1\n".into()
            } else {
                if script.contains("realpath") {
                    assert_eq!(args[0], guest_source);
                } else {
                    assert!(script.contains("virtiofs"));
                    assert_eq!(args[0], guest_mount);
                }
                String::new()
            }
        },
        || {
            // Mirror the CLI default, including the stop allowance in the request.
            let budget = Duration::from_secs(if case == Case::SlowHealth { 2 } else { 300 });
            let now = Instant::now();
            let request_budget = graph::extend::RequestBudget::new(
                now,
                budget,
                true,
                (case == Case::Expired).then_some(now),
            );
            let mut startup = graph::HostRelayRuntime::new_for_run(
                &candidate,
                Path::new("unused"),
                &"0".repeat(64),
                Vec::new(),
                &run,
            )
            .unwrap();
            startup.extension_input = Some(old_input);
            let files = BTreeMap::new();
            if case != Case::NoDigest {
                startup.managed_digest = Some(
                    restart_in_place::ManagedDigest::new(ManagedInput {
                        values: &started_values,
                        files: &files,
                    })
                    .unwrap(),
                );
            }
            startup.early_publications = Some(super::super::publishers::EarlyPublications::new(
                &BTreeMap::new(),
                request_budget.operation,
            ));
            let engine = graph::Engine::connect(&candidate).unwrap();
            let source =
                graph::source::prepare_mode(&candidate, &engine, &cold.plan, None, false, true)
                    .unwrap()
                    .unwrap();
            let cold_inputs = project::inputs::compile_scoped_normalized(
                &candidate,
                compose,
                &cold.plan_id,
                &BTreeMap::new(),
                &BTreeMap::new(),
            )
            .unwrap()
            .executable;
            let mut prepared = graph::config::prepare(
                cold_inputs,
                &receipt.readiness,
                &run,
                &owner.token,
                Some(&source),
            )
            .unwrap();
            receipt.resources = prepared.resources;
            let web = receipt.resources.get_mut("container:web").unwrap();
            web.id = Some(web_id.clone());
            web.phase = "started".into();
            let web = &receipt.resources["container:web"];
            *web_inspection.borrow_mut() = json!({
                "Id": web_id, "Name": web.name, "Image": image,
                "Config": {"Labels": graph::expected_labels(&receipt, web), "StopTimeout": 2},
                "HostConfig": prepared.configs["web"]["HostConfig"],
                "State": if case == Case::Paused {
                    let mut paused = state("paused", true, 7, 0);
                    paused["Paused"] = json!(true);
                    paused
                } else {
                    let mut running = state("running", true, 7, 0);
                    if case == Case::SlowHealth {
                        running["Health"] = json!({"Status": "healthy"});
                    }
                    running
                }
            });
            receipt.source = Some(source.binding);
            if case == Case::MissingContract {
                receipt.source.as_mut().unwrap().shared_contract = None;
            }
            startup
                .prepare(&engine, &mut receipt, &root, &mut prepared.configs)
                .unwrap();
            drop(engine);
            let generation = graph::service_exec_generation(&receipt).unwrap();
            let before = fs::read(root.join("state.json")).unwrap();

            let edited = matches!(
                case,
                Case::SharedEdit | Case::MissingContract | Case::ChangedPolicy
            );
            if edited {
                fs::write(project.join("src/new.txt"), "ordinary edit").unwrap();
                if case == Case::ChangedPolicy {
                    fs::write(project.join(".gitignore"), "scratch/\n").unwrap();
                }
            }
            let changed = json!({"services":{"web":{"image":image,"network_mode":"none","volumes":["./src:/app:ro"],"environment":{"MODE":"changed"}}}}).to_string();
            let request = if case == Case::ComposeChanged {
                fs::write(project.join(file), &changed).unwrap();
                changed
            } else {
                old.clone()
            };
            let request_hash = hash(&request);
            let request_options = NormalizedComposeOptions {
                expected_compose_sha256: &request_hash,
                compose_bytes: request.as_bytes(),
                ..compose
            };
            let reviewed = project::plan_normalized(&candidate, request_options).unwrap();
            if edited {
                assert_ne!(cold.plan_id, reviewed.plan_id);
                assert_eq!(cold.plan.compose_sha256, reviewed.plan.compose_sha256);
            }
            let requested_goal = if case == Case::ChangedReadiness {
                Condition::Completed
            } else {
                goal
            };
            let result = graph::extend::run(
                &candidate,
                graph::extend::Selection {
                    options: graph::NormalizedRunOptions {
                        compose: request_options,
                        run: graph::RunOptions {
                            project: PlanOptions {
                                project,
                                branch: None,
                                profiles: &[],
                                compose_file: file,
                            },
                            expected_plan: &reviewed.plan_id,
                            readiness: &BTreeMap::from([("web".into(), requested_goal)]),
                            // The run binds its source through the approved share.
                            shared_source: true,
                            live_source: false,
                            release_initializer_cache: BTreeSet::new(),
                            routing_enrolled: false,
                            loopback_ports: false,
                            source_revision: None,
                            non_secret_values: &BTreeMap::new(),
                            run_id: &run,
                            timeout: budget,
                        },
                    },
                    generation: &generation,
                    combined: None,
                    managed: ManagedInput {
                        values: &restart_values,
                        files: &files,
                    },
                    budget: request_budget,
                },
                &mut startup,
            );
            let after = fs::read(root.join("state.json")).unwrap();
            (
                result.map(|started| started.services),
                before == after,
                startup.managed_digest.is_some(),
            )
        },
    );
    let (result, unchanged_state, digest_kept) = outcome;

    if matches!(case, Case::StartFails | Case::SlowHealth) {
        let error = result.expect_err("failed");
        // Never the refusal: the CLI reports it and does not fall back.
        // Only the settled rollback's own code says the services are stopped.
        assert_eq!(error.code, restart_in_place::ROLLED_BACK, "{case:?}");
        assert!(
            effects
                .borrow()
                .starts_with(&["stop".into(), "start".into()])
        );
        // The settled rollback leaves the service stopped, data retained, and
        // clears the journal: a settled all-stopped graph for the frontend.
        let (saved, _) = graph::load_at(root.clone(), &run, &owner.token).unwrap();
        assert!(saved.extending.is_empty(), "{case:?}");
        assert_eq!(saved.resources["container:web"].id, Some(web_id));
        assert_eq!(web_inspection.borrow()["State"]["Running"], false);
        assert!(digest_kept);
        return;
    }
    if case == Case::StopFails {
        let error = result.expect_err("failed");
        // After the journal a failure keeps its own code: the CLI must not
        // fall back to a full restart, and nothing was started again. The
        // rollback's stop fails too, so it is reported unconfirmed.
        assert_eq!(error.code, "graph_extend_incomplete");
        assert!(!effects.borrow().iter().any(|effect| effect == "start"));
        assert!(effects.borrow().iter().any(|effect| effect == "stop"));
        let (saved, _) = graph::load_at(root.clone(), &run, &owner.token).unwrap();
        assert_eq!(saved.extending, BTreeSet::from(["web".into()]));
        // The journal was durable before the stop was requested.
        assert!(writes.iter().any(|bytes| {
            serde_json::from_slice::<graph::Receipt>(bytes)
                .is_ok_and(|state| state.extending == BTreeSet::from(["web".into()]))
        }));
        let _ = unchanged_state;
        assert!(digest_kept);
        return;
    }
    if !matches!(case, Case::Unchanged | Case::SharedEdit) {
        let error = result.expect_err("refused");
        assert_eq!(error.code, restart_in_place::REFUSED, "{case:?}");
        assert!(
            effects.borrow().is_empty(),
            "{case:?}: {:?}",
            effects.borrow()
        );
        assert!(unchanged_state, "{case:?} must not write the journal");
        assert_eq!(digest_kept, case != Case::NoDigest);
        return;
    }
    assert_eq!(result.unwrap(), BTreeSet::from(["web".into()]));
    // The same container: one retaining stop, then one start. No create or removal.
    assert_eq!(*effects.borrow(), vec!["stop", "start"]);
    assert!(digest_kept, "a restart keeps the recorded digest");
    // Journal first: the restart is recorded before the stop and cleared at commit.
    let (_, prior) = writes.split_last().unwrap();
    let journaled: Vec<graph::Receipt> = prior
        .iter()
        .map(|bytes| serde_json::from_slice(bytes).unwrap())
        .collect();
    assert!(
        journaled
            .iter()
            .any(|state| state.extending == BTreeSet::from(["web".into()]))
    );
    let (saved, _) = graph::load_at(root.clone(), &run, &owner.token).unwrap();
    assert!(saved.extending.is_empty());
    assert_eq!(saved.phase, "ready-observed");
    // Input identity is unchanged: no combined review replaced it.
    assert_eq!(saved.normalized_input, Some(old_identity));
    assert!(saved.input_plan_id.is_none());
    assert_eq!(saved.plan_id, cold.plan_id);
    assert_eq!(saved.source, receipt.source);
    assert_eq!(saved.resources["container:web"].id, Some(web_id));
    assert_eq!(saved.resources["container:web"].phase, "started");
    assert!(!root.join("state.pending").exists());
}
