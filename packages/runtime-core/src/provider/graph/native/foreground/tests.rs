use super::*;
use crate::provider::state;
use hack_config_compiler::environment::EnvMetadata;
use std::{
    fs,
    os::unix::{
        fs::{DirBuilderExt, PermissionsExt, symlink},
        net::UnixListener,
    },
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

const RUN: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
struct Fixture {
    root: PathBuf,
    project: PathBuf,
    candidate: Candidate,
}
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "native-foreground-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let project = root.join("project");
        let home = root.join("home");
        for path in [&project, &project.join(".hack"), &home] {
            fs::DirBuilder::new().mode(0o700).create(path).unwrap();
        }
        fs::write(project.join(".hack/hack.project.json"), json!({
            "schema_version":1, "name":"fixture", "services":{"web":{
                "image":format!("sha256:{}", "d".repeat(64)), "command":{"exec":["/bin/echo","$EXACT"]}
            }}
        }).to_string()).unwrap();
        Self {
            root,
            project,
            candidate: Candidate::discover(&home).unwrap(),
        }
    }
    fn prepared(&self) -> selection::Prepared {
        let metadata: EnvMetadata = serde_json::from_value(json!({
            "metadata_version":1, "overlay":null, "overlay_exists":false,
            "workloads":{"web":{}}, "inactive_scopes":[]
        }))
        .unwrap();
        selection::select(
            &self.candidate,
            selection::Options {
                project: &self.project,
                branch: Some("fixture"),
                run: RUN,
                profiles: &[],
                explicit_overlay: None,
                metadata,
                deadline: Instant::now() + Duration::from_secs(60),
                publish_route: false,
                global_domain: None,
            },
        )
        .unwrap()
        .prepare(&self.candidate, &BTreeMap::new())
        .unwrap()
    }
    fn receipt(&self) -> Receipt {
        let prepared = self.prepared();
        let config = configuration(prepared.input(), &"c".repeat(32)).unwrap();
        Receipt::preparing(
            &config,
            &"c".repeat(32),
            "12345678-abcd-abcd-abcd-123456789abc",
        )
        .unwrap()
    }
    fn owner_root(&self) -> PathBuf {
        owner::root(&self.candidate, RUN).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if self.owner_root().exists() {
            fs::remove_dir_all(self.owner_root()).unwrap();
        }
        fs::remove_dir_all(&self.root).unwrap();
    }
}
fn status(receipt: Receipt) -> Reply {
    let observations = receipt
        .readiness
        .keys()
        .map(|key| (key.clone(), None))
        .collect();
    Reply {
        version: 2,
        kind: ReplyKind::NativeGraphControlReply,
        run: RUN.into(),
        review: receipt.review.review_id().into(),
        result: Outcome::Status {
            snapshot: Snapshot {
                receipt,
                observations,
            },
        },
    }
}

#[test]
fn authored_interactive_exec_half_close_keeps_client_alive_until_reader_closes() {
    // A macOS socket pair can be inherited if an unrelated thread forks
    // before the close-on-exec flags are set (HACK-2745).
    crate::provider::run_isolated(
        "provider::graph::native::foreground::tests::authored_interactive_exec_half_close_child",
        crate::provider::ISOLATED_HANG_GUARD,
    );
}

#[test]
#[ignore = "isolated child launched by authored_interactive_exec_half_close_keeps_client_alive_until_reader_closes"]
fn authored_interactive_exec_half_close_child() {
    use std::os::unix::net::UnixStream;

    let fixture = Fixture::new();
    let receipt = fixture.receipt();
    let review = &receipt.review;
    let (mut client, mut server) = UnixStream::pair().unwrap();
    let budget = Duration::from_secs(1);
    transport::write(
        &mut client,
        &Request {
            version: 2,
            kind: RequestKind::NativeGraphControl,
            run: RUN.into(),
            review: review.review_id().into(),
            action: Action::InteractiveExec,
            console_size: Some([24, 80]),
            session: Some("12345678-abcd-abcd-abcd-123456789abc".into()),
            logs: None,
            exec: Some(runtime::ExecSelection {
                service: "web".into(),
                argv: vec!["/bin/sh".into()],
                workdir: None,
            }),
            one_off: None,
            environment: None,
            terminal_environment: false,
        },
        budget,
    )
    .unwrap();
    let request: Request = transport::read(&mut server, budget, 512 * 1024).unwrap();
    request.validate(review).unwrap();
    let watch = transport::ClientWatch::half_closed(&server).unwrap();
    assert!(!watch.disconnected());
    drop(client);
    assert!(watch.disconnected());

    // The requester keeps its control descriptor while it waits for admission.
    // A normal framing half-close must not cancel it. Losing the frontend must.
    let (input, mut frontend) = UnixStream::pair().unwrap();
    frontend.write_all(&[0; 4]).unwrap();
    let (leash, _) = crate::provider::interactive_terminal::Leash::receive(input.into()).unwrap();
    let (mut control, mut owner) = UnixStream::pair().unwrap();
    let lifetime = leash.watch_control(&control).unwrap();
    let mut request = request;
    request.version = ACCEPTING_VERSION;
    transport::write(&mut control, &request, budget).unwrap();
    let received: Request = transport::read(&mut owner, budget, 512 * 1024).unwrap();
    received.validate(review).unwrap();
    transport::send_marker(&owner, ACCEPTED, budget).unwrap();
    assert!(owner_accepted(&control, Instant::now() + budget).unwrap());
    let admission = transport::ClientWatch::half_closed(&owner).unwrap();
    assert!(!admission.disconnected());
    drop(frontend);
    // The requester leaves its descriptor wait on shutdown and drops both
    // handles. On macOS the owner's write filter may need that last close.
    let deadline = Instant::now() + Duration::from_secs(5);
    let result = crate::provider::interactive_handoff::receive(&control, deadline);
    assert_eq!(result.unwrap_err().code, "session_cleanup_uncertain");
    assert!(Instant::now() < deadline, "handoff reached its timeout");
    assert!(leash.check().is_err());
    drop(lifetime);
    drop(control);
    assert!(admission.disconnected());
}

#[test]
fn real_compiler_review_crosses_authenticated_native_socket_without_compose_fields() {
    let fixture = Fixture::new();
    let receipt = fixture.receipt();
    let mut publication = owner::Publication::bind(&fixture.candidate, &receipt.review).unwrap();
    journal::reserve(&fixture.candidate, &receipt).unwrap();
    assert!(owner::present(&fixture.candidate, RUN).unwrap());
    std::thread::scope(|scope| {
        let caller = scope.spawn(|| {
            request(
                &fixture.candidate,
                RequestOptions {
                    run: RUN,
                    action: Action::Status,
                },
            )
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut stream = loop {
            if let Some(stream) = publication.accept().unwrap() {
                break stream;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        };
        let input: Request = transport::read(&mut stream, Duration::from_secs(1), 4096).unwrap();
        input.validate(&receipt.review).unwrap();
        if input.version == ACCEPTING_VERSION {
            transport::send_marker(&stream, ACCEPTED, Duration::from_secs(1)).unwrap();
        }
        assert!(matches!(input.action, Action::Status));
        transport::write(
            &mut stream,
            &status(receipt.clone()),
            Duration::from_secs(1),
        )
        .unwrap();
        let reply = caller.join().unwrap().unwrap();
        assert_eq!(reply["version"], 2);
        assert_eq!(reply["kind"], "native-graph-control-reply");
        assert_eq!(reply["result"]["outcome"], "status");
        assert!(reply.get("planId").is_none());
    });
    publication.finish().unwrap();
    assert!(!owner::present(&fixture.candidate, RUN).unwrap());
}

#[test]
fn native_requests_and_replies_refuse_wrong_kind_version_scope_and_unknown_fields() {
    let fixture = Fixture::new();
    let receipt = fixture.receipt();
    let encoded = json!({"version":2,"kind":"native-graph-control","run":RUN,
        "review":receipt.review.review_id(),"action":"status"});
    for (field, value) in [
        ("kind", json!("graph-control")),
        ("action", json!("restart")),
        ("plan_id", json!("foreign")),
    ] {
        let mut bad = encoded.clone();
        bad[field] = value;
        assert!(serde_json::from_value::<Request>(bad).is_err());
    }
    for (field, value) in [
        ("version", json!(1)),
        ("run", json!("a".repeat(32))),
        ("review", json!("e".repeat(64))),
    ] {
        let mut bad = encoded.clone();
        bad[field] = value;
        assert!(
            serde_json::from_value::<Request>(bad)
                .unwrap()
                .validate(&receipt.review)
                .is_err()
        );
    }
    let reply = status(receipt.clone());
    reply
        .validate(&receipt, Action::Status, None, None, None)
        .unwrap();
    let encoded = serde_json::to_value(reply).unwrap();
    for (field, value) in [
        ("kind", json!("graph-control-reply")),
        ("values", json!("private-canary")),
    ] {
        let mut bad = encoded.clone();
        bad[field] = value;
        assert!(serde_json::from_value::<Reply>(bad).is_err());
    }
    let mut bad = encoded.clone();
    bad["result"]["snapshot"]["observations"]["web"] =
        json!({"state":"created","extra":"private-canary"});
    assert!(serde_json::from_value::<Reply>(bad).is_err());
    let mut bad = encoded.clone();
    bad["result"]["snapshot"]["observations"]["web"] =
        json!({"state":"running","health":"healthy"});
    serde_json::from_value::<Reply>(bad)
        .unwrap()
        .validate(&receipt, Action::Status, None, None, None)
        .unwrap();
    for (pointer, value) in [
        ("/version", json!(1)),
        ("/review", json!("e".repeat(64))),
        ("/result/snapshot/observations", json!({})),
    ] {
        let mut bad = encoded.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        assert!(
            serde_json::from_value::<Reply>(bad)
                .unwrap()
                .validate(&receipt, Action::Status, None, None, None)
                .is_err()
        );
    }
    let mut bad = encoded.clone();
    bad["result"]["snapshot"]["receipt"]["version"] = json!(1);
    assert!(serde_json::from_value::<Reply>(bad).is_err());
    let mut cleaned = Reply {
        version: 2,
        kind: ReplyKind::NativeGraphControlReply,
        run: RUN.into(),
        review: receipt.review.review_id().into(),
        result: Outcome::Cleaned {
            receipt: receipt.clone(),
        },
    };
    assert!(
        cleaned
            .validate(&receipt, Action::Cleanup, None, None, None)
            .is_err()
    );
    if let Outcome::Cleaned { receipt } = &mut cleaned.result {
        receipt.phase = Phase::Removed;
        for resource in receipt.resources.values_mut() {
            resource.phase = "removed".into();
        }
    }
    cleaned
        .validate(&receipt, Action::Cleanup, None, None, None)
        .unwrap();
}

#[test]
fn native_stop_details_require_the_exact_journal_membership_and_closed_stage() {
    let fixture = Fixture::new();
    let receipt = fixture.receipt();
    journal::reserve(&fixture.candidate, &receipt).unwrap();
    journal::read_control(&fixture.candidate, &receipt.review).unwrap();
    let encoded = json!({
        "version":2,"kind":"native-graph-control-reply","run":RUN,"review":receipt.review.review_id(),
        "result":{"outcome":"refused","code":"engine_protocol","stop_failures":{
            "version":1,"failures":[{"service":"web","stage":"timeout"}]
        }}
    });
    let reply: Reply = serde_json::from_value(encoded.clone()).unwrap();
    reply
        .validate(&receipt, Action::Cleanup, None, None, None)
        .unwrap();
    for (pointer, value) in [
        ("/result/code", json!("native_graph_foreground")),
        ("/result/stop_failures/failures/0/service", json!("foreign")),
        (
            "/result/stop_failures/failures/0/service",
            json!("a".repeat(64)),
        ),
        (
            "/result/stop_failures/failures",
            json!([
                {"service":"web","stage":"timeout"},{"service":"web","stage":"response"}
            ]),
        ),
    ] {
        let mut bad = encoded.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        assert!(
            serde_json::from_value::<Reply>(bad)
                .unwrap()
                .validate(&receipt, Action::Cleanup, None, None, None)
                .is_err(),
            "{pointer}"
        );
    }
    let mut bad = encoded;
    bad["result"]["stop_failures"]["failures"][0]["stage"] = json!("private-error");
    assert!(serde_json::from_value::<Reply>(bad).is_err());
    let path = journal::directory(&fixture.candidate, RUN).unwrap();
    state::write(&path.join("state.pending"), &receipt).unwrap();
    assert!(journal::read_control(&fixture.candidate, &receipt.review).is_err());
    assert!(!fixture.candidate.state_root.join("run/smolvm").exists());
}

#[test]
fn owner_codec_refuses_legacy_kind_unknown_fields_and_wrong_process_incarnation() {
    for (pointer, value) in [
        ("/version", json!(1)),
        ("/kind", json!("compose")),
        ("/candidate", json!("/foreign")),
        ("/process/start_micros", json!(0)),
        ("/process/start_micros", json!(1)),
        ("/process/pid", json!(2_000_000)),
        ("/host_boot_uuid", json!(0)),
        (
            "/host_boot_uuid",
            json!("00000000-0000-0000-0000-000000000000"),
        ),
        (
            "/host_boot_uuid",
            json!("00000000-0000-0000-0000-000000000001"),
        ),
        ("/values", json!("private-canary")),
    ] {
        let fixture = Fixture::new();
        let review = fixture.receipt().review;
        let publication = owner::Publication::bind(&fixture.candidate, &review).unwrap();
        let file = fixture.owner_root().join("owner.json");
        let mut bad: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        if pointer == "/values" {
            bad["values"] = value;
        } else {
            *bad.pointer_mut(pointer).unwrap() = value;
        }
        fs::write(&file, serde_json::to_vec(&bad).unwrap()).unwrap();
        assert!(
            owner::Pin::load(&fixture.candidate, RUN).is_err(),
            "{pointer}"
        );
        assert!(publication.verify().is_err(), "{pointer}");
        assert!(DirectGuard::acquire(&fixture.candidate, RUN).is_err());
        assert!(file.exists());
    }
}

#[test]
fn publication_five_binds_session_and_preserves_closed_legacy_live_codecs() {
    let fixture = Fixture::new();
    let review = fixture.receipt().review;
    let publication = owner::Publication::bind(&fixture.candidate, &review).unwrap();
    let file = fixture.owner_root().join("owner.json");
    let bytes = fs::read(&file).unwrap();
    let qualified: Value = serde_json::from_slice(&bytes).unwrap();
    // Version 5: the session-qualified record of an owner that accepts commands.
    assert_eq!(qualified["version"], 5);
    assert!(
        qualified["host_boot_uuid"] == serde_json::to_value(host_boot::read().unwrap()).unwrap(),
        "Publication must retain the observed boot qualifier"
    );
    assert!(qualified.get("host_boot_micros").is_none());
    let boot = crate::provider::host_filesystem::host_boot_micros().unwrap();

    owner::Pin::load(&fixture.candidate, RUN).unwrap();
    publication.verify().unwrap();
    assert!(DirectGuard::acquire(&fixture.candidate, RUN).is_err());

    let mut legacy_three = qualified.clone();
    legacy_three["version"] = json!(3);
    legacy_three
        .as_object_mut()
        .unwrap()
        .remove("host_boot_uuid");
    legacy_three["host_boot_micros"] = json!(boot);
    fs::write(&file, serde_json::to_vec(&legacy_three).unwrap()).unwrap();
    owner::Pin::load(&fixture.candidate, RUN)
        .unwrap()
        .connect()
        .unwrap();
    assert!(publication.verify().is_err());
    // V3 remains strictly calendar-qualified rather than acquiring inferred UUID authority.
    legacy_three["host_boot_micros"] = json!(boot + 1);
    fs::write(&file, serde_json::to_vec(&legacy_three).unwrap()).unwrap();
    assert!(owner::Pin::load(&fixture.candidate, RUN).is_err());

    let mut old = qualified.clone();
    old["version"] = json!(2);
    old.as_object_mut().unwrap().remove("host_boot_uuid");
    fs::write(&file, serde_json::to_vec(&old).unwrap()).unwrap();
    // Exact legacy live authentication remains available without inventing host boot.
    let legacy = owner::Pin::load(&fixture.candidate, RUN).unwrap();
    legacy.connect().unwrap();
    assert!(DirectGuard::acquire(&fixture.candidate, RUN).is_err());
    assert!(publication.verify().is_err());

    for host_boot in [json!(boot), Value::Null] {
        let mut wrong_version = old.clone();
        wrong_version["host_boot_micros"] = host_boot;
        fs::write(&file, serde_json::to_vec(&wrong_version).unwrap()).unwrap();
        assert!(owner::Pin::load(&fixture.candidate, RUN).is_err());
    }
    let mut missing_boot = old;
    missing_boot["version"] = json!(3);
    fs::write(&file, serde_json::to_vec(&missing_boot).unwrap()).unwrap();
    assert!(owner::Pin::load(&fixture.candidate, RUN).is_err());
    assert!(file.exists());
    assert!(!fixture.candidate.state_root.join("run/smolvm").exists());
}

#[test]
fn session_change_or_unavailable_reader_refuses_live_and_retired_fences() {
    let fixture = Fixture::new();
    let review = fixture.receipt().review;
    let first = "12345678-abcd-abcd-abcd-123456789abc";
    let _boot = host_boot::test::Guard::set(Some(first));
    let mut publication = owner::Publication::bind(&fixture.candidate, &review).unwrap();
    let pin = owner::Pin::load(&fixture.candidate, RUN).unwrap();
    pin.connect().unwrap();
    for changed in [Some("12345678-abcd-abcd-abcd-123456789abd"), None] {
        let _drift = host_boot::test::Guard::set(changed);
        assert!(pin.verify().is_err());
        assert!(pin.connect().is_err());
        assert!(publication.verify().is_err());
        assert!(publication.finish().is_err());
        assert!(fixture.owner_root().join("owner.json").exists());
    }
    publication.finish().unwrap();
    pin.verify_retired().unwrap();
    let _drift = host_boot::test::Guard::set(None);
    assert!(pin.verify_retired().is_err());
}

#[test]
fn session_codec_refuses_missing_mixed_downgraded_and_unknown_qualifiers() {
    let fixture = Fixture::new();
    let publication =
        owner::Publication::bind(&fixture.candidate, &fixture.receipt().review).unwrap();
    let file = fixture.owner_root().join("owner.json");
    let original: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    for case in [
        "missing",
        "null",
        "uppercase",
        "micros",
        "v3",
        "v2",
        "future",
    ] {
        let mut bad = original.clone();
        match case {
            "missing" => {
                bad.as_object_mut().unwrap().remove("host_boot_uuid");
            }
            "null" => bad["host_boot_uuid"] = Value::Null,
            "uppercase" => bad["host_boot_uuid"] = json!("12345678-ABCD-ABCD-ABCD-123456789ABC"),
            "micros" => bad["host_boot_micros"] = json!(1),
            "v3" => bad["version"] = json!(3),
            "v2" => bad["version"] = json!(2),
            "future" => bad["version"] = json!(6),
            _ => unreachable!(),
        }
        fs::write(&file, serde_json::to_vec(&bad).unwrap()).unwrap();
        assert!(owner::Pin::load(&fixture.candidate, RUN).is_err(), "{case}");
        assert!(publication.verify().is_err(), "{case}");
    }
}

#[test]
fn uuid_drift_during_publication_and_peer_connect_refuses_final_fence() {
    let first = "12345678-abcd-abcd-abcd-123456789abc";
    let changed = "12345678-abcd-abcd-abcd-123456789abd";
    let fixture = Fixture::new();
    {
        let _drift = host_boot::test::Guard::sequence(&[Some(first), Some(changed)]);
        assert!(owner::Publication::bind(&fixture.candidate, &fixture.receipt().review).is_err());
        assert!(fixture.owner_root().join("owner.json").exists());
    }
    // Separate owned fixture keeps failed publication evidence intact.
    let other = Fixture::new();
    let _boot = host_boot::test::Guard::set(Some(first));
    let _publication = owner::Publication::bind(&other.candidate, &other.receipt().review).unwrap();
    let pin = owner::Pin::load(&other.candidate, RUN).unwrap();
    let _drift = host_boot::test::Guard::sequence(&[Some(first), Some(changed)]);
    assert!(pin.connect().is_err());
    assert!(other.owner_root().join("owner.json").exists());
}

#[test]
fn replaced_symlinked_hardlinked_and_public_owner_files_are_not_adopted() {
    for kind in ["replaced", "symlink", "hardlink", "public"] {
        let fixture = Fixture::new();
        let review = fixture.receipt().review;
        let publication = owner::Publication::bind(&fixture.candidate, &review).unwrap();
        let root = fixture.owner_root();
        let file = root.join("owner.json");
        let bytes = fs::read(&file).unwrap();
        match kind {
            "replaced" => {
                fs::rename(&file, root.join("original.json")).unwrap();
                fs::write(&file, &bytes).unwrap();
                fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
            }
            "symlink" => {
                fs::rename(&file, root.join("original.json")).unwrap();
                symlink(root.join("original.json"), &file).unwrap();
            }
            "hardlink" => fs::hard_link(&file, root.join("extra.json")).unwrap(),
            "public" => fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap(),
            _ => unreachable!(),
        }
        assert!(publication.verify().is_err(), "{kind}");
        if kind != "replaced" {
            assert!(owner::Pin::load(&fixture.candidate, RUN).is_err(), "{kind}");
        }
        assert!(file.symlink_metadata().is_ok());
    }
}

#[test]
fn replaced_socket_lock_and_parent_identity_refuse_without_cleanup() {
    for kind in ["socket", "lock", "parent"] {
        let fixture = Fixture::new();
        let review = fixture.receipt().review;
        let publication = owner::Publication::bind(&fixture.candidate, &review).unwrap();
        let root = fixture.owner_root();
        match kind {
            "socket" => {
                fs::rename(root.join("control.sock"), root.join("old.sock")).unwrap();
                let _replacement = UnixListener::bind(root.join("control.sock")).unwrap();
                fs::set_permissions(root.join("control.sock"), fs::Permissions::from_mode(0o600))
                    .unwrap();
            }
            "lock" => {
                fs::rename(root.join("operation.lock"), root.join("old.lock")).unwrap();
                let _replacement = state::Lock::acquire(&root).unwrap();
            }
            "parent" => {
                let saved = fixture.root.join("saved-owner");
                fs::rename(&root, &saved).unwrap();
                fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
            }
            _ => unreachable!(),
        }
        assert!(publication.verify().is_err(), "{kind}");
        assert!(owner::Pin::load(&fixture.candidate, RUN).is_err(), "{kind}");
        assert!(root.exists());
    }
}

#[test]
fn direct_operations_and_foreground_publication_exclude_each_other_before_provider_effects() {
    let fixture = Fixture::new();
    let review = fixture.receipt().review;
    let direct = DirectGuard::acquire(&fixture.candidate, RUN).unwrap();
    assert!(owner::Publication::bind(&fixture.candidate, &review).is_err());
    assert!(DirectGuard::acquire(&fixture.candidate, RUN).is_err());
    direct.verify().unwrap();
    drop(direct);
    let mut publication = owner::Publication::bind(&fixture.candidate, &review).unwrap();
    assert!(run(&fixture.candidate, fixture.prepared()).is_err());
    assert!(cleanup(&fixture.candidate, RUN).is_err());
    assert!(!fixture.candidate.state_root.join("run/smolvm").exists());
    assert!(
        !journal::directory(&fixture.candidate, RUN)
            .unwrap()
            .exists()
    );
    publication.finish().unwrap();
}

#[test]
fn publication_respects_shared_gate_and_existing_native_reservation() {
    let fixture = Fixture::new();
    let receipt = fixture.receipt();
    let gate = super::super::super::publication_gate::Guard::acquire(&fixture.candidate).unwrap();
    assert!(owner::Publication::bind(&fixture.candidate, &receipt.review).is_err());
    assert!(!fixture.owner_root().exists());
    drop(gate);
    journal::reserve(&fixture.candidate, &receipt).unwrap();
    assert!(owner::Publication::bind(&fixture.candidate, &receipt.review).is_err());
    assert!(!fixture.owner_root().exists());
}

/// Run one ignored dropped-publication fixture of this module alone in a child test process.
///
/// The test drops a live publication and requires its listener closed. In the shared parallel
/// test process an unrelated test's pre-exec fork (`process::clean_command`) holds a copy of
/// every descriptor open at the fork until it execs, so the dropped listener can still accept.
fn isolated(child: &str) {
    use crate::provider::test_executable::{ISOLATED_HANG_GUARD, run_isolated};
    run_isolated(
        &format!("provider::graph::native::foreground::tests::{child}"),
        ISOLATED_HANG_GUARD,
    );
}

#[test]
fn abandoned_publication_is_evidence_and_never_implicit_recovery_authority() {
    isolated("abandoned_publication_evidence_child");
}

#[test]
#[ignore = "isolated dropped-publication fixture launched by abandoned_publication_is_evidence_and_never_implicit_recovery_authority"]
fn abandoned_publication_evidence_child() {
    let fixture = Fixture::new();
    let review = fixture.receipt().review;
    let publication = owner::Publication::bind(&fixture.candidate, &review).unwrap();
    drop(publication);
    assert!(owner::present(&fixture.candidate, RUN).unwrap());
    assert!(owner::Publication::bind(&fixture.candidate, &review).is_err());
    assert!(DirectGuard::acquire(&fixture.candidate, RUN).is_err());
    let pin = owner::Pin::load(&fixture.candidate, RUN).unwrap();
    assert!(pin.connect().is_err());
    assert!(fixture.owner_root().join("owner.json").exists());
}

#[test]
fn inspect_names_only_an_exactly_absent_unpublished_journal_as_unreserved() {
    // HACK-1272: a startup refused before reservation must be distinguishable from
    // damaged or foreign receipt evidence, without weakening either refusal.
    let fixture = Fixture::new();
    let code = |fixture: &Fixture| inspect(&fixture.candidate, RUN).unwrap_err().code;
    assert_eq!(code(&fixture), "native_graph_unreserved");
    assert!(
        !journal::directory(&fixture.candidate, RUN)
            .unwrap()
            .exists()
    );

    // A published (live or abandoned) owner is evidence, never "unreserved".
    let receipt = fixture.receipt();
    let mut publication = owner::Publication::bind(&fixture.candidate, &receipt.review).unwrap();
    assert_eq!(code(&fixture), "native_graph_foreground");
    publication.finish().unwrap();
    assert_eq!(code(&fixture), "native_graph_unreserved");

    // A partial journal directory keeps the ordinary receipt refusal.
    let root = journal::directory(&fixture.candidate, RUN).unwrap();
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&root)
        .unwrap();
    assert_ne!(code(&fixture), "native_graph_unreserved");
    fs::remove_dir(&root).unwrap();

    // A public ancestor refuses instead of proving absence.
    let parent = root.parent().unwrap();
    fs::set_permissions(parent, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(code(&fixture), "native_graph_receipt");
    fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).unwrap();

    // A reserved journal is validated as before.
    journal::reserve(&fixture.candidate, &receipt).unwrap();
    assert_ne!(code(&fixture), "native_graph_unreserved");
}

#[test]
fn direct_operation_guard_refuses_replaced_lock_path() {
    let fixture = Fixture::new();
    let direct = DirectGuard::acquire(&fixture.candidate, RUN).unwrap();
    let root = fixture.owner_root();
    fs::rename(root.join("operation.lock"), root.join("old.lock")).unwrap();
    let _replacement = state::Lock::acquire(&root).unwrap();
    assert!(direct.verify().is_err());
    assert!(root.join("old.lock").exists());
}

fn admitted(mut receipt: Receipt) -> Receipt {
    receipt.phase = Phase::ReadyObserved;
    for (index, resource) in receipt.resources.values_mut().enumerate() {
        resource.id = Some(format!("{:064x}", index + 1));
        resource.phase = if resource.kind == Kind::Network {
            "created"
        } else {
            "started"
        }
        .into();
    }
    receipt.validate(RUN, &receipt.owner).unwrap();
    receipt
}
fn removed(mut receipt: Receipt) -> Receipt {
    receipt.phase = Phase::Removed;
    for resource in receipt.resources.values_mut() {
        resource.phase = "removed".into();
    }
    receipt.validate(RUN, &receipt.owner).unwrap();
    receipt
}
fn changed(mut receipt: Receipt, field: &str) -> Receipt {
    match field {
        "image" => {
            receipt.resources.get_mut("container:web").unwrap().image =
                Some(format!("sha256:{}", "a".repeat(64)))
        }
        "id" => receipt.resources.get_mut("container:web").unwrap().id = Some("a".repeat(64)),
        "readiness" => *receipt.readiness.get_mut("web").unwrap() = Condition::Healthy,
        "membership" => {
            let ready = receipt.readiness.remove("web").unwrap();
            receipt.readiness.insert("foreign".into(), ready);
            let mut resource = receipt.resources.remove("container:web").unwrap();
            resource.key = "foreign".into();
            receipt
                .resources
                .insert("container:foreign".into(), resource);
        }
        "namespace" => {
            receipt.review = native_input::Review::new(
                native_input::Scope {
                    namespace: &"a".repeat(64),
                    run: RUN,
                },
                receipt.review.compiler_identity().clone(),
            )
            .unwrap()
        }
        _ => unreachable!(),
    }
    receipt.validate(RUN, &receipt.owner).unwrap();
    receipt
}
/// The owner side of one request, as the serve loop does it: take the
/// connection, read and validate the request and, for a command, accept it.
fn accepted(
    publication: &owner::Publication,
    review: &native_input::Review,
) -> std::os::unix::net::UnixStream {
    let (stream, input) = taken(publication, review);
    if input.version == ACCEPTING_VERSION {
        transport::send_marker(&stream, ACCEPTED, Duration::from_secs(1)).unwrap();
    }
    stream
}

/// Take and validate one request without accepting it.
fn taken(
    publication: &owner::Publication,
    review: &native_input::Review,
) -> (std::os::unix::net::UnixStream, Request) {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut stream = loop {
        if let Some(stream) = publication.accept().unwrap() {
            break stream;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    };
    let input: Request = transport::read(&mut stream, Duration::from_secs(1), 4096).unwrap();
    input.validate(review).unwrap();
    (stream, input)
}

#[test]
fn success_replies_bind_immutable_images_ids_readiness_membership_and_requested_action() {
    let fixture = Fixture::new();
    let receipt = admitted(fixture.receipt());
    for field in ["image", "id", "readiness", "membership", "namespace"] {
        let reply = status(changed(receipt.clone(), field));
        assert!(
            reply
                .validate(&receipt, Action::Status, None, None, None)
                .is_err(),
            "{field}"
        );
        let actual = removed(changed(receipt.clone(), field));
        let reply = Reply {
            version: 2,
            kind: ReplyKind::NativeGraphControlReply,
            run: RUN.into(),
            review: receipt.review.review_id().into(),
            result: Outcome::Cleaned { receipt: actual },
        };
        assert!(
            reply
                .validate(&receipt, Action::Cleanup, None, None, None)
                .is_err(),
            "{field}"
        );
    }
    assert!(
        status(receipt.clone())
            .validate(&receipt, Action::Cleanup, None, None, None)
            .is_err()
    );
    let reply = Reply {
        version: 2,
        kind: ReplyKind::NativeGraphControlReply,
        run: RUN.into(),
        review: receipt.review.review_id().into(),
        result: Outcome::Cleaned {
            receipt: removed(receipt.clone()),
        },
    };
    reply
        .validate(&receipt, Action::Cleanup, None, None, None)
        .unwrap();
    assert!(
        reply
            .validate(&receipt, Action::Status, None, None, None)
            .is_err()
    );
}

#[test]
fn native_failure_observations_close_nested_fields_in_status_and_cleanup() {
    let fixture = Fixture::new();
    let receipt = admitted(fixture.receipt());
    let cleaned = Reply {
        version: 2,
        kind: ReplyKind::NativeGraphControlReply,
        run: RUN.into(),
        review: receipt.review.review_id().into(),
        result: Outcome::Cleaned {
            receipt: removed(receipt.clone()),
        },
    };
    for (reply, pointer, action) in [
        (
            status(receipt.clone()),
            "/result/snapshot/receipt",
            Action::Status,
        ),
        (cleaned, "/result/receipt", Action::Cleanup),
    ] {
        let mut encoded = serde_json::to_value(reply).unwrap();
        encoded.pointer_mut(pointer).unwrap()["failure"] = json!({
            "service":"web","observation":{"state":"exited","code":1}
        });
        serde_json::from_value::<Reply>(encoded.clone())
            .unwrap()
            .validate(&receipt, action, None, None, None)
            .unwrap();
        encoded.pointer_mut(pointer).unwrap()["failure"]["observation"]["values"] =
            json!("private-canary");
        assert!(serde_json::from_value::<Reply>(encoded).is_err());
    }
}

#[test]
fn authenticated_cleanup_reply_after_retirement_requires_exact_removed_journal_and_paths() {
    for case in [
        "valid",
        "foreign_reply",
        "foreign_journal",
        "not_removed",
        "replaced_socket",
        "replaced_lock",
        "replaced_parent",
    ] {
        let fixture = Fixture::new();
        let receipt = admitted(fixture.receipt());
        let mut publication =
            owner::Publication::bind(&fixture.candidate, &receipt.review).unwrap();
        let root = journal::reserve(&fixture.candidate, &receipt).unwrap();
        std::thread::scope(|scope| {
            let caller = scope.spawn(|| {
                request(
                    &fixture.candidate,
                    RequestOptions {
                        run: RUN,
                        action: Action::Cleanup,
                    },
                )
            });
            let mut stream = accepted(&publication, &receipt.review);
            let clean = removed(receipt.clone());
            let durable = match case {
                "foreign_journal" => changed(clean.clone(), "image"),
                "not_removed" => receipt.clone(),
                _ => clean.clone(),
            };
            journal::save(&root, &durable).unwrap();
            publication.finish().unwrap();
            match case {
                "replaced_socket" => {
                    let _socket =
                        UnixListener::bind(fixture.owner_root().join("control.sock")).unwrap();
                    fs::set_permissions(
                        fixture.owner_root().join("control.sock"),
                        fs::Permissions::from_mode(0o600),
                    )
                    .unwrap();
                }
                "replaced_lock" => {
                    fs::rename(
                        fixture.owner_root().join("operation.lock"),
                        fixture.owner_root().join("old.lock"),
                    )
                    .unwrap();
                    let _lock = state::Lock::acquire(&fixture.owner_root()).unwrap();
                }
                "replaced_parent" => {
                    fs::rename(fixture.owner_root(), fixture.root.join("saved-owner")).unwrap();
                    state::private_directory(&fixture.owner_root()).unwrap();
                    let _lock = state::Lock::acquire(&fixture.owner_root()).unwrap();
                }
                _ => {}
            }
            let reply = Reply {
                version: 2,
                kind: ReplyKind::NativeGraphControlReply,
                run: RUN.into(),
                review: receipt.review.review_id().into(),
                result: Outcome::Cleaned {
                    receipt: if case == "foreign_reply" {
                        changed(clean, "image")
                    } else {
                        clean
                    },
                },
            };
            transport::write(&mut stream, &reply, Duration::from_secs(1)).unwrap();
            let result = caller.join().unwrap();
            assert_eq!(result.is_ok(), case == "valid", "{case}");
        });
    }
}

#[test]
fn stopped_failure_detail_refuses_changed_current_admission_after_request_capture() {
    for field in ["image", "id", "readiness", "membership", "namespace"] {
        let fixture = Fixture::new();
        let receipt = admitted(fixture.receipt());
        let mut publication =
            owner::Publication::bind(&fixture.candidate, &receipt.review).unwrap();
        let root = journal::reserve(&fixture.candidate, &receipt).unwrap();
        std::thread::scope(|scope| {
            let caller = scope.spawn(|| {
                request(
                    &fixture.candidate,
                    RequestOptions {
                        run: RUN,
                        action: Action::Cleanup,
                    },
                )
            });
            let mut stream = accepted(&publication, &receipt.review);
            journal::save(&root, &changed(receipt.clone(), field)).unwrap();
            let reply = Reply {
                version: 2,
                kind: ReplyKind::NativeGraphControlReply,
                run: RUN.into(),
                review: receipt.review.review_id().into(),
                result: Outcome::Refused {
                    code: "engine_protocol".into(),
                    stop_failures: Some(crate::error::StopFailuresDiagnostic {
                        version: 1,
                        failures: vec![crate::error::StopFailureDiagnostic {
                            service: "web".into(),
                            stage: crate::error::StopFailureStage::Timeout,
                        }],
                    }),
                },
            };
            reply
                .validate(&receipt, Action::Cleanup, None, None, None)
                .unwrap();
            transport::write(&mut stream, &reply, Duration::from_secs(1)).unwrap();
            let error = caller.join().unwrap().unwrap_err();
            assert!(error.stop_failures.is_none(), "{field}");
        });
        publication.finish().unwrap();
    }
}

#[test]
fn finite_logs_wire_authenticates_the_live_native_owner_and_exact_member() {
    let fixture = Fixture::new();
    let mut receipt = fixture.receipt();
    receipt.phase = Phase::ReadyObserved;
    for (index, resource) in receipt.resources.values_mut().enumerate() {
        resource.id = Some(format!("{:064x}", index + 1));
        resource.phase = if resource.kind == Kind::Container {
            "started"
        } else {
            "created"
        }
        .into();
    }
    let mut publication = owner::Publication::bind(&fixture.candidate, &receipt.review).unwrap();
    journal::reserve(&fixture.candidate, &receipt).unwrap();
    std::thread::scope(|scope| {
        let caller = scope.spawn(|| logs(&fixture.candidate, RUN, "web", 17).unwrap());
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut stream = loop {
            if let Some(stream) = publication.accept().unwrap() {
                break stream;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "logs caller did not connect"
            );
            std::thread::sleep(Duration::from_millis(1));
        };
        let input: Request = transport::read(&mut stream, Duration::from_secs(2), 4096).unwrap();
        input.validate(&receipt.review).unwrap();
        if input.version == ACCEPTING_VERSION {
            transport::send_marker(&stream, ACCEPTED, Duration::from_secs(1)).unwrap();
        }
        assert!(input.action == Action::Logs);
        assert_eq!(input.logs.as_ref().unwrap().service, "web");
        assert_eq!(input.logs.as_ref().unwrap().tail, 17);
        let reply = Reply {
            version: 2,
            kind: ReplyKind::NativeGraphControlReply,
            run: RUN.into(),
            review: receipt.review.review_id().into(),
            result: Outcome::Logs {
                logs: runtime::ServiceLogs {
                    receipt: receipt.clone(),
                    service: "web".into(),
                    container: receipt.resources["container:web"].id.clone().unwrap(),
                    stdout: "line\n".into(),
                    stderr: String::new(),
                    truncated: false,
                },
            },
        };
        reply
            .validate(&receipt, Action::Logs, input.logs.as_ref(), None, None)
            .unwrap();
        assert!(
            reply
                .validate(&receipt, Action::Status, None, None, None)
                .is_err()
        );
        // The engine's per-stream tail of one 20,000-byte line is a valid reply;
        // one more retained byte on a stream is refused.
        let mut long = Vec::from([1, 0, 0, 0]);
        long.extend(20_001_u32.to_be_bytes());
        long.extend([b'x'; 20_000]);
        long.push(b'\n');
        let (stdout, stderr, truncated) = crate::provider::engine::stream_tail(&long).unwrap();
        let tail_reply = |stdout: String| Reply {
            version: 2,
            kind: ReplyKind::NativeGraphControlReply,
            run: RUN.into(),
            review: receipt.review.review_id().into(),
            result: Outcome::Logs {
                logs: runtime::ServiceLogs {
                    receipt: receipt.clone(),
                    service: "web".into(),
                    container: receipt.resources["container:web"].id.clone().unwrap(),
                    stdout,
                    stderr: stderr.clone(),
                    truncated,
                },
            },
        };
        assert!(truncated);
        tail_reply(stdout.clone())
            .validate(&receipt, Action::Logs, input.logs.as_ref(), None, None)
            .unwrap();
        assert!(
            tail_reply(format!("x{stdout}"))
                .validate(&receipt, Action::Logs, input.logs.as_ref(), None, None)
                .is_err()
        );
        transport::write(&mut stream, &reply, Duration::from_secs(2)).unwrap();
        assert_eq!(caller.join().unwrap()["result"]["logs"]["stdout"], "line\n");
    });
    publication.finish().unwrap();
    assert!(logs(&fixture.candidate, RUN, "web", 17).is_err());
}
#[test]
fn initial_console_size_is_required_only_for_interactive_owner_requests() {
    let fixture = Fixture::new();
    let receipt = fixture.receipt();
    let wire = json!({
        "version": 2, "kind": "native-graph-control", "run": RUN,
        "review": receipt.review.review_id(), "action": "interactive-exec",
        "session": "12345678-abcd-abcd-abcd-123456789abc",
        "exec": {"service":"web", "argv":["stty", "size"], "workdir":null},
        "console_size": [43, 91]
    });
    let input: Request = serde_json::from_value(wire.clone()).unwrap();
    input.validate(&receipt.review).unwrap();
    assert_eq!(input.console_size, Some([43, 91]));
    assert_eq!(
        serde_json::to_value(input).unwrap()["console_size"],
        json!([43, 91])
    );
    for size in [
        json!(null),
        json!([0, 91]),
        json!([43, 0]),
        json!([43]),
        json!([43, 91, 1]),
        json!([-1, 91]),
        json!([65536, 91]),
    ] {
        let mut invalid = wire.clone();
        invalid["console_size"] = size;
        if let Ok(input) = serde_json::from_value::<Request>(invalid) {
            assert!(input.validate(&receipt.review).is_err());
        }
    }
    let mut finite = wire;
    finite["action"] = json!("exec");
    assert!(
        serde_json::from_value::<Request>(finite.clone())
            .unwrap()
            .validate(&receipt.review)
            .is_err()
    );
    finite.as_object_mut().unwrap().remove("console_size");
    finite.as_object_mut().unwrap().remove("session");
    serde_json::from_value::<Request>(finite)
        .unwrap()
        .validate(&receipt.review)
        .unwrap();
}

#[test]
fn interactive_handoff_failures_keep_only_the_attempted_session() {
    use crate::provider::{
        graph::interactive_exec::Options, interactive_handoff, interactive_terminal::Leash,
    };
    use std::os::unix::net::UnixStream;

    const SESSION: &str = "12345678-abcd-abcd-abcd-123456789abc";
    for case in [
        "disconnect-before-descriptor",
        "disconnect-after-descriptor",
        "malformed-reply",
        "wrong-binding",
        "wrong-session",
        "retained-refusal",
        "refusal-with-descriptor",
        "pre-intent-refusal",
    ] {
        let fixture = Fixture::new();
        let receipt = fixture.receipt();
        let mut publication =
            owner::Publication::bind(&fixture.candidate, &receipt.review).unwrap();
        journal::reserve(&fixture.candidate, &receipt).unwrap();
        let (input, mut frontend) = UnixStream::pair().unwrap();
        frontend.write_all(&[0; 4]).unwrap();
        let (leash, _) = Leash::receive(input.into()).unwrap();
        let argv = vec!["tool".into()];
        let options = Options {
            session: SESSION,
            run: RUN,
            service: "web",
            owner: &receipt.owner,
            plan: receipt.review.review_id(),
            namespace: receipt.review.scope().namespace,
            native: true,
            argv: &argv,
            workdir: None,
            expected_container: None,
            expected_generation: None,
        };
        let invalid = Options {
            argv: &[],
            ..options
        };
        assert!(
            interactive(&fixture.candidate, &invalid, [43, 91], &leash, false)
                .err()
                .unwrap()
                .session()
                .is_none()
        );
        assert!(publication.accept().unwrap().is_none());
        std::thread::scope(|scope| {
            let caller =
                scope.spawn(|| interactive(&fixture.candidate, &options, [43, 91], &leash, false));
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut stream = loop {
                if let Some(stream) = publication.accept().unwrap() {
                    break stream;
                }
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            };
            let request: Request =
                transport::read(&mut stream, Duration::from_secs(1), LIMIT).unwrap();
            request.validate(&receipt.review).unwrap();
            if request.version == ACCEPTING_VERSION {
                transport::send_marker(&stream, ACCEPTED, Duration::from_secs(1)).unwrap();
            }
            assert_eq!(request.session.as_deref(), Some(SESSION));
            if case != "disconnect-before-descriptor" {
                let (attached, _engine) = UnixStream::pair().unwrap();
                let descriptor = matches!(
                    case,
                    "disconnect-after-descriptor" | "refusal-with-descriptor"
                )
                .then_some(attached);
                interactive_handoff::send(&stream, descriptor, deadline).unwrap();
                if case == "malformed-reply" {
                    // The client can reject this frame and close before the
                    // sender half-closes. Assert the frame write and let drop
                    // end the stream below.
                    let body = br#"{"unexpected":true}"#;
                    let mut frame = (body.len() as u32).to_be_bytes().to_vec();
                    frame.extend_from_slice(body);
                    stream.write_all(&frame).unwrap();
                } else if case != "disconnect-after-descriptor" {
                    let result = match case {
                        "wrong-session" => Outcome::InteractiveRefused {
                            session: "87654321-abcd-abcd-abcd-123456789abc".into(),
                        },
                        "retained-refusal" => Outcome::InteractiveRefused {
                            session: SESSION.into(),
                        },
                        _ => Outcome::Refused {
                            code: "native_graph_foreground".into(),
                            stop_failures: None,
                        },
                    };
                    let reply = Reply {
                        version: 2,
                        kind: ReplyKind::NativeGraphControlReply,
                        run: if case == "wrong-binding" {
                            "a".repeat(32)
                        } else {
                            RUN.into()
                        },
                        review: receipt.review.review_id().into(),
                        result,
                    };
                    transport::write(&mut stream, &reply, Duration::from_secs(1)).unwrap();
                }
            }
            drop(stream);
            let error = caller.join().unwrap().err().unwrap();
            if case == "malformed-reply" {
                assert_eq!(error.code, "graph_owner_recovery");
            }
            assert_eq!(
                error.session(),
                if case == "pre-intent-refusal" {
                    None
                } else {
                    Some(SESSION)
                },
                "{case}"
            );
            // A failure never retries the authenticated request.
            assert!(publication.accept().unwrap().is_none());
        });
        publication.finish().unwrap();
    }
}

#[test]
fn finite_exec_wire_authenticates_owner_member_and_binary_nonzero_completion() {
    let fixture = Fixture::new();
    let mut receipt = fixture.receipt();
    receipt.phase = Phase::ReadyObserved;
    for (index, resource) in receipt.resources.values_mut().enumerate() {
        resource.id = Some(format!("{:064x}", index + 1));
        resource.phase = if resource.kind == Kind::Container {
            "started"
        } else {
            "created"
        }
        .into();
    }
    let mut publication = owner::Publication::bind(&fixture.candidate, &receipt.review).unwrap();
    journal::reserve(&fixture.candidate, &receipt).unwrap();
    std::thread::scope(|scope| {
        let caller = scope.spawn(|| {
            exec(
                &fixture.candidate,
                RUN,
                "web",
                &["tool".into(), "$literal; space".into(), "".into()],
                Some("/app"),
                None,
            )
            .unwrap()
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut stream = loop {
            if let Some(stream) = publication.accept().unwrap() {
                break stream;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "exec caller did not connect"
            );
            std::thread::sleep(Duration::from_millis(1));
        };
        let input: Request = transport::read(&mut stream, Duration::from_secs(2), 4096).unwrap();
        input.validate(&receipt.review).unwrap();
        if input.version == ACCEPTING_VERSION {
            transport::send_marker(&stream, ACCEPTED, Duration::from_secs(1)).unwrap();
        }
        assert!(input.action == Action::Exec);
        assert!(input.logs.is_none());
        let selected = input.exec.as_ref().unwrap();
        assert_eq!(selected.service, "web");
        assert_eq!(selected.argv, ["tool", "$literal; space", ""]);
        assert_eq!(selected.workdir.as_deref(), Some("/app"));
        let reply = Reply {
            version: 2,
            kind: ReplyKind::NativeGraphControlReply,
            run: RUN.into(),
            review: receipt.review.review_id().into(),
            result: Outcome::Exec {
                exec: runtime::ServiceExec {
                    receipt: receipt.clone(),
                    service: "web".into(),
                    container: receipt.resources["container:web"].id.clone().unwrap(),
                    exit_code: 17,
                    stdout_base64: "AP9B".into(),
                    stderr_base64: "ZXJyCg==".into(),
                    truncated: false,
                    stdout_dropped: 0,
                    stderr_dropped: 0,
                },
            },
        };
        reply
            .validate(&receipt, Action::Exec, None, Some(selected), None)
            .unwrap();
        assert!(
            reply
                .validate(&receipt, Action::Status, None, None, None)
                .is_err()
        );
        let mut foreign = selected.clone();
        foreign.service = "other".into();
        assert!(
            reply
                .validate(&receipt, Action::Exec, None, Some(&foreign), None)
                .is_err()
        );
        transport::write(&mut stream, &reply, Duration::from_secs(2)).unwrap();
        let value = caller.join().unwrap();
        assert_eq!(value["result"]["exec"]["exit_code"], 17);
        assert_eq!(value["result"]["exec"]["stdout_base64"], "AP9B");
    });
    publication.finish().unwrap();
    assert!(exec(&fixture.candidate, RUN, "web", &["true".into()], None, None).is_err());
}

#[test]
fn finite_one_off_wire_authenticates_owner_member_fresh_container_and_binary_nonzero_completion() {
    let fixture = Fixture::new();
    let mut receipt = fixture.receipt();
    receipt.phase = Phase::ReadyObserved;
    for (index, resource) in receipt.resources.values_mut().enumerate() {
        resource.id = Some(format!("{:064x}", index + 1));
        resource.phase = if resource.kind == Kind::Container {
            "started"
        } else {
            "created"
        }
        .into();
    }
    let mut publication = owner::Publication::bind(&fixture.candidate, &receipt.review).unwrap();
    journal::reserve(&fixture.candidate, &receipt).unwrap();
    std::thread::scope(|scope| {
        let caller = scope.spawn(|| {
            one_off(
                &fixture.candidate,
                RUN,
                "web",
                &["tool".into(), "$literal; space".into(), "".into()],
                Some("/app"),
                None,
            )
            .unwrap()
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut stream = loop {
            if let Some(stream) = publication.accept().unwrap() {
                break stream;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "one-off caller did not connect"
            );
            std::thread::sleep(Duration::from_millis(1));
        };
        let input: Request = transport::read(&mut stream, Duration::from_secs(2), 4096).unwrap();
        input.validate(&receipt.review).unwrap();
        if input.version == ACCEPTING_VERSION {
            transport::send_marker(&stream, ACCEPTED, Duration::from_secs(1)).unwrap();
        }
        assert!(input.action == Action::Run);
        assert!(input.logs.is_none());
        assert!(input.exec.is_none());
        let selected = input.one_off.as_ref().unwrap();
        assert_eq!(selected.service, "web");
        assert_eq!(selected.argv, ["tool", "$literal; space", ""]);
        assert_eq!(selected.workdir.as_deref(), Some("/app"));
        let member = receipt.resources["container:web"].id.clone().unwrap();
        let completed = |container: String, name: String| runtime::ServiceRun {
            receipt: receipt.clone(),
            service: "web".into(),
            member: member.clone(),
            container,
            name,
            exit_code: 17,
            stdout_base64: "AP9B".into(),
            stderr_base64: "ZXJyCg==".into(),
            truncated: false,
            stdout_dropped: 0,
            stderr_dropped: 0,
        };
        let name = format!("hkn-{RUN}-oneoff-{}", "a".repeat(32));
        let reply = |one_off: runtime::ServiceRun| Reply {
            version: 2,
            kind: ReplyKind::NativeGraphControlReply,
            run: RUN.into(),
            review: receipt.review.review_id().into(),
            result: Outcome::OneOff { one_off },
        };
        // The one-off is never the canonical member and never carries a member name.
        assert!(
            reply(completed(member.clone(), name.clone()))
                .validate(&receipt, Action::Run, None, None, Some(selected))
                .is_err()
        );
        assert!(
            reply(completed(
                "f".repeat(64),
                receipt.resources["container:web"].name.clone()
            ))
            .validate(&receipt, Action::Run, None, None, Some(selected))
            .is_err()
        );
        let reply = reply(completed("f".repeat(64), name.clone()));
        reply
            .validate(&receipt, Action::Run, None, None, Some(selected))
            .unwrap();
        assert!(
            reply
                .validate(&receipt, Action::Exec, None, None, None)
                .is_err()
        );
        let mut foreign = selected.clone();
        foreign.service = "other".into();
        assert!(
            reply
                .validate(&receipt, Action::Run, None, None, Some(&foreign))
                .is_err()
        );
        transport::write(&mut stream, &reply, Duration::from_secs(2)).unwrap();
        let value = caller.join().unwrap();
        assert_eq!(value["result"]["outcome"], "one-off");
        assert_eq!(value["result"]["one_off"]["exit_code"], 17);
        assert_eq!(value["result"]["one_off"]["stdout_base64"], "AP9B");
        assert_eq!(value["result"]["one_off"]["container"], "f".repeat(64));
        assert_eq!(value["result"]["one_off"]["name"], name);
    });
    publication.finish().unwrap();
    assert!(one_off(&fixture.candidate, RUN, "web", &["true".into()], None, None).is_err());
}

#[test]
fn finite_one_off_request_closes_argv_workdir_and_action_without_reusing_exec_authority() {
    let fixture = Fixture::new();
    let receipt = fixture.receipt();
    let valid = json!({"version":2,"kind":"native-graph-control","run":RUN,"review":receipt.review.review_id(),"action":"run","one_off":{"service":"web","argv":["tool","$literal; value",""],"workdir":"/app"}});
    serde_json::from_value::<Request>(valid.clone())
        .unwrap()
        .validate(&receipt.review)
        .unwrap();
    for (pointer, value) in [
        ("/action", json!("exec")),
        ("/action", json!("status")),
        ("/one_off/argv", json!([])),
        ("/one_off/argv", json!([""])),
        ("/one_off/service", json!("../web")),
        ("/one_off/workdir", json!("relative")),
    ] {
        let mut bad = valid.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        assert!(
            serde_json::from_value::<Request>(bad)
                .unwrap()
                .validate(&receipt.review)
                .is_err(),
            "{pointer}"
        );
    }
    for field in ["stdin", "tty", "environment", "image", "mounts"] {
        let mut bad = valid.clone();
        bad["one_off"][field] = json!(true);
        assert!(serde_json::from_value::<Request>(bad).is_err(), "{field}");
    }
    let mut bad = valid;
    bad["exec"] = json!({"service":"web","argv":["true"],"workdir":null});
    assert!(
        serde_json::from_value::<Request>(bad)
            .unwrap()
            .validate(&receipt.review)
            .is_err()
    );
    assert!(
        request(
            &fixture.candidate,
            RequestOptions {
                run: RUN,
                action: Action::Run
            }
        )
        .is_err()
    );
}

#[test]
fn live_read_input_pin_refuses_authored_and_local_replacement_without_new_preparation() {
    let fixture = Fixture::new();
    let prepared = fixture.prepared();
    let pin = prepared.read_pin();
    pin.verify(&fixture.candidate).unwrap();
    let path = fixture.project.join(".hack/hack.project.json");
    let original = fs::read(&path).unwrap();
    fs::write(&path, b"changed").unwrap();
    assert!(pin.verify(&fixture.candidate).is_err());
    // HACK-2927: the authored file is pinned by its bytes, so restoring the
    // original bytes (a new write, new times) is the same selection again.
    fs::write(&path, original).unwrap();
    pin.verify(&fixture.candidate).unwrap();
    let fixture = Fixture::new();
    let pin = fixture.prepared().read_pin();
    fs::write(fixture.project.join(".hack/hack.local.json"), b"{}").unwrap();
    assert!(pin.verify(&fixture.candidate).is_err());
}

#[test]
fn finite_logs_request_closes_service_tail_and_action_payload() {
    let fixture = Fixture::new();
    let receipt = fixture.receipt();
    let valid = json!({"version":2,"kind":"native-graph-control","run":RUN,"review":receipt.review.review_id(),"action":"logs","logs":{"service":"web","tail":17}});
    serde_json::from_value::<Request>(valid.clone())
        .unwrap()
        .validate(&receipt.review)
        .unwrap();
    for (pointer, value) in [
        ("/action", json!("status")),
        ("/logs/service", json!("../web")),
        ("/logs/tail", json!(0)),
        ("/logs/tail", json!(1001)),
        ("/logs", Value::Null),
    ] {
        let mut bad = valid.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        let request = serde_json::from_value::<Request>(bad).unwrap();
        assert!(request.validate(&receipt.review).is_err());
    }
    for value in [json!(false), json!("17"), json!(17.5)] {
        let mut bad = valid.clone();
        bad["logs"]["tail"] = value;
        assert!(serde_json::from_value::<Request>(bad).is_err());
    }
    let mut bad = valid;
    bad["logs"]["follow"] = json!(false);
    assert!(serde_json::from_value::<Request>(bad).is_err());
}

#[test]
fn finite_exec_request_closes_argv_workdir_and_action_without_reusing_logs_authority() {
    let fixture = Fixture::new();
    let receipt = fixture.receipt();
    let valid = json!({"version":2,"kind":"native-graph-control","run":RUN,"review":receipt.review.review_id(),"action":"exec","exec":{"service":"web","argv":["tool","$literal; value",""],"workdir":"/app"}});
    serde_json::from_value::<Request>(valid.clone())
        .unwrap()
        .validate(&receipt.review)
        .unwrap();
    for (pointer, value) in [
        ("/action", json!("status")),
        ("/exec/argv", json!([])),
        ("/exec/argv", json!([""])),
        ("/exec/service", json!("../web")),
        ("/exec/workdir", json!("relative")),
    ] {
        let mut bad = valid.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        assert!(
            serde_json::from_value::<Request>(bad)
                .unwrap()
                .validate(&receipt.review)
                .is_err()
        );
    }
    for field in ["stdin", "tty", "environment"] {
        let mut bad = valid.clone();
        bad["exec"][field] = json!(true);
        assert!(serde_json::from_value::<Request>(bad).is_err());
    }
    let mut bad = valid;
    bad["logs"] = json!({"service":"web","tail":1});
    assert!(
        serde_json::from_value::<Request>(bad)
            .unwrap()
            .validate(&receipt.review)
            .is_err()
    );
}

#[test]
fn presentation_observation_never_satisfies_readiness_status() {
    let fixture = Fixture::new();
    let receipt = fixture.receipt();
    let verified = status(receipt.clone());
    assert!(
        verified
            .validate(&receipt, Action::Observe, None, None, None)
            .is_err()
    );
    let mut encoded = serde_json::to_value(verified).unwrap();
    encoded["result"]["outcome"] = json!("observed");
    let observed: Reply = serde_json::from_value(encoded).unwrap();
    observed
        .validate(&receipt, Action::Observe, None, None, None)
        .unwrap();
    assert!(
        observed
            .validate(&receipt, Action::Status, None, None, None)
            .is_err()
    );
}

/// HACK-2742 review (L4): the interactive requester forwards the owner's
/// pre-effect wait codes as their own code, because the interactive report
/// carries only one code; every other owner refusal is wrapped as before.
#[test]
fn the_interactive_requester_forwards_only_the_owners_pre_effect_codes() {
    for code in [
        "graph_authored_exec_lease_busy",
        "graph_authored_run_lease_busy",
        "graph_authored_command_not_started",
    ] {
        let forwarded = interactive_owner_refusal(code.to_owned());
        assert_eq!(forwarded.code, code);
        assert!(forwarded.cause_code.is_none());
        assert!(forwarded.session().is_none());
    }
    for code in [
        "provider_busy",
        "engine_protocol",
        "native_graph_foreground",
    ] {
        let wrapped = interactive_owner_refusal(code.to_owned());
        assert_eq!(wrapped.code, "native_graph_foreground");
        assert_eq!(wrapped.cause_code.as_deref(), Some(code));
    }
}

/// HACK-2742 review (VM row 4): the owner exited while the requester waited for
/// the lease (its own `hack down`), so its pin is gone. Every requester failure
/// before the request is written answers the not-started code: for finite exec
/// and run as the cause of this module's refusal, for interactive exec as the
/// report code with no session. Nothing was sent. Status and logs keep theirs.
#[test]
fn a_requester_whose_owner_is_gone_before_the_write_answers_not_started() {
    use crate::provider::{graph::interactive_exec::Options, interactive_terminal::Leash};
    use std::os::unix::net::UnixStream;

    let fixture = Fixture::new();
    let receipt = fixture.receipt();
    // No publication: the owner's pin does not exist.
    for result in [
        exec(&fixture.candidate, RUN, "web", &["true".into()], None, None),
        one_off(&fixture.candidate, RUN, "web", &["true".into()], None, None),
    ] {
        let error = result.err().unwrap();
        assert_eq!(error.code, "native_graph_foreground", "{}", error.message);
        assert_eq!(
            error.cause_code.as_deref(),
            Some("graph_authored_command_not_started")
        );
    }
    let status = request(
        &fixture.candidate,
        RequestOptions {
            run: RUN,
            action: Action::Status,
        },
    )
    .err()
    .unwrap();
    assert!(status.cause_code.is_none(), "{}", status.code);

    let (input, mut frontend) = UnixStream::pair().unwrap();
    frontend.write_all(&[0; 4]).unwrap();
    let (leash, _) = Leash::receive(input.into()).unwrap();
    let argv = vec!["tool".into()];
    let options = Options {
        session: "12345678-abcd-abcd-abcd-123456789abc",
        run: RUN,
        service: "web",
        owner: &receipt.owner,
        plan: receipt.review.review_id(),
        namespace: receipt.review.scope().namespace,
        native: true,
        argv: &argv,
        workdir: None,
        expected_container: None,
        expected_generation: None,
    };
    let error = interactive(&fixture.candidate, &options, [43, 91], &leash, false)
        .err()
        .unwrap();
    assert_eq!(error.code, "graph_authored_command_not_started");
    assert!(error.session().is_none());
}

/// Wait until the owner's listener holds a connection it has not accepted.
fn pending_connection(publication: &owner::Publication) {
    use std::os::fd::AsRawFd;
    let mut descriptor = libc::pollfd {
        fd: publication.descriptor().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid pollfd for the listener the publication owns.
    let ready = unsafe { libc::poll(&mut descriptor, 1, 5000) };
    assert_eq!(ready, 1, "the requester never connected");
}

/// The owner's normal end: its run saved as removed, then its publication
/// retired and its listener closed, with any backlog connection unaccepted.
fn end_through_cleanup(publication: owner::Publication, root: &std::path::Path, receipt: &Receipt) {
    let mut publication = publication;
    journal::save(root, &removed(receipt.clone())).unwrap();
    publication.finish().unwrap();
    drop(publication);
}

/// HACK-2742 review, VM row 4 reproduced: the requester connected while the
/// owner was busy in its own `hack down` cleanup and wrote its request into the
/// listen backlog; the owner then saved its run removed, retired and closed the
/// listener without accepting it. Nothing was processed, so finite exec and run
/// answer not-started instead of an unconfirmed completion.
#[test]
fn a_command_left_in_the_backlog_of_an_owner_that_ended_through_cleanup_is_not_started() {
    for action in [Action::Exec, Action::Run] {
        let fixture = Fixture::new();
        let receipt = admitted(fixture.receipt());
        let publication = owner::Publication::bind(&fixture.candidate, &receipt.review).unwrap();
        let root = journal::reserve(&fixture.candidate, &receipt).unwrap();
        std::thread::scope(|scope| {
            let caller = scope.spawn(|| match action {
                Action::Exec => exec(&fixture.candidate, RUN, "web", &["true".into()], None, None),
                _ => one_off(&fixture.candidate, RUN, "web", &["true".into()], None, None),
            });
            pending_connection(&publication);
            end_through_cleanup(publication, &root, &receipt);
            let error = caller.join().unwrap().err().unwrap();
            assert_eq!(error.code, "native_graph_foreground", "{}", error.message);
            assert_eq!(
                error.cause_code.as_deref(),
                Some("graph_authored_command_not_started")
            );
        });
    }
}

/// HACK-2742 review: a stale pin whose socket is gone refuses the connect before
/// anything is sent, so it answers not-started too.
#[test]
fn a_stale_pin_with_a_dead_socket_is_not_started() {
    let fixture = Fixture::new();
    let receipt = admitted(fixture.receipt());
    let _publication = owner::Publication::bind(&fixture.candidate, &receipt.review).unwrap();
    fs::remove_file(fixture.owner_root().join("control.sock")).unwrap();
    let error = exec(&fixture.candidate, RUN, "web", &["true".into()], None, None)
        .err()
        .unwrap();
    assert_eq!(
        error.cause_code.as_deref(),
        Some("graph_authored_command_not_started")
    );
}

/// HACK-2742 review, VM row 4b reproduced: the interactive request left in the
/// backlog of an owner that ended through cleanup answers not-started with no
/// session; while that owner is still published, the same unanswered close
/// stays session-correlated (uncertain).
#[test]
fn an_interactive_request_left_in_the_backlog_of_an_ended_owner_is_not_started() {
    use crate::provider::{graph::interactive_exec::Options, interactive_terminal::Leash};
    use std::os::unix::net::UnixStream;
    const SESSION: &str = "12345678-abcd-abcd-abcd-123456789abc";
    for ended in [true, false] {
        let fixture = Fixture::new();
        let receipt = admitted(fixture.receipt());
        let publication = owner::Publication::bind(&fixture.candidate, &receipt.review).unwrap();
        let root = journal::reserve(&fixture.candidate, &receipt).unwrap();
        let (input, mut frontend) = UnixStream::pair().unwrap();
        frontend.write_all(&[0; 4]).unwrap();
        let (leash, _) = Leash::receive(input.into()).unwrap();
        let argv = vec!["tool".into()];
        let options = Options {
            session: SESSION,
            run: RUN,
            service: "web",
            owner: &receipt.owner,
            plan: receipt.review.review_id(),
            namespace: receipt.review.scope().namespace,
            native: true,
            argv: &argv,
            workdir: None,
            expected_container: None,
            expected_generation: None,
        };
        std::thread::scope(|scope| {
            let caller =
                scope.spawn(|| interactive(&fixture.candidate, &options, [43, 91], &leash, false));
            if ended {
                pending_connection(&publication);
                end_through_cleanup(publication, &root, &receipt);
                let error = caller.join().unwrap().err().unwrap();
                assert_eq!(error.code, "graph_authored_command_not_started");
                assert!(error.session().is_none());
            } else {
                let stream = accepted(&publication, &receipt.review);
                drop(stream);
                let error = caller.join().unwrap().err().unwrap();
                assert_eq!(error.session(), Some(SESSION));
                let mut publication = publication;
                publication.finish().unwrap();
            }
        });
    }
}

/// HACK-2742 review (P1): the not-started proof is the owner's own acceptance of
/// this request, not its retirement. An owner that took and read the request but
/// closed without accepting it never started it, even while it stays published.
#[test]
fn a_command_the_owner_took_but_never_accepted_is_not_started() {
    for action in [Action::Exec, Action::Run] {
        let fixture = Fixture::new();
        let receipt = admitted(fixture.receipt());
        let mut publication =
            owner::Publication::bind(&fixture.candidate, &receipt.review).unwrap();
        journal::reserve(&fixture.candidate, &receipt).unwrap();
        std::thread::scope(|scope| {
            let caller = scope.spawn(|| match action {
                Action::Exec => exec(&fixture.candidate, RUN, "web", &["true".into()], None, None),
                _ => one_off(&fixture.candidate, RUN, "web", &["true".into()], None, None),
            });
            let (stream, input) = taken(&publication, &receipt.review);
            assert_eq!(input.version, ACCEPTING_VERSION);
            drop(stream);
            let error = caller.join().unwrap().err().unwrap();
            assert_eq!(error.code, "native_graph_foreground");
            assert_eq!(
                error.cause_code.as_deref(),
                Some("graph_authored_command_not_started")
            );
        });
        publication.finish().unwrap();
    }
}

/// HACK-2742 review (P1): once the owner accepted a command, a missing or partial
/// answer stays unconfirmed, even when the owner then ends through its normal
/// cleanup within moments (the lost-large-reply case Codex found).
#[test]
fn an_accepted_command_without_its_reply_stays_unconfirmed() {
    for case in ["closed-then-cleanup", "partial"] {
        let fixture = Fixture::new();
        let receipt = admitted(fixture.receipt());
        let publication = owner::Publication::bind(&fixture.candidate, &receipt.review).unwrap();
        let root = journal::reserve(&fixture.candidate, &receipt).unwrap();
        std::thread::scope(|scope| {
            let caller =
                scope.spawn(|| exec(&fixture.candidate, RUN, "web", &["true".into()], None, None));
            let mut stream = accepted(&publication, &receipt.review);
            if case == "partial" {
                stream.write_all(&[0, 0, 0]).unwrap();
            }
            drop(stream);
            if case == "closed-then-cleanup" {
                end_through_cleanup(publication, &root, &receipt);
                let error = caller.join().unwrap().err().unwrap();
                assert!(error.cause_code.is_none(), "{case}: {}", error.code);
            } else {
                let error = caller.join().unwrap().err().unwrap();
                assert!(error.cause_code.is_none(), "{case}: {}", error.code);
                let mut publication = publication;
                publication.finish().unwrap();
            }
        });
    }
}

/// HACK-2742 review: a backlog request was never accepted, so it is not started
/// however the publication was then retired, including a dead-owner recovery
/// that archives the publication files instead of deleting them.
#[test]
fn a_backlog_request_is_not_started_whatever_retired_the_publication() {
    for archive in [
        "control-feedface.retired.sock",
        "owner-feedface.retired.json",
    ] {
        let fixture = Fixture::new();
        let receipt = admitted(fixture.receipt());
        let publication = owner::Publication::bind(&fixture.candidate, &receipt.review).unwrap();
        let root = journal::reserve(&fixture.candidate, &receipt).unwrap();
        fs::write(fixture.owner_root().join(archive), b"").unwrap();
        std::thread::scope(|scope| {
            let caller =
                scope.spawn(|| exec(&fixture.candidate, RUN, "web", &["true".into()], None, None));
            pending_connection(&publication);
            end_through_cleanup(publication, &root, &receipt);
            let error = caller.join().unwrap().err().unwrap();
            assert_eq!(error.code, "native_graph_foreground", "{archive}");
            assert_eq!(
                error.cause_code.as_deref(),
                Some("graph_authored_command_not_started"),
                "{archive}"
            );
        });
    }
}

/// HACK-2742 review: the interactive request the owner accepted and then left
/// unanswered stays session-correlated (uncertain); the one it took without
/// accepting is not started, with no session, while the owner is still published.
/// A close of this side's own stream by the leash watcher, once the frontend is
/// gone, is never read as the owner's close.
#[test]
fn an_interactive_request_is_not_started_only_without_the_owners_acceptance() {
    use crate::provider::{graph::interactive_exec::Options, interactive_terminal::Leash};
    use std::os::unix::net::UnixStream;
    const SESSION: &str = "12345678-abcd-abcd-abcd-123456789abc";
    for case in ["accepted", "not-accepted", "frontend-gone"] {
        let fixture = Fixture::new();
        let receipt = admitted(fixture.receipt());
        let mut publication =
            owner::Publication::bind(&fixture.candidate, &receipt.review).unwrap();
        journal::reserve(&fixture.candidate, &receipt).unwrap();
        let (input, mut frontend) = UnixStream::pair().unwrap();
        frontend.write_all(&[0; 4]).unwrap();
        let (leash, _) = Leash::receive(input.into()).unwrap();
        let argv = vec!["tool".into()];
        let options = Options {
            session: SESSION,
            run: RUN,
            service: "web",
            owner: &receipt.owner,
            plan: receipt.review.review_id(),
            namespace: receipt.review.scope().namespace,
            native: true,
            argv: &argv,
            workdir: None,
            expected_container: None,
            expected_generation: None,
        };
        std::thread::scope(|scope| {
            let caller =
                scope.spawn(|| interactive(&fixture.candidate, &options, [43, 91], &leash, false));
            let error = match case {
                "accepted" => {
                    drop(accepted(&publication, &receipt.review));
                    caller.join().unwrap().err().unwrap()
                }
                "not-accepted" => {
                    drop(taken(&publication, &receipt.review));
                    caller.join().unwrap().err().unwrap()
                }
                _ => {
                    // The owner holds the request unanswered while the frontend
                    // goes away; the watcher then shuts this side down.
                    let (stream, _) = taken(&publication, &receipt.review);
                    drop(frontend);
                    let error = caller.join().unwrap().err().unwrap();
                    drop(stream);
                    error
                }
            };
            if case == "not-accepted" {
                assert_eq!(error.code, "graph_authored_command_not_started");
                assert!(error.session().is_none());
            } else {
                assert_ne!(error.code, "graph_authored_command_not_started", "{case}");
                assert_eq!(error.session(), Some(SESSION), "{case}");
            }
        });
        publication.finish().unwrap();
    }
}

/// HACK-2742 review (P1): a command reply at the output cap, 1 MiB on each
/// stream (1,398,104 bytes of base64 each), is beyond the request bound and was
/// lost before any byte was sent. The owner's reply writer now delivers it, and
/// the requester reads it whole.
#[test]
fn a_command_reply_at_the_output_cap_is_delivered() {
    use base64::Engine as _;
    let fixture = Fixture::new();
    let mut receipt = fixture.receipt();
    receipt.phase = Phase::ReadyObserved;
    for (index, resource) in receipt.resources.values_mut().enumerate() {
        resource.id = Some(format!("{:064x}", index + 1));
        resource.phase = if resource.kind == Kind::Container {
            "started"
        } else {
            "created"
        }
        .into();
    }
    let stream_at_cap = base64::engine::general_purpose::STANDARD.encode(vec![0xA5; 1024 * 1024]);
    assert_eq!(stream_at_cap.len(), 1_398_104);
    let reply = Reply {
        version: 2,
        kind: ReplyKind::NativeGraphControlReply,
        run: RUN.into(),
        review: receipt.review.review_id().into(),
        result: Outcome::Exec {
            exec: runtime::ServiceExec {
                receipt: receipt.clone(),
                service: "web".into(),
                container: receipt.resources["container:web"].id.clone().unwrap(),
                exit_code: 0,
                stdout_base64: stream_at_cap.clone(),
                stderr_base64: stream_at_cap.clone(),
                truncated: true,
                stdout_dropped: 0,
                stderr_dropped: 0,
            },
        },
    };
    // The request bound cannot carry it: this was the lost reply.
    let (mut small, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
    assert!(transport::write(&mut small, &reply, Duration::from_secs(1)).is_err());

    let mut publication = owner::Publication::bind(&fixture.candidate, &receipt.review).unwrap();
    journal::reserve(&fixture.candidate, &receipt).unwrap();
    std::thread::scope(|scope| {
        let caller =
            scope.spawn(|| exec(&fixture.candidate, RUN, "web", &["true".into()], None, None));
        let mut stream = accepted(&publication, &receipt.review);
        let selected = runtime::ExecSelection {
            service: "web".into(),
            argv: vec!["true".into()],
            workdir: None,
        };
        reply
            .validate(&receipt, Action::Exec, None, Some(&selected), None)
            .unwrap();
        deliver_reply(&mut stream, &reply, Action::Exec).unwrap();
        let value = caller.join().unwrap().unwrap();
        assert_eq!(
            value["result"]["exec"]["stdout_base64"],
            stream_at_cap.as_str()
        );
        assert_eq!(
            value["result"]["exec"]["stderr_base64"],
            stream_at_cap.as_str()
        );
    });
    publication.finish().unwrap();
}

/// A ready receipt whose containers have engine ids, as the finite wire tests use.
fn ready_receipt(fixture: &Fixture) -> Receipt {
    let mut receipt = fixture.receipt();
    receipt.phase = Phase::ReadyObserved;
    for (index, resource) in receipt.resources.values_mut().enumerate() {
        resource.id = Some(format!("{:064x}", index + 1));
        resource.phase = if resource.kind == Kind::Container {
            "started"
        } else {
            "created"
        }
        .into();
    }
    receipt
}

fn completed_command(receipt: &Receipt, action: Action) -> Reply {
    let container = receipt.resources["container:web"].id.clone().unwrap();
    let result = match action {
        Action::Exec => Outcome::Exec {
            exec: runtime::ServiceExec {
                receipt: receipt.clone(),
                service: "web".into(),
                container,
                exit_code: 17,
                stdout_base64: "AP9B".into(),
                stderr_base64: String::new(),
                truncated: false,
                stdout_dropped: 0,
                stderr_dropped: 0,
            },
        },
        _ => Outcome::OneOff {
            one_off: runtime::ServiceRun {
                receipt: receipt.clone(),
                service: "web".into(),
                member: container,
                container: "f".repeat(64),
                name: format!("hkn-{RUN}-oneoff-{}", "a".repeat(32)),
                exit_code: 17,
                stdout_base64: "AP9B".into(),
                stderr_base64: String::new(),
                truncated: false,
                stdout_dropped: 0,
                stderr_dropped: 0,
            },
        },
    };
    Reply {
        version: 2,
        kind: ReplyKind::NativeGraphControlReply,
        run: RUN.into(),
        review: receipt.review.review_id().into(),
        result,
    }
}

/// Use the real finite client and a synthetic authenticated owner. Verify both
/// private request versions and the exact completion that reaches the CLI.
#[test]
#[cfg(feature = "environment-launcher")]
fn managed_command_client_binds_one_private_delivery_to_one_completed_command() {
    use crate::provider::managed_environment::{ServiceInput, receive_forwarded_for_one_off};
    for (action, kind, version) in [
        (Action::Exec, client::Kind::Exec, ENVIRONMENT_VERSION),
        (Action::Run, client::Kind::OneOff, RUN_ENVIRONMENT_VERSION),
    ] {
        let fixture = Fixture::new();
        let receipt = ready_receipt(&fixture);
        let review = receipt.review.review_id();
        let mut publication =
            owner::Publication::bind(&fixture.candidate, &receipt.review).unwrap();
        journal::reserve(&fixture.candidate, &receipt).unwrap();
        let values = BTreeMap::from([("REMAP".to_owned(), "private fixture".to_owned())]);
        let input = ServiceInput::prepare(review, RUN, "web", values.clone()).unwrap();
        let run = |fresh: &dyn Fn() -> bool| {
            client::execute(
                &fixture.candidate,
                client::Command {
                    saved: &receipt,
                    kind,
                    service: "web",
                    argv: &["tool".to_owned(), "two words".to_owned()],
                    workdir: Some("/app"),
                    environment: Some(&input),
                    fresh,
                },
            )
        };
        assert!(run(&|| false).is_err());
        assert!(publication.accept().unwrap().is_none());
        for complete in [true, false] {
            std::thread::scope(|scope| {
                let caller = scope.spawn(|| run(&|| true));
                let (mut stream, request) = taken(&publication, &receipt.review);
                assert_eq!(request.version, version);
                assert!(request.action == action);
                assert!(!request.terminal_environment);
                let managed = receive_forwarded_for_one_off(
                    request.environment.as_ref().unwrap().as_bytes(),
                    review,
                    RUN,
                    "web",
                )
                .unwrap();
                assert!(managed.values()["web"] == values);
                transport::send_marker(&stream, ACCEPTED, Duration::from_secs(1)).unwrap();
                if complete {
                    let reply = completed_command(&receipt, action);
                    transport::write(&mut stream, &reply, Duration::from_secs(2)).unwrap();
                    let output = caller.join().unwrap().unwrap();
                    assert_eq!(output.exit_code, 17);
                    assert_eq!(output.stdout, [0, 255, b'A']);
                    assert!(output.stderr.is_empty());
                } else {
                    drop(stream);
                    let Err(error) = caller.join().unwrap() else {
                        panic!("lost reply confirmed a command")
                    };
                    assert_ne!(
                        error.cause_code.as_deref(),
                        Some(runtime::OWNER_COMMAND_NOT_STARTED)
                    );
                }
                assert!(publication.accept().unwrap().is_none());
            });
        }
        publication.finish().unwrap();
    }
}

/// HACK-2742 review (M1): an owner started by an earlier prerelease publishes
/// record version 4 and serves only version-2 commands. The requester sends it
/// version 2 with no acceptance byte expected, so exec and run work as before.
#[test]
fn an_owner_from_before_the_upgrade_still_runs_exec_and_run() {
    for action in [Action::Exec, Action::Run] {
        let fixture = Fixture::new();
        let receipt = ready_receipt(&fixture);
        let mut publication =
            owner::Publication::bind_legacy(&fixture.candidate, &receipt.review).unwrap();
        journal::reserve(&fixture.candidate, &receipt).unwrap();
        assert!(
            !owner::Pin::load(&fixture.candidate, RUN)
                .unwrap()
                .accepts_commands()
        );
        std::thread::scope(|scope| {
            let caller = scope.spawn(|| match action {
                Action::Exec => exec(&fixture.candidate, RUN, "web", &["true".into()], None, None),
                _ => one_off(&fixture.candidate, RUN, "web", &["true".into()], None, None),
            });
            let (mut stream, input) = taken(&publication, &receipt.review);
            // The version an old owner validates: it would close on any other.
            assert_eq!(input.version, 2);
            let reply = completed_command(&receipt, action);
            // An old owner wrote replies with the request bound.
            transport::write(&mut stream, &reply, Duration::from_secs(2)).unwrap();
            let value = caller.join().unwrap().unwrap();
            let key = if action == Action::Exec {
                "exec"
            } else {
                "one_off"
            };
            assert_eq!(value["result"][key]["exit_code"], 17, "{key}");
        });
        publication.finish().unwrap();
    }
}

/// HACK-2742 review (M1): against an owner from before the upgrade, a close
/// after the write proves nothing, so it stays unconfirmed (it was not started
/// before the fix either way; only the new proof is missing).
#[test]
fn an_owner_from_before_the_upgrade_gets_no_not_started_proof() {
    let fixture = Fixture::new();
    let receipt = admitted(fixture.receipt());
    let mut publication =
        owner::Publication::bind_legacy(&fixture.candidate, &receipt.review).unwrap();
    journal::reserve(&fixture.candidate, &receipt).unwrap();
    std::thread::scope(|scope| {
        let caller =
            scope.spawn(|| exec(&fixture.candidate, RUN, "web", &["true".into()], None, None));
        drop(taken(&publication, &receipt.review));
        let error = caller.join().unwrap().err().unwrap();
        assert!(error.cause_code.is_none(), "{}", error.code);
    });
    publication.finish().unwrap();
}

/// HACK-2742 review (L2): the real per-request step of the owner's loop sends the
/// acceptance byte before any effect. While another project's stop holds the
/// provider lease, the requester receives the byte; at that moment the owner has
/// not taken the lease, not touched the journal and written no one-off record,
/// and it is still waiting. Its pending signal then ends the wait, and it
/// answers not started.
#[test]
fn the_owner_loop_accepts_a_command_before_any_effect() {
    use crate::provider::engine::command_lease_tests::hold_lease_as_project_stop;
    use std::sync::atomic::{AtomicBool, Ordering};
    for action in [Action::Exec, Action::Run] {
        let fixture = Fixture::new();
        let receipt = ready_receipt(&fixture);
        let publication = owner::Publication::bind(&fixture.candidate, &receipt.review).unwrap();
        let root = journal::reserve(&fixture.candidate, &receipt).unwrap();
        journal::save(&root, &receipt).unwrap();
        // The journal root (its `state.json` and any `one-off` record directory).
        let snapshot = || {
            let mut names: Vec<String> = fs::read_dir(&root)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            (names, fs::read(root.join("state.json")).unwrap())
        };
        let journal_before = snapshot();
        let prepared = fixture.prepared();
        let read_pin = prepared.read_pin();
        // A running pool, so the owner's engine reaches its lease wait (without
        // one it refuses `runtime_not_running` first).
        let mut pool = state::Owner::create(
            &fixture.candidate,
            crate::provider::Profile::Development,
            None,
            Default::default(),
        )
        .unwrap();
        let pool_alias = pool.short_home.clone();
        pool.phase = "running".into();
        pool.guest_boot_id = Some("a1234567-1234-4123-8123-a12345678901".into());
        pool.save(&fixture.candidate).unwrap();
        let (release, holder) =
            hold_lease_as_project_stop(&fixture.candidate, Duration::from_secs(30));
        let signalled = AtomicBool::new(false);
        let pending = || signalled.load(Ordering::Acquire);
        let clean = || Err(refused());
        let review = receipt.review.clone();
        std::thread::scope(|scope| {
            let owner = scope.spawn(|| {
                let served = Loop {
                    candidate: &fixture.candidate,
                    review: &review,
                    run: RUN,
                    receipt: &receipt,
                    publication: &publication,
                    read_pin: &read_pin,
                    pending: &pending,
                    clean: &clean,
                    wrapped: &runtime::WrappedProcesses::new(),
                };
                let deadline = Instant::now() + Duration::from_secs(5);
                let stream = loop {
                    if let Some(stream) = publication.accept().unwrap() {
                        break stream;
                    }
                    assert!(Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(5));
                };
                matches!(served.answer(stream), Ok(Answered::Next))
            });
            let pin = owner::Pin::load(&fixture.candidate, RUN).unwrap();
            assert!(pin.accepts_commands());
            let mut stream = pin.connect().unwrap();
            let selected = runtime::ExecSelection {
                service: "web".into(),
                argv: vec!["true".into()],
                workdir: None,
            };
            let request = Request {
                version: ACCEPTING_VERSION,
                kind: RequestKind::NativeGraphControl,
                run: RUN.into(),
                review: review.review_id().into(),
                action,
                console_size: None,
                session: None,
                logs: None,
                exec: (action == Action::Exec).then(|| selected.clone()),
                one_off: (action == Action::Run).then(|| runtime::RunSelection {
                    service: "web".into(),
                    argv: vec!["true".into()],
                    workdir: None,
                }),
                environment: None,
                terminal_environment: false,
            };
            transport::write(&mut stream, &request, Duration::from_secs(2)).unwrap();
            let marker =
                transport::receive_marker(&stream, Instant::now() + Duration::from_secs(5))
                    .unwrap();
            assert_eq!(marker, Some(ACCEPTED));
            // Nothing effectful yet: the lease is still the stop's (the holder has
            // not been released), the journal is unchanged, there is no one-off
            // record, and the owner has not answered.
            assert!(!holder.is_finished());
            assert_eq!(snapshot(), journal_before);
            assert!(!root.join("one-off").exists());
            std::thread::sleep(Duration::from_millis(300));
            assert!(
                !owner.is_finished(),
                "the owner answered before its lease wait"
            );
            // Its pending signal ends the wait before acquisition: not started.
            signalled.store(true, Ordering::Release);
            let reply: Reply =
                transport::read(&mut stream, Duration::from_secs(5), COMMAND_REPLY_LIMIT).unwrap();
            assert!(owner.join().unwrap());
            match reply.result {
                Outcome::Refused { code, .. } => {
                    assert_eq!(code, "graph_authored_command_not_started", "{code}")
                }
                _ => panic!("expected the owner's not-started refusal"),
            }
        });
        release.send(()).unwrap();
        holder.join().unwrap();
        let mut publication = publication;
        publication.finish().unwrap();
        if fs::read_link(&pool_alias).is_ok_and(|target| target.starts_with(&fixture.root)) {
            fs::remove_file(&pool_alias).unwrap();
        }
    }
}

/// HACK-2944: fresh values travel only in the environment version, in the form
/// their action uses; an older owner's version-2 or version-3 reader refuses
/// that form by its unknown field, and a fresh request of any other shape or
/// version is refused here before any effect.
#[test]
fn fresh_exec_values_require_their_own_version_and_action_form() {
    let fixture = Fixture::new();
    let receipt = fixture.receipt();
    let review = &receipt.review;
    let private = || {
        Some(
            transport::PrivateText::from_bytes(
                br#"{"version":1,"plan":"p","run":"r","deadline_nanos":1,"services":{}}"#,
            )
            .unwrap(),
        )
    };
    let request = |version: u32, action: Action| Request {
        version,
        kind: RequestKind::NativeGraphControl,
        run: RUN.into(),
        review: review.review_id().into(),
        action,
        console_size: (action == Action::InteractiveExec).then_some([24, 80]),
        session: (action == Action::InteractiveExec)
            .then(|| "12345678-abcd-4bcd-8bcd-123456789abc".into()),
        logs: None,
        exec: matches!(action, Action::Exec | Action::InteractiveExec).then(|| {
            runtime::ExecSelection {
                service: "web".into(),
                argv: vec!["printenv".into()],
                workdir: None,
            }
        }),
        one_off: (action == Action::Run).then(|| runtime::RunSelection {
            service: "web".into(),
            argv: vec!["true".into()],
            workdir: None,
        }),
        environment: None,
        terminal_environment: false,
    };
    // Unchanged without values.
    for version in [2, ACCEPTING_VERSION] {
        assert!(request(version, Action::Exec).validate(review).is_ok());
    }
    assert!(
        request(ENVIRONMENT_VERSION, Action::Exec)
            .validate(review)
            .is_err()
    );
    // A finite exec carries its values privately, in the environment version only.
    let mut fresh = request(ENVIRONMENT_VERSION, Action::Exec);
    fresh.environment = private();
    assert!(fresh.validate(review).is_ok());
    for version in [2, ACCEPTING_VERSION, ENVIRONMENT_VERSION + 1] {
        let mut wrong = request(version, Action::Exec);
        wrong.environment = private();
        assert!(wrong.validate(review).is_err(), "{version}");
    }
    // An interactive exec marks its terminal delivery and never carries values.
    let mut terminal = request(ENVIRONMENT_VERSION, Action::InteractiveExec);
    terminal.terminal_environment = true;
    assert!(terminal.validate(review).is_ok());
    let mut both = request(ENVIRONMENT_VERSION, Action::InteractiveExec);
    both.terminal_environment = true;
    both.environment = private();
    assert!(both.validate(review).is_err());
    let mut carried = request(ENVIRONMENT_VERSION, Action::InteractiveExec);
    carried.environment = private();
    assert!(carried.validate(review).is_err());
    let mut finite_marker = request(ENVIRONMENT_VERSION, Action::Exec);
    finite_marker.terminal_environment = true;
    assert!(finite_marker.validate(review).is_err());
    // A one-off run carries its values only in its own version (HACK-2948), so
    // an exec-environment owner refuses it before acceptance, as any older one.
    let mut run = request(ENVIRONMENT_VERSION, Action::Run);
    run.environment = private();
    assert!(run.validate(review).is_err());
    let mut run_fresh = request(RUN_ENVIRONMENT_VERSION, Action::Run);
    run_fresh.environment = private();
    assert!(run_fresh.validate(review).is_ok());
    for version in [2, ACCEPTING_VERSION, RUN_ENVIRONMENT_VERSION + 1] {
        let mut wrong = request(version, Action::Run);
        wrong.environment = private();
        assert!(wrong.validate(review).is_err(), "{version}");
    }
    assert!(
        request(RUN_ENVIRONMENT_VERSION, Action::Run)
            .validate(review)
            .is_err()
    );
    let mut exec_in_run_version = request(RUN_ENVIRONMENT_VERSION, Action::Exec);
    exec_in_run_version.environment = private();
    assert!(exec_in_run_version.validate(review).is_err());
    let mut run_marker = request(RUN_ENVIRONMENT_VERSION, Action::Run);
    run_marker.terminal_environment = true;
    assert!(run_marker.validate(review).is_err());
    // An exec-environment owner's version check, which predates the run form.
    let older = |request: &Request| match (request.action, request.environment.is_some()) {
        (Action::Exec, true) => request.version == ENVIRONMENT_VERSION,
        (_, false) => request.version == 2 || request.version == ACCEPTING_VERSION,
        _ => false,
    };
    assert!(!older(&run_fresh));
    // The values never appear in what the requester can serialize back.
    let wire = serde_json::to_value(&fresh).unwrap();
    assert!(wire.get("environment").is_some());
    let plain = serde_json::to_value(request(ACCEPTING_VERSION, Action::Exec)).unwrap();
    assert!(plain.get("environment").is_none());
    assert!(plain.get("terminal_environment").is_none());
    // An older owner's closed request shape refuses the new field outright.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    struct OlderRequest {
        version: u32,
        kind: RequestKind,
        run: String,
        review: String,
        action: Action,
        #[serde(default)]
        logs: Option<serde_json::Value>,
        #[serde(default)]
        exec: Option<serde_json::Value>,
        #[serde(default)]
        one_off: Option<serde_json::Value>,
        #[serde(default)]
        console_size: Option<[u16; 2]>,
        #[serde(default)]
        session: Option<String>,
    }
    assert!(serde_json::from_value::<OlderRequest>(wire).is_err());
    assert!(serde_json::from_value::<OlderRequest>(plain).is_ok());
}

/// HACK-2949: a one-off whose values cannot be delivered reaches the CLI under
/// the owner's own pre-effect code, whichever side refused it; an exec keeps
/// its own code.
#[test]
fn a_one_off_without_value_delivery_names_the_owners_own_pre_effect_code() {
    let run = environment_unsupported(Action::Run);
    assert_eq!(run.code, "native_graph_foreground");
    assert_eq!(
        run.cause_code.as_deref(),
        Some("graph_authored_run_environment_unsupported")
    );
    assert_eq!(
        environment_unsupported(Action::Exec).cause_code.as_deref(),
        Some(EXEC_ENVIRONMENT_UNSUPPORTED)
    );
}
