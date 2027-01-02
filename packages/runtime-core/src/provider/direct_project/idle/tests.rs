use super::super::{Access, Enrollment, Scope};
use super::*;
use serde_json::json;
use std::os::unix::fs::{PermissionsExt, symlink};

struct Fixture {
    root: PathBuf,
    candidate: Candidate,
    project: PathBuf,
    stack: PathBuf,
}

fn private_file(path: &Path) {
    fs::File::create_new(path)
        .unwrap()
        .set_permissions(fs::Permissions::from_mode(0o600))
        .unwrap();
}

impl Fixture {
    fn new() -> Self {
        let root =
            crate::private_test_root(&std::env::temp_dir().canonicalize().unwrap(), "direct-idle");
        let home = root.join("home");
        state::private_directory(&home).unwrap();
        let candidate = Candidate::discover_installed(&home).unwrap();
        let mut f = Self {
            root,
            candidate,
            project: PathBuf::new(),
            stack: PathBuf::new(),
        };
        (f.project, f.stack) = f.enroll(1);
        f
    }
    fn enroll(&self, n: u32) -> (PathBuf, PathBuf) {
        let path = self.root.join(format!("project{n}"));
        state::private_directory(&path).unwrap();
        let scope = Scope {
            namespace: self.candidate.plan(&path).unwrap().namespace,
            project: path,
            run: format!("{n:032x}"),
            owner: format!("{n:x}").repeat(32),
            branch: None,
        };
        let mut project = Enrollment::open(&self.candidate, &scope, Access::Create).unwrap();
        project.owner.run = Some(scope.run.clone());
        project.owner.plan = Some(format!("{n:064x}"));
        project.owner.execution = Some(format!("{n:064x}"));
        project.owner.services = vec!["web".into()];
        project.save().unwrap();
        state::write(&project.root.join("images.json"),&json!({"token":scope.owner,"run":scope.run,"images":[format!("sha256:{n:064x}")],"disks":["disk"]})).unwrap();
        let stack = stacks_root(&self.candidate).join(&project.id);
        private_file(&stack.join(".stack.lock"));
        (project.root.clone(), stack)
    }
    fn clear(&self) -> bool {
        idle(&self.candidate, &[]).is_ok()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap()
    }
}

#[test]
fn direct_only_requires_every_project_to_have_stopped_and_keeps_the_original_receipts() {
    let f = Fixture::new();
    let (second, _) = f.enroll(2);
    let owner = second.join("owner.json");
    let previous = fs::read(&owner).unwrap();
    assert!(f.clear());
    assert!(
        !crate::provider::setup::inspect_home_quiescence(&f.candidate.checkout)
            .unwrap()
            .setup_only
    );
    assert_eq!(previous, fs::read(&owner).unwrap());
    for phase in ["running", "starting", "stopping", "unknown"] {
        let mut value: serde_json::Value = serde_json::from_slice(&previous).unwrap();
        value["phase"] = phase.into();
        state::write(&owner, &value).unwrap();
        assert!(!f.clear(), "{phase}");
    }
    fs::write(&owner, previous).unwrap();
    assert!(f.clear());
    fs::remove_file(second.join("images.json")).unwrap();
    assert!(!f.clear());
}

#[test]
fn transitioning_or_untracked_stacks_and_unknown_home_state_refuse_selection() {
    let f = Fixture::new();
    for (root, name) in [
        (&f.stack, "stack-state.json"),
        (&f.stack, "agent.sock"),
        (&f.stack, "admitted-manifest.json"),
        (&f.project, "owner.pending"),
        (&f.candidate.state_root, "unknown"),
        (&f.candidate.checkout, "other"),
        (&f.candidate.state_root.join("run"), "graphs"),
    ] {
        let path = root.join(name);
        private_file(&path);
        assert!(!f.clear(), "{name}");
        fs::remove_file(path).unwrap();
    }
    let extra = stacks_root(&f.candidate).join("d2222222222222222");
    state::private_directory(&extra).unwrap();
    assert!(!f.clear());
    fs::remove_dir(&extra).unwrap();
    assert!(f.clear());
    fs::remove_file(f.stack.join(".stack.lock")).unwrap();
    assert!(!f.clear());
    assert!(!f.stack.join(".stack.lock").exists());
}

#[test]
fn busy_replaced_and_aliased_locks_fail_closed() {
    let f = Fixture::new();
    let inventory = reclaim::inventory(&f.candidate, libc::LOCK_SH).unwrap();
    assert!(!f.clear());
    drop(inventory);
    let lock = state::Lock::acquire_existing(&f.project).unwrap();
    assert!(!f.clear());
    drop(lock);
    let mut held = Proof::default();
    held.visit(&f.stack).unwrap();
    held.lock(&f.stack, ".stack.lock").unwrap();
    assert!(!f.clear());
    let path = f.stack.join(".stack.lock");
    let saved = f.root.join("previous");
    fs::rename(&path, &saved).unwrap();
    private_file(&path);
    assert!(held.verify().is_err());
    drop(held);
    let mut late = Proof::default();
    late.lock(&f.stack, ".stack.lock").unwrap();
    fs::rename(&saved, &path).unwrap();
    late.visit(&f.stack).unwrap();
    assert!(late.verify().is_err());
    drop(late);
    private_file(&saved);
    assert!(f.clear());
    fs::remove_file(&path).unwrap();
    symlink(&saved, &path).unwrap();
    assert!(!f.clear());
}

#[test]
fn neither_active_finalization_nor_an_open_https_owner_is_idle() {
    let f = Fixture::new();
    let owner: serde_json::Value = state::read(&f.project.join("owner.json")).unwrap();
    let scope = "f".repeat(64);
    let run = owner["run"].as_str().unwrap();
    let path = f
        .candidate
        .state_root
        .join("frontend-finalization")
        .join(&scope)
        .join(run);
    state::private_directory(&path).unwrap();
    let token = json!({"version":2,"scope":scope,"namespace":owner["namespace"],"run":run,"owner":owner["token"],"planId":owner["plan"],"attempt":"a".repeat(32),"pid":42,"httpsPort":null});
    state::write(&path.join("active.json"), &token).unwrap();
    assert!(!f.clear());
    state::write(&path.join("completed.json"), &json!({})).unwrap();
    assert!(!f.clear());
    let mut invalid = token.clone();
    invalid["pid"] = 0.into();
    for name in ["active.json", "completed.json"] {
        state::write(&path.join(name), &invalid).unwrap();
    }
    assert!(!f.clear());
    state::write(&path.join("active.json"), &token).unwrap();
    state::write(&path.join("completed.json"), &token).unwrap();
    assert!(f.clear());
    state::private_directory(&f.candidate.checkout.join("native-https/shared-owner")).unwrap();
    assert!(!f.clear());
}

#[test]
fn validate_the_volume_identity_without_opening_or_replacing_its_contents() {
    use sha2::{Digest, Sha256};
    let f = Fixture::new();
    let volume = f
        .project
        .join(format!("volume-{:x}", crate::Hex(Sha256::digest(b"data"))));
    state::private_directory(&volume).unwrap();
    let marker = volume.join("saved");
    fs::write(&marker, b"marker").unwrap();
    let info = volume.metadata().unwrap();
    let receipt = f.project.join("owner.json");
    let mut owner: serde_json::Value = state::read(&receipt).unwrap();
    owner["volumes"]["data"] =
        json!({"directory":{"dev":info.dev(),"ino":info.ino()},"guest":{"uid":1000,"gid":1000}});
    state::write(&receipt, &owner).unwrap();
    assert!(f.clear());
    assert_eq!(fs::read(&marker).unwrap(), b"marker");
    fs::rename(&volume, f.root.join("retained")).unwrap();
    state::private_directory(&volume).unwrap();
    assert!(!f.clear());
    assert_eq!(fs::read(f.root.join("retained/saved")).unwrap(), b"marker");
}

#[test]
fn previously_selected_worker_must_exit_even_if_its_stack_receipt_is_gone() {
    let f = Fixture::new();
    // The Linux process-census image has no compiler. Keep the sleep
    // basename for multicall coreutils, as in the identity tests.
    let worker = f.root.join("sleep");
    #[cfg(target_os = "linux")]
    fs::copy("/bin/sleep", &worker).unwrap();
    #[cfg(not(target_os = "linux"))]
    crate::provider::test_executable::sleeping_executable(&worker);
    let workers = [worker.clone(), f.root.join("other/hack-vmm")];
    let mut child = std::process::Command::new(&worker)
        .arg("10")
        .spawn()
        .unwrap();
    let observed = idle(&f.candidate, &workers);
    let alive = child.try_wait().unwrap().is_none();
    if alive {
        child.kill().unwrap();
        child.wait().unwrap();
    }
    assert!(alive && observed.is_err());
    idle(&f.candidate, &workers).unwrap();
}

#[test]
fn require_the_exact_retired_https_lease_and_an_empty_route_ledger() {
    use crate::provider::{
        direct_project::routes,
        shared_https::{Configuration, LeaseRequest},
    };
    let f = Fixture::new();
    let receipt = f.project.join("owner.json");
    let mut owner: serde_json::Value = state::read(&receipt).unwrap();
    owner["https"] = true.into();
    state::write(&receipt, &owner).unwrap();
    // A prepared host does not acquire a lease for a project with no routes.
    assert!(f.clear());
    owner["routes"] = json!([{"service":"web","hostname":"test.hack","target":8000}]);
    state::write(&receipt, &owner).unwrap();
    assert!(!f.clear());
    let (pool, boot) = routes::binding(&f.candidate).unwrap();
    let ns = f.candidate.state_root.join("direct");
    for component in ["routes", "certificate-admission"] {
        let path = ns.join(component);
        state::private_directory(&path).unwrap();
        private_file(&path.join("operation.lock"));
    }
    let routes = ns.join("routes/state.json");
    state::write(&routes, &json!({})).unwrap();
    let budget = ns.join("certificate-admission/state.json");
    state::write(
        &budget,
        &json!({"version":1,"owner":pool,"limit":12,"names":[]}),
    )
    .unwrap();
    let generation = "4".repeat(32);
    let releases = f
        .candidate
        .checkout
        .join("native-https/released-leases")
        .join(&generation);
    state::private_directory(&releases).unwrap();
    let mut value = json!({
        "version":1, "ownerGeneration":generation,
        "binding":{
            "pool":{"kind":"direct","bootId":boot,"owner":pool},
            "runtime":{"home":f.candidate.checkout,"binary":f.root.join("hack-native")},
            "runtimeSha256":"1".repeat(64),
            "frontend":{"binary":f.root.join("hack-cli"), "sha256":"2".repeat(64)},
            "caddyBinary":f.root.join("caddy"),"caddySha256":"3".repeat(64),
            "httpsPort":18443, "certificateNameLimit":12,
        }
    });
    let config: Configuration = serde_json::from_value(value.clone()).unwrap();
    let lease = config
        .identify(&LeaseRequest {
            namespace: owner["namespace"].as_str().unwrap().into(),
            run: owner["run"].as_str().unwrap().into(),
            plan_id: owner["plan"].as_str().unwrap().into(),
            attempt: owner["token"].as_str().unwrap().into(),
        })
        .unwrap();
    let path = releases.join(format!("{}.json", lease.lease_id));
    let mut release =
        json!({"version":1,"identity":lease,"binding":config.binding,"finalOwner":true});
    state::write(&path, &release).unwrap();
    assert!(!f.clear());
    value["retired"] = true.into();
    state::write(&releases.join("owner-retired.json"), &value).unwrap();
    // Validate the lease itself on every platform. An installed HTTPS
    // switch also needs the macOS process check, which no other OS may skip.
    let valid_release = || {
        let (owner, _) = ownership::inventory_owner(&f.candidate, &f.project).unwrap();
        let owners = BTreeMap::from([(owner.namespace.clone(), owner)]);
        let mut outstanding = BTreeSet::from([lease.namespace.as_str()]);
        receipts::retired(
            &mut Proof::default(),
            releases.parent().unwrap(),
            generation.clone(),
            &f.candidate,
            &owners,
            &mut outstanding,
        )
        .is_ok()
            && outstanding.is_empty()
    };
    assert!(valid_release());
    assert_eq!(f.clear(), cfg!(target_os = "macos"));
    for (key, bad) in [
        ("finalOwner", json!(false)),
        ("identity", json!({})),
        ("version", json!(2)),
    ] {
        let original = release[key].take();
        release[key] = bad;
        state::write(&path, &release).unwrap();
        assert!(!valid_release());
        assert!(!f.clear());
        release[key] = original;
    }
    state::write(&path, &release).unwrap();
    fs::remove_file(&path).unwrap();
    for wrong_owner in [true, false] {
        let mut other = lease.request();
        if wrong_owner {
            other.attempt = "9".repeat(32);
        } else {
            other.run = "b".repeat(32);
        }
        let other = config.identify(&other).unwrap();
        let stale = releases.join(format!("{}.json", other.lease_id));
        release["identity"] = json!(other);
        state::write(&stale, &release).unwrap();
        assert!(!valid_release());
        assert!(!f.clear());
        fs::remove_file(&stale).unwrap();
    }
    release["identity"] = json!(lease);
    state::write(&path, &release).unwrap();
    assert!(valid_release());
    assert_eq!(f.clear(), cfg!(target_os = "macos"));
    state::write(&routes, &json!({"stale":{}})).unwrap();
    assert!(!f.clear());
    state::write(&routes, &json!({})).unwrap();
    state::write(
        &budget,
        &json!({"version":1,"owner":"0".repeat(32),"limit":12,"names":[]}),
    )
    .unwrap();
    assert!(!f.clear());
}

#[test]
fn dockerfile_outputs_require_idle_import_and_build_leases_and_complete_receipts() {
    let f = Fixture::new();
    let root = f.candidate.state_root.join("artifacts");
    let images = root.join("direct-images");
    let key = "c".repeat(64);
    let dir = root.join("direct-builds").join(&key);
    state::private_directory(&dir).unwrap();
    state::private_directory(&images).unwrap();
    let importer = state::Lock::acquire(&images).unwrap();
    let building = state::Lock::acquire(&dir).unwrap();
    let record = dir.join("image.json");
    let valid = json!({"key":key,"bases":"a".repeat(64),
        "config":format!("sha256:{}", "b".repeat(64)),
        "manifest":format!("sha256:{}", "d".repeat(64))});
    state::write(&record, &valid).unwrap();
    assert!(!f.clear());
    drop(importer);
    assert!(!f.clear());
    drop(building);
    assert!(f.clear());
    let importer = state::Lock::acquire_existing(&images).unwrap();
    assert!(!f.clear());
    drop(importer);
    fs::remove_file(&record).unwrap();
    assert!(!f.clear());
    state::write(&record, &json!({})).unwrap();
    assert!(!f.clear());
    state::write(&record, &valid).unwrap();
    assert!(f.clear());
    private_file(&dir.join("image.pending"));
    assert!(!f.clear());
}

#[test]
fn a_known_name_with_the_wrong_type_is_not_a_proof() {
    let f = Fixture::new();
    let fake = f.candidate.state_root.join("providers");
    private_file(&fake);
    assert!(!f.clear());
    fs::remove_file(fake).unwrap();
    state::private_directory(&f.stack.join("console.log")).unwrap();
    assert!(!f.clear());
}
