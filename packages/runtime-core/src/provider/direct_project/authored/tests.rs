use super::*;
use crate::provider::{
    direct_project::{Request, preflight},
    direct_vmm::host::Limits,
};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::DirBuilderExt, path::PathBuf};

struct Fixture {
    root: PathBuf,
    candidate: Candidate,
    scope: Scope,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "direct-authored-{}-{}",
            std::process::id(),
            crate::next_test_scratch()
        ));
        let home = root.join("home");
        let project = root.join("project");
        for path in [&root, &home, &project, &project.join(".hack")] {
            fs::DirBuilder::new().mode(0o700).create(path).unwrap();
        }
        let candidate = Candidate::discover(&home).unwrap();
        let namespace = candidate
            .plan_with_branch(&project, None)
            .unwrap()
            .namespace;
        let scope = Scope {
            project,
            namespace,
            branch: None,
            run: "a".repeat(32),
            owner: "b".repeat(32),
        };
        Self {
            root,
            candidate,
            scope,
        }
    }

    fn write(&self, doc: Value) {
        fs::write(
            self.scope.project.join(".hack/hack.project.json"),
            doc.to_string(),
        )
        .unwrap();
    }

    fn options(&self, metadata: &Value, routed: bool) -> selection::Options<'_> {
        selection::Options {
            project: &self.scope.project,
            branch: None,
            run: &self.scope.run,
            profiles: &[],
            explicit_overlay: None,
            metadata: serde_json::from_value(metadata.clone()).unwrap(),
            deadline: Instant::now() + Duration::from_secs(30),
            publish_route: routed,
            global_domain: routed.then_some("dev.test"),
        }
    }

    fn payload(&self, names: Value, routed: bool) -> Value {
        let metadata = json!({"metadata_version":1,"overlay":null,"overlay_exists":false,
            "workloads":names,"inactive_scopes":[]});
        let preview = selection::preview_direct(
            &self.candidate,
            self.options(&metadata, routed),
            &selection::DirectLocal::Unspecified,
        )
        .unwrap();
        let plan = plan_id(preview.authored_review()).unwrap();
        json!({"scope":{"project":self.scope.project,"run":self.scope.run,"owner":self.scope.owner,
             "namespace":self.scope.namespace},"timeout_ms":30000,"authored":{"profiles":[],"plan":plan,
             "global_domain":routed.then_some("dev.test"),"publish_route":routed,"shared_source":true,"https":true,"env_metadata":metadata,
             "environment":{}}})
    }
    fn compile(&self, body: &Value) -> Result<Option<Prepared>, CandidateError> {
        let req = Request::read(body.to_string().as_bytes(), "check")?;
        assert!(req.normalized_file().is_none());
        req.compile(&self.candidate, &[])
    }
}

#[test]
fn compiler_selected_builds_need_a_builder_and_pin_the_selected_context() {
    use crate::provider::{setup, state};
    use std::os::unix::fs::OpenOptionsExt;
    let f = Fixture::new();
    let api = f.scope.project.join("api");
    fs::create_dir(&api).unwrap();
    fs::write(
        api.join("Dockerfile"),
        "FROM scratch\nCOPY file /app\nCMD [\"/app\"]\n",
    )
    .unwrap();
    fs::write(api.join("file"), "initial").unwrap();
    f.write(
        json!({"schema_version":1,"name":"fixture","profiles":["ignored"],"services":{
            "web":{"build":{"context":"api"}},
            "db":{"image":"busybox:1.37"},
            "unused":{"profiles":["ignored"],"build":{"context":"absent"}}
        }}),
    );
    let mut body = f.payload(json!({"web":{},"db":{},"unused":{}}), false);
    assert!(f.compile(&body).is_err());
    body["authored"]["build_policy"] = json!("missing");
    assert!(f.compile(&body).unwrap().is_none());
    // Only the bounded read-only admission probe can accept a placeholder.
    // No builder or guest may start as a consequence of this test.
    let pin = setup::oci_builder::pin().unwrap();
    let downloads = setup::download_directory(&f.candidate);
    state::private_directory(&downloads).unwrap();
    fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(downloads.join(pin.name().unwrap()))
        .unwrap()
        .set_len(pin.size_bytes)
        .unwrap();
    let prepared = f.compile(&body).unwrap().unwrap();
    let service = |name: &str| prepared.services.iter().find(|s| s.id == name).unwrap();
    assert_eq!(prepared.services.len(), 2);
    assert_eq!(service("web").image_ref, direct::PLACEHOLDER);
    assert_eq!(service("db").image_ref, "busybox:1.37");
    prepared.builds.verify().unwrap();
    let mut injected = body.clone();
    injected["authored"]["builds"] = json!({"web":{"context":"elsewhere"}});
    assert!(Request::read(injected.to_string().as_bytes(), "up").is_err());
    fs::write(api.join("file"), "changed").unwrap();
    assert!(prepared.builds.verify().is_err());
    let fresh = f.compile(&body).unwrap().unwrap();
    fs::rename(&api, f.root.join("former")).unwrap();
    std::os::unix::fs::symlink(f.root.join("former"), &api).unwrap();
    assert!(fresh.builds.verify().is_err());
    assert!(!matches!(f.compile(&body), Ok(Some(_))));
}

#[test]
fn authored_builds_cannot_target_the_project_or_control_directory() {
    let f = Fixture::new();
    let metadata = json!({"metadata_version":1,"overlay":null,"overlay_exists":false,
        "workloads":{"web":{}},"inactive_scopes":[]});
    for context in [".", ".hack", ".HACK/data", "../unsafe"] {
        f.write(json!({"schema_version":1,"name":"fixture","services":{"web":{"build":{"context":context}}}}));
        assert!(
            selection::preview_direct(
                &f.candidate,
                f.options(&metadata, false),
                &selection::DirectLocal::Unspecified
            )
            .is_err(),
            "{context}"
        );
    }
}

#[test]
fn authored_review_produces_a_direct_stack_without_compose_or_pool_side_effects() {
    let f = Fixture::new();
    f.write(json!({"schema_version":1,"name":"fixture",
        "jobs":{"seed":{"image":"busybox:1.37","command":{"exec":["/bin/true"]}}},
        "services":{"web":{"image":"busybox:1.37","command":{"shell":"httpd -f -p 8080"},
            "depends_on":[{"job":"seed","condition":"completed"}],
            "readiness":{"kind":"exec","command":{"exec":["/bin/check"]},"interval":"1s","timeout":"100ms","retries":3}}},
        "routes":{"http":{"site":{"service":"web","port":8080,"hostname":"project"}}}}));
    let mut body = f.payload(json!({"web":{},"seed":{}}), true);
    let req = Request::read(body.to_string().as_bytes(), "check").unwrap();
    assert!(preflight(&f.candidate, &req, &[], Limits::ALL).unwrap());
    let mut slow = body.clone();
    slow["timeout_ms"] = json!(600000);
    assert!(Request::read(slow.to_string().as_bytes(), "check").is_err());
    let up = Request::read(slow.to_string().as_bytes(), "up").unwrap();
    assert!(up.compile(&f.candidate, &[]).unwrap().is_some());
    let ready = f.compile(&body).unwrap().unwrap();
    let web = ready.services.iter().find(|w| w.id == "web").unwrap();
    assert_eq!(web.depends_on, ["seed"]);
    assert_eq!(web.health_exec_argv.as_ref().unwrap(), &["/bin/check"]);
    let timing = web.health_timing.as_ref().unwrap();
    assert_eq!(
        (timing.timeout_ms, timing.interval_ms, timing.retries),
        (Some(100), Some(1000), Some(3))
    );
    assert!(
        ready
            .services
            .iter()
            .any(|s| s.id == "seed" && s.wait_for_exit)
    );
    assert!(
        ready
            .routes
            .iter()
            .any(|r| r.hostname == "fixture.dev.test" && r.target == 8080)
    );
    assert_eq!(web.ports[0].guest_port, 8080);
    assert!(!f.candidate.state_root.exists());
    assert!(!f.scope.project.join(".hack/docker-compose.yml").exists());
    assert!(
        req.compile(&f.candidate, b"unexpected compose bytes")
            .is_err()
    );
    body["input"] = json!({"compose_file":"compose.yml","normalized_file":"ignored","plan":"x","original":"a","profiles":[],"shared_source":false,"environment":{}});
    assert!(Request::read(body.to_string().as_bytes(), "check").is_err());
}

#[test]
fn direct_service_urls_use_selected_guest_aliases_only() {
    let f = Fixture::new();
    let mut project = json!({"schema_version":1,"name":"fixture","services":{
        "api":{"image":"busybox:1.37"},
        "web":{"image":"busybox:1.37","environment":{
            "API":{"endpoint":{"kind":"service","name":"api","port":3000,"protocol":"http"}},
            "API_ADMIN":{"endpoint":{"kind":"service","name":"api","port":3001,"protocol":"https"}},
            "HEALTH":{"endpoint":{"kind":"service","name":"web","port":8080,"protocol":"https"}}}}
    }});
    f.write(project.clone());
    let body = f.payload(json!({"web":{},"api":{}}), false);
    let options = || f.options(&body["authored"]["env_metadata"], false);
    let review = || {
        selection::preview_direct(
            &f.candidate,
            options(),
            &selection::DirectLocal::Unspecified,
        )
    };
    assert!(selection::preview(&f.candidate, options()).is_err());
    let pins = [(
        "busybox:1.37".to_owned(),
        format!("sha256:{}", "a".repeat(64)),
    )]
    .into_iter()
    .collect();
    assert!(review().unwrap().resolve(&f.candidate, &pins).is_err());
    let prepared = f.compile(&body).unwrap().unwrap();
    let web = prepared.services.iter().find(|s| s.id == "web").unwrap();
    assert_eq!(
        web.env,
        [
            "API=http://api:3000",
            "API_ADMIN=https://api:3001",
            "HEALTH=https://web:8080"
        ]
    );
    assert_eq!(web.extra_hosts, ["api", "web"]);
    assert!(
        prepared
            .services
            .iter()
            .find(|s| s.id == "api")
            .unwrap()
            .extra_hosts
            .is_empty()
    );
    assert!(
        prepared
            .services
            .iter()
            .find(|s| s.id == "api")
            .unwrap()
            .env
            .is_empty()
    );
    let Review::Authored(pin) = prepared.review else {
        panic!()
    };
    project["services"]["web"]["environment"]["API"]["endpoint"]["port"] = json!(3001);
    f.write(project.clone());
    assert!(pin.assert_fresh(&f.candidate).is_err());
    assert!(f.compile(&body).is_err());
    assert!(review().is_ok());
    for endpoint in [
        json!({"kind":"service","name":"api","port":3000,"protocol":"tcp"}),
        json!({"kind":"service","name":"missing","port":3000,"protocol":"http"}),
        json!({"kind":"route","name":"site"}),
    ] {
        project["services"]["web"]["environment"]["API"]["endpoint"] = endpoint;
        f.write(project.clone());
        assert!(review().is_err());
    }
    assert!(!f.candidate.state_root.exists());
}

#[test]
fn authored_shutdown_grace_is_bounded_and_part_of_execution_identity() {
    let f = Fixture::new();
    let compile = |ms| {
        f.write(json!({
            "schema_version":1, "name":"fixture",
            "services":{"web":{"image":"busybox:1.37",
                "shutdown":{"signal":"SIGINT","grace":format!("{ms}ms")}}}
        }));
        f.compile(&f.payload(json!({"web":{}}), false)).unwrap()
    };
    let ready = compile(1_250).unwrap();
    assert_eq!(ready.services[0].stop_signal.as_deref(), Some("SIGINT"));
    assert_eq!(ready.services[0].stop_grace_ms, Some(1_250));
    assert_ne!(
        ready.execution_id(true).unwrap(),
        compile(1_251).unwrap().execution_id(true).unwrap()
    );
    assert!(compile(60_000).is_some());
    assert!(compile(60_001).is_none());
    assert!(!f.candidate.state_root.exists());
}

#[test]
fn separate_service_source_and_volume_keep_distinct_permissions_and_identity() {
    let f = Fixture::new();
    let source = f.scope.project.join("src");
    fs::create_dir(&source).unwrap();
    f.write(json!({
        "schema_version":1,"name":"fixture","source":{"root":".","mode":"host-mounted"},
        "storage":{"database":{"kind":"persistent","scope":"worktree"}},
        "services":{
            "web":{"image":"busybox:1.37","mounts":[{"source":"src","target":"/app","access":"read-only"}]},
            "db":{"image":"busybox:1.37","mounts":[{"storage":"database","target":"/data","access":"read-write"}]}
        }
    }));
    let mut body = f.payload(json!({"web":{},"db":{}}), false);
    let prepared = f.compile(&body).unwrap().unwrap();
    assert_eq!(prepared.shares.len(), 2);
    assert!(
        prepared
            .shares
            .iter()
            .any(|s| matches!(&s.source, Source::Bind(path) if path == &source) && s.readonly)
    );
    assert!(
        prepared.shares.iter().any(
            |s| matches!(&s.source, Source::Volume(name) if name == "database") && !s.readonly
        )
    );
    let Review::Authored(pin) = prepared.review else {
        panic!()
    };
    pin.assert_fresh(&f.candidate).unwrap();
    body["authored"]["shared_source"] = json!(false);
    assert!(f.compile(&body).unwrap().is_none());
    fs::rename(&source, f.root.join("original")).unwrap();
    fs::create_dir(&source).unwrap();
    assert!(pin.assert_fresh(&f.candidate).is_err());
}

#[test]
fn authored_direct_rejects_stale_scope_and_replaced_source() {
    let f = Fixture::new();
    let source = f.scope.project.join("src");
    fs::create_dir(&source).unwrap();
    f.write(json!({"schema_version":1,"name":"fixture","source":{"root":".","mode":"host-mounted"},
        "services":{"web":{"image":"busybox:1.37","mounts":[{"source":"src","target":"/app","access":"read-only"}]}}}));
    let mut body = f.payload(json!({"web":{}}), false);
    let prepared = f.compile(&body).unwrap().unwrap();
    assert_eq!(prepared.shares.len(), 1);
    assert!(prepared.shares[0].readonly);
    let Review::Authored(pin) = prepared.review else {
        panic!()
    };
    body["authored"]["shared_source"] = json!(false);
    assert!(f.compile(&body).unwrap().is_none());
    body["authored"]["shared_source"] = json!(true);
    body["scope"]["namespace"] = json!("d".repeat(64));
    assert!(f.compile(&body).is_err());
    fs::rename(&source, f.root.join("original")).unwrap();
    fs::create_dir(&source).unwrap();
    assert!(pin.assert_fresh(&f.candidate).is_err());
}

#[test]
#[cfg(feature = "environment-launcher")]
fn direct_uses_compiler_source_keys_and_rechecks_authored_inputs() {
    let f = Fixture::new();
    f.write(json!({"schema_version":1,"name":"fixture","services":{"web":{"image":"busybox:1.37","environment":{
        "TARGET":{"env_ref":"SOURCE"},"SOURCE":{"unset":true},"PUBLIC":{"literal":"fixed"}}}}}));
    let mut body = f.payload(
        json!({"web":{"SOURCE":{"scope":"global","secret":false}}}),
        false,
    );
    assert!(f.compile(&body).is_err());
    body["authored"]["environment"] = json!({"web":{"TARGET":"synthetic"}});
    assert!(f.compile(&body).is_err());
    body["authored"]["environment"] = json!({"web":{"SOURCE":"synthetic"}});
    let ready = f.compile(&body).unwrap().unwrap();
    assert!(ready.services[0].env == ["PUBLIC=fixed", "TARGET=synthetic"]);
    let id = ready.execution_id(true).unwrap();
    body["authored"]["environment"] = json!({"web":{"SOURCE":"changed"}});
    let other = f.compile(&body).unwrap().unwrap();
    assert_eq!(other.execution_id(true).unwrap(), id);
    assert!(other.services[0].env != ready.services[0].env);
    let Review::Authored(pin) = ready.review else {
        panic!()
    };
    f.write(
        json!({"schema_version":1,"name":"fixture","services":{"web":{"image":"alpine:3.22"}}}),
    );
    assert!(pin.assert_fresh(&f.candidate).is_err());
    assert!(f.compile(&body).is_err());
}

// A real child has these same effective identities. Mutate each piece of
// the branch lease independently so the test cannot pass on file presence.
fn claim(f: &Fixture, holder: u32) -> (PathBuf, PathBuf, PathBuf) {
    use std::os::unix::fs::OpenOptionsExt;
    let dir = f.scope.project.join(".hack/.internal/native-authored-runs");
    let key = format!("{:x}", crate::Hex(Sha256::digest(b"null")));
    let admission = dir.join(format!("{key}.admission.lock"));
    let operation = dir.join(format!("{key}.restart.lock.operation"));
    let recovery = dir.join(format!("{key}.admission.recovery"));
    for path in [&admission, &operation] {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
            .unwrap();
    }
    let file = admission.join("owner");
    fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&file)
        .unwrap();
    let owner = json!({"version":1,"uid":unsafe {libc::getuid()},"pid":holder,
        "birth":"Thu Jan 1 00:00:00 1970","bootId":"11111111-1111-4111-8111-111111111111","token":"c".repeat(32)});
    fs::write(&file, owner.to_string()).unwrap();
    (file, operation, recovery)
}

fn finite(f: &Fixture, doc: &Value) -> Result<Value, CandidateError> {
    host_request(f, doc, None)
}

fn host_request(
    f: &Fixture,
    doc: &Value,
    names: Option<Vec<String>>,
) -> Result<Value, CandidateError> {
    f.write(doc.clone());
    let hack_config_compiler::CompileResult::Success { semantic_hash, .. } =
        hack_config_compiler::compile(doc.to_string().as_bytes(), &[])
    else {
        panic!("fixture should be valid authored input")
    };
    let metadata = json!({"metadata_version":1,"overlay":null,"overlay_exists":false,
        "workloads":{"web":{}},"host":{"default":{"FLAG":{"scope":"host","secret":true}},"workloads":{}},"inactive_scopes":[]});
    let routed = doc.get("routes").is_some();
    let options = || selection::Options {
        project: &f.scope.project,
        branch: None,
        run: &f.scope.run,
        profiles: &[],
        explicit_overlay: None,
        metadata: serde_json::from_value(metadata.clone()).unwrap(),
        deadline: Instant::now() + Duration::from_secs(30),
        publish_route: routed,
        global_domain: routed.then_some("dev.test"),
    };
    let local = selection::DirectLocal::Unspecified;
    assert!(selection::preview_direct(&f.candidate, options(), &local).is_err());
    let preview = match &names {
        None => selection::preview_direct_finite(&f.candidate, options(), &local, &semantic_hash)?,
        Some(names) => selection::preview_direct_processes(
            &f.candidate,
            options(),
            &local,
            &semantic_hash,
            names,
        )?,
    };
    let plan = plan_id(preview.authored_review())?;
    assert!(preview.resolve(&f.candidate, &Default::default()).is_err());
    let mut body = json!({"scope":{"project":f.scope.project,"run":f.scope.run,"owner":f.scope.owner,
             "namespace":f.scope.namespace},"timeout_ms":30000,"authored":{"profiles":[],"plan":plan,
             "global_domain":routed.then_some("dev.test"),"publish_route":routed,"shared_source":true,"https":true,
             "env_metadata":metadata,"environment":{}}});
    if let Some(names) = names {
        body["authored"]["host_processes"] = json!({"semantic_hash":semantic_hash,"names":names});
    } else {
        body["authored"]["finite_hooks"] = json!(semantic_hash);
    }
    Ok(body)
}

fn parent() -> Option<u32> {
    // In a PID namespace the test harness can be a direct child of init.
    // The production check must still reject that parent after an orphan.
    const PARENT: &str = "HACK_TEST_FINITE_PARENT_PID";
    let Some(holder) = std::env::var_os(PARENT) else {
        let name = std::thread::current().name().unwrap().to_owned();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name])
            .env(PARENT, std::process::id().to_string())
            .output()
            .unwrap();
        let result = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && result.contains("1 passed"),
            "{result}"
        );
        return None;
    };
    let pid = holder.into_string().unwrap().parse::<u32>().unwrap();
    assert_eq!(pid, unsafe { libc::getppid() } as u32);
    Some(pid)
}

#[test]
fn direct_finite_hook_review_is_pure_and_launch_pins_the_parent_and_branch() {
    use std::os::unix::fs::PermissionsExt;
    let Some(pid) = parent() else { return };
    let f = Fixture::new();
    let mut doc = json!({"schema_version":1,"name":"fixture","services":{"web":{"image":"busybox:1.37"}},
        "host":{"up":{"before":[{"name":"prepare","command":{"shell":"exit 99"}}]},
                "down":{"after":[{"name":"finish","command":{"exec":["true"]}}]}}});
    let mut body = finite(&f, &doc).unwrap();
    assert!(!f.scope.project.join(".hack/.internal").exists());
    assert!(f.compile(&body).is_err());
    let (owner, operation, recovery) = claim(&f, pid);
    let valid = fs::read(&owner).unwrap();
    let ready = f.compile(&body).unwrap().unwrap();
    assert!(ready.services[0].env.is_empty());
    let Review::Authored(pin) = ready.review else {
        panic!()
    };
    pin.assert_fresh(&f.candidate).unwrap();
    let mut missing = body.clone();
    missing["authored"]
        .as_object_mut()
        .unwrap()
        .remove("finite_hooks");
    assert!(f.compile(&missing).is_err());
    let mut changed = body.clone();
    changed["authored"]["finite_hooks"] = json!("0".repeat(64));
    assert!(f.compile(&changed).is_err());
    body["authored"]["environment"] = json!({"host":{"FLAG":"synthetic"}});
    assert!(!matches!(f.compile(&body), Ok(Some(_))));
    body["authored"]["environment"] = json!({});
    fs::create_dir(&recovery).unwrap();
    assert!(f.compile(&body).is_err());
    fs::remove_dir(&recovery).unwrap();
    let hidden = f.root.join("prior");
    fs::rename(&operation, &hidden).unwrap();
    assert!(f.compile(&body).is_err());
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&operation)
        .unwrap();
    assert!(pin.assert_fresh(&f.candidate).is_err());
    let second = f.compile(&body).unwrap().unwrap();
    let Review::Authored(pin) = second.review else {
        panic!()
    };
    fs::set_permissions(&owner, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(f.compile(&body).is_err());
    fs::set_permissions(&owner, fs::Permissions::from_mode(0o600)).unwrap();
    let mut wrong: Value = serde_json::from_slice(&valid).unwrap();
    wrong["pid"] = json!(std::process::id());
    fs::write(&owner, wrong.to_string()).unwrap();
    assert!(f.compile(&body).is_err());
    fs::write(&owner, valid).unwrap();
    assert!(pin.assert_fresh(&f.candidate).is_err());
    doc["host"]["up"]["before"][0]["command"] = json!({"shell":"exit 98"});
    f.write(doc.clone());
    assert!(f.compile(&body).is_err());
    doc["host"]["processes"] = json!({"persistent":{"command":{"exec":["sleep","30"]}}});
    assert!(finite(&f, &doc).is_err());
    assert!(!f.candidate.state_root.exists());
}

#[test]
fn static_host_endpoints_are_frontend_only_and_bound_to_the_checked_source() {
    let Some(pid) = parent() else { return };
    let f = Fixture::new();
    let mut doc = json!({"schema_version":1,"name":"fixture","services":{"web":{"image":"busybox:1.37"}},
        "host_bindings":{"gateway":{"kind":"host","port":4321,"protocol":"http"}},
        "host":{"up":{"before":[{"name":"fetch","command":{"exec":["false"]},
          "environment":{"WEB_URL":{"endpoint":{"kind":"host_binding","name":"gateway"}}}}]}}});
    let input = finite(&f, &doc).unwrap();
    assert!(f.compile(&input).is_err());
    claim(&f, pid);
    let ready = f.compile(&input).unwrap().unwrap();
    assert!(ready.services[0].env.is_empty());
    let Review::Authored(pin) = ready.review else {
        panic!()
    };
    pin.assert_fresh(&f.candidate).unwrap();
    doc["host_bindings"]["gateway"]["port"] = json!(4322);
    f.write(doc.clone());
    assert!(pin.assert_fresh(&f.candidate).is_err());
    assert!(f.compile(&input).is_err());
    doc["host_bindings"]["gateway"]["protocol"] = json!("tcp");
    assert!(finite(&f, &doc).is_err());
    doc["host_bindings"]["gateway"]["protocol"] = json!("http");
    doc["services"]["web"]["environment"] = doc["host"]["up"]["before"][0]["environment"].clone();
    assert!(finite(&f, &doc).is_err());
    assert!(!f.candidate.state_root.exists());
}

#[test]
fn a_process_review_never_authorizes_launch_without_the_matching_live_receipt() {
    process_receipt(false);
}

#[test]
fn published_guest_routes_and_storage_require_the_same_live_process_receipt() {
    process_receipt(true);
}

fn process_receipt(routed: bool) {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let Some(pid) = parent() else { return };
    let f = Fixture::new();
    let mut doc = json!({"schema_version":1,"name":"fixture","services":{"web":{"image":"busybox:1.37"}},
        "host_bindings":{"gateway":{"kind":"external","hostname":"console.example","port":443,"protocol":"https"}},
        "host":{"processes":{"watch":{"command":{"exec":["false"]},"environment":{"URL":{"endpoint":{"kind":"host_binding","name":"gateway"}}}}}}});
    if routed {
        doc["routes"] = json!({"http":{"site":{"service":"web","port":8080,"hostname":"project"}}});
        doc["storage"] = json!({"work":{"kind":"persistent","scope":"worktree"}});
        doc["services"]["web"]["mounts"] =
            json!([{"storage":"work","target":"/data","access":"read-write"}]);
    }
    assert!(finite(&f, &doc).is_err());
    for names in [
        vec![],
        vec!["other".into()],
        vec!["watch".into(), "watch".into()],
    ] {
        assert!(host_request(&f, &doc, Some(names)).is_err());
    }
    let body = host_request(&f, &doc, Some(vec!["watch".into()])).unwrap();
    assert!(!f.scope.project.join(".hack/.internal").exists());
    let check = |body: &Value| {
        Request::read(body.to_string().as_bytes(), "check")
            .unwrap()
            .compile_for(&f.candidate, &[], false)
    };
    assert!(check(&body).is_err());
    claim(&f, pid);
    assert!(check(&body).unwrap().is_some());
    assert!(f.compile(&body).is_err());
    let mut both = body.clone();
    both["authored"]["finite_hooks"] = body["authored"]["host_processes"]["semantic_hash"].clone();
    assert!(check(&both).is_err());
    let mut wrong = body.clone();
    wrong["authored"]["host_processes"]["names"] = json!(["unrelated"]);
    assert!(check(&wrong).is_err());
    let mut wrong_route = body.clone();
    wrong_route["authored"]["publish_route"] = json!(!routed);
    assert!(check(&wrong_route).is_err());
    let root = f.scope.project.join(".hack/.internal/native-authored-runs");
    let path = root.join(format!("{:x}.json", crate::Hex(Sha256::digest(b"null"))));
    let mut mapping = json!({"version":1,
        "scope":{"authored":true,"projectRoot":f.scope.project,"projectDir":f.scope.project.join(".hack"),
                 "nativeHome":f.candidate.checkout,"branch":null},
        "run":{"run":f.scope.run,"owner":f.scope.owner,"namespace":f.scope.namespace,
               "planId":body["authored"]["plan"],"direct":{"phase":"starting","boot":null},
               "hostProcesses":{"state":"pending"}}});
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .unwrap();
    fs::write(&path, mapping.to_string()).unwrap();
    assert!(f.compile(&body).is_err());
    mapping["run"]["hostProcesses"] = json!({"state":"ready","receipt":"c".repeat(64)});
    fs::write(&path, mapping.to_string()).unwrap();
    let prepared = f.compile(&body).unwrap().unwrap();
    assert_eq!(prepared.services.len(), 1);
    assert!(prepared.services[0].env.is_empty());
    assert_eq!(prepared.routes.len(), usize::from(routed));
    assert_eq!(prepared.shares.len(), usize::from(routed));
    if routed {
        assert_eq!(prepared.routes[0].hostname, "fixture.dev.test");
        assert_eq!(prepared.routes[0].target, 8080);
        assert_eq!(prepared.services[0].mounts[0].target, "/data");
        let mut changed = body.clone();
        changed["authored"]["global_domain"] = json!("changed.test");
        assert!(f.compile(&changed).is_err());
    }
    let Review::Authored(pin) = prepared.review else {
        panic!()
    };
    pin.assert_fresh(&f.candidate).unwrap();
    for key in ["run", "owner", "namespace", "planId"] {
        let mut foreign = mapping.clone();
        foreign["run"][key] = json!("other");
        fs::write(&path, foreign.to_string()).unwrap();
        assert!(f.compile(&body).is_err());
    }
    fs::write(&path, mapping.to_string()).unwrap();
    assert!(pin.assert_fresh(&f.candidate).is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(f.compile(&body).is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let mut resume = body.clone();
    resume["boot"] = json!("30000000-0000-4000-8000-000000000001");
    assert!(f.compile(&resume).is_err());
    mapping["run"]["direct"] = json!({"phase":"running","boot":resume["boot"]});
    fs::write(&path, mapping.to_string()).unwrap();
    assert!(f.compile(&resume).unwrap().is_some());
    assert!(f.compile(&body).is_err());
    assert!(!f.candidate.state_root.exists());
}
