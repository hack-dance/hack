use super::*;
use crate::provider::{NetworkIntent, Profile};
use serde_json::json;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

/// A candidate home with prepared SmolVM and engine trees under the executor's real pins,
/// a guest rootfs copy and a running-pool receipt. The provider process is synthetic: the
/// tree checks never consult it except as the witness key.
struct Home {
    directory: PathBuf,
    candidate: Candidate,
    owner: Owner,
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

fn tree(path: &Path, files: &[(&str, &[u8])]) {
    fs::create_dir_all(path).unwrap();
    for (name, bytes) in files {
        let file = path.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, bytes).unwrap();
    }
}

fn record(candidate: &Candidate, name: &str, version: &str, archive: &str, tree: &Path) {
    let path = candidate.state_root.join("providers").join(name);
    let _ = fs::remove_file(&path);
    state::write(
        &path,
        &artifact::Artifact {
            version: version.into(),
            archive_sha256: archive.into(),
            tree_sha256: artifact::rootfs_digest(tree, None).unwrap(),
        },
    )
    .unwrap();
}

fn process(pid: i32) -> identity::ProcessIdentity {
    identity::ProcessIdentity {
        linux_boot_id: None,
        linux_pid_ns_ino: None,
        linux_pidfs_ino: None,
        pid,
        start_micros: 1_700_000_000_000_000,
        uid: unsafe { libc::geteuid() },
        executable: PathBuf::from("/fixture/smolvm-bin"),
    }
}

impl Home {
    fn new(name: &str) -> Self {
        // The witness is accepted only on a qualified filesystem: this thread's tests report
        // APFS at the statfs boundary (set per thread, so tests do not interfere).
        tree_witness::fake_filesystem_type(Some("apfs"));
        let directory = crate::private_test_root(
            &std::env::temp_dir().canonicalize().unwrap(),
            &format!("hack-running-start-{name}"),
        );
        let candidate = Candidate::discover(&directory).unwrap();
        state::private_directory(&candidate.state_root.join("providers")).unwrap();
        state::private_directory(&root(&candidate)).unwrap();
        tree(
            &artifact::root(&candidate),
            &[("smolvm-bin", b"provider"), ("lib/libkrun.dylib", b"vmm")],
        );
        tree(
            &artifact::engine_root(&candidate),
            &[("dockerd", b"engine"), ("runc", b"runtime")],
        );
        record(
            &candidate,
            "smolvm.json",
            artifact::VERSION,
            artifact::ARCHIVE_SHA256,
            &artifact::root(&candidate),
        );
        record(
            &candidate,
            "docker.json",
            artifact::ENGINE_VERSION,
            artifact::ENGINE_SHA256,
            &artifact::engine_root(&candidate),
        );
        let mut owner: Owner = serde_json::from_value(json!({
            "version": 1, "checkout": "/fixture", "token": "fixture", "machine": "hack-fixture",
            "short_home": "/fixture-home", "created": true, "phase": "running",
            "process": process(4242), "storage": null, "overlay": null,
            "guest_boot_id": "11111111-1111-1111-1111-111111111111",
            "daemon_pid": null, "daemon_start": null, "rootfs_digest": null
        }))
        .unwrap();
        owner.checkout = candidate.checkout.clone();
        let rootfs = root(&candidate).join("rootfs");
        tree(
            &rootfs,
            &[
                ("sbin/init", b"init"),
                ("usr/local/bin/smolvm-agent", b"agent"),
            ],
        );
        let marker = rootfs_marker(&owner).unwrap();
        owner.rootfs_digest = Some(artifact::rootfs_digest(&rootfs, Some(&marker)).unwrap());
        Self {
            directory,
            candidate,
            owner,
        }
    }

    fn check(&self) -> Result<(), CandidateError> {
        let lease = state::Lock::acquire(&root(&self.candidate)).unwrap();
        verify_trees(&self.candidate, &self.owner, &lease, true)
    }

    fn check_read_only(&self) -> Result<(), CandidateError> {
        let lease = state::Lock::acquire(&root(&self.candidate)).unwrap();
        verify_trees(&self.candidate, &self.owner, &lease, false)
    }

    /// Content proofs the check ran: zero means the cheap witness path was taken.
    fn proofs(&self) -> Result<usize, CandidateError> {
        let before = tree_witness::content_proofs();
        self.check()?;
        Ok(tree_witness::content_proofs() - before)
    }

    fn witness_path(&self) -> PathBuf {
        self.candidate
            .state_root
            .join("run/smolvm/provider-trees.json")
    }

    /// Change an ordinary file's ctime without changing its bytes or mode.
    fn touch_smolvm(&self) {
        let binary = artifact::root(&self.candidate).join("smolvm-bin");
        let mode = fs::metadata(&binary).unwrap().permissions();
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&binary, mode).unwrap();
    }

    fn witness(&self) -> Option<tree_witness::Proven> {
        tree_witness::witnessed(
            &self.candidate,
            self.owner.process.as_ref().unwrap(),
            tree_witness::SMOLVM,
        )
    }

    /// Rewrite the SmolVM record's content anchor, as drift or a stale record would.
    fn rewrite_smolvm_anchor(&self) {
        let path = self.candidate.state_root.join("providers/smolvm.json");
        let mut artifact: artifact::Artifact = state::read(&path).unwrap();
        artifact.tree_sha256 = "0".repeat(64);
        fs::remove_file(&path).unwrap();
        state::write(&path, &artifact).unwrap();
    }
}

#[test]
fn a_running_pool_without_a_witness_proves_its_trees_by_content_and_records_one() {
    let home = Home::new("first");
    assert!(home.witness().is_none());
    // SmolVM, engine and rootfs are each proven by content once.
    assert_eq!(home.proofs().unwrap(), 3);
    assert_eq!(
        home.witness().unwrap().metadata,
        artifact::tree_metadata(&home.candidate, &artifact::SMOLVM).unwrap()
    );
    // Later commands of the same provider hash nothing.
    assert_eq!(home.proofs().unwrap(), 0);
    assert_eq!(home.proofs().unwrap(), 0);
}

#[test]
fn read_only_tree_verification_writes_no_witness() {
    let home = Home::new("read-only-no-witness");
    assert!(home.witness().is_none());
    assert!(!home.witness_path().exists());
    let before = tree_witness::content_proofs();
    home.check_read_only().unwrap();
    assert_eq!(tree_witness::content_proofs() - before, 3);
    assert!(home.witness().is_none());
    assert!(!home.witness_path().exists());
}

#[test]
fn a_witness_of_another_provider_process_is_never_trusted() {
    let mut home = Home::new("other-process");
    home.check().unwrap();
    // A new boot has another provider identity: every tree is proven by content again.
    home.owner.process = Some(process(4343));
    assert_eq!(home.proofs().unwrap(), 3);
}

#[test]
fn an_aliased_provider_tree_is_refused_before_its_metadata_walk() {
    let home = Home::new("aliased-tree");
    let tree = artifact::tree_root(&home.candidate, &artifact::SMOLVM);
    let moved = tree.with_extension("original");
    fs::rename(&tree, &moved).unwrap();
    // A FIFO in the target would fail the metadata walk with artifact_invalid. The
    // aliased-state boundary must refuse first, without visiting that target.
    let fifo =
        std::ffi::CString::new(moved.join("foreign").as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: a NUL-terminated pathname inside this fixture's private tree.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    std::os::unix::fs::symlink(&moved, &tree).unwrap();
    assert_eq!(home.check().unwrap_err().code, "aliased_state");
}

#[test]
fn a_rewritten_content_anchor_sends_the_tree_back_to_a_content_proof() {
    let home = Home::new("anchor");
    home.check().unwrap();
    home.rewrite_smolvm_anchor();
    assert_eq!(home.check().unwrap_err().code, "artifact_digest_mismatch");

    let mut home = Home::new("rootfs-anchor");
    home.check().unwrap();
    home.owner.rootfs_digest = Some("0".repeat(64));
    assert_eq!(home.check().unwrap_err().code, "artifact_digest_mismatch");
}

#[test]
fn a_changed_tree_file_is_caught_by_the_cheap_check_and_proven_by_content() {
    for (label, path) in [
        ("provider", PathBuf::from("lib/libkrun.dylib")),
        ("engine", PathBuf::from("runc")),
    ] {
        let home = Home::new("changed");
        home.check().unwrap();
        let root = if label == "provider" {
            artifact::root(&home.candidate)
        } else {
            artifact::engine_root(&home.candidate)
        };
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(root.join(&path), b"tampered").unwrap();
        assert_eq!(
            home.check().unwrap_err().code,
            "artifact_digest_mismatch",
            "{label}"
        );
    }
    let home = Home::new("rootfs-changed");
    home.check().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(
        root(&home.candidate).join("rootfs/usr/local/bin/smolvm-agent"),
        b"tampered",
    )
    .unwrap();
    assert_eq!(home.check().unwrap_err().code, "artifact_digest_mismatch");
}

#[test]
fn a_metadata_only_change_is_proven_again_and_refreshes_the_witness() {
    let home = Home::new("touched");
    home.check().unwrap();
    let before = home.witness().unwrap();
    let binary = artifact::root(&home.candidate).join("smolvm-bin");
    let mode = fs::metadata(&binary).unwrap().permissions();
    // Coarse ctime clocks need a tick for the change to be visible.
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(&binary, mode).unwrap();
    // Same bytes and mode, new ctime: only the SmolVM tree is proven again, and passes.
    assert_eq!(home.proofs().unwrap(), 1);
    let after = home.witness().unwrap();
    assert_ne!(after.metadata, before.metadata);
    assert_eq!(after.content, before.content);
    assert_eq!(home.proofs().unwrap(), 0);
}

#[test]
fn a_record_for_another_pin_is_refused_even_with_a_witness() {
    let home = Home::new("pin");
    home.check().unwrap();
    record(
        &home.candidate,
        "smolvm.json",
        "0.9.0",
        artifact::ARCHIVE_SHA256,
        &artifact::root(&home.candidate),
    );
    assert_eq!(home.check().unwrap_err().code, "provider_pin_changed");
}

#[test]
fn the_request_is_checked_against_the_receipt_the_fast_path_holds() {
    let home = Home::new("request");
    let none = StartRequest {
        bridges: super::super::super::bridge::Request::Exact(None),
        network: None,
        dependencies: super::super::super::dependency_socket::Request::Exact(None),
        project_share: None,
        amd64_emulation: false,
        own_run: None,
    };
    none.check(&home.owner, true).unwrap();
    // A pool that runs without x86_64 translation refuses a translation request, as the
    // general path does; a pool that runs with it accepts one.
    let translated = StartRequest {
        amd64_emulation: true,
        ..none
    };
    assert_eq!(
        translated.check(&home.owner, true).unwrap_err().code,
        "amd64_emulation_restart_required"
    );
    // The same receipt with its provider gone is named as an exited pool, not a running one.
    assert_eq!(
        translated.check(&home.owner, false).unwrap_err().code,
        "pool_process_exited"
    );
    let mut owner = home.owner.clone();
    owner.amd64_emulation = true;
    translated.check(&owner, true).unwrap();
    // A network intent other than the pool's is refused, never applied.
    let internet = NetworkIntent::Internet;
    let other_network = StartRequest {
        network: Some(&internet),
        ..none
    };
    assert!(other_network.check(&home.owner, true).is_err());
}

#[test]
fn only_a_running_created_pool_of_the_requested_profile_takes_the_fast_path() {
    let home = Home::new("select");
    // No receipt: the general path initializes a pool.
    assert!(
        select(&home.candidate, Profile::Development)
            .unwrap()
            .is_none()
    );
    let mut base = home.owner.clone();
    let disk = identity::DiskIdentity {
        device: 1,
        inode: 1,
        bytes: 4 * 1024 * 1024 * 1024,
        uuid: "00000000-0000-0000-0000-000000000000".into(),
    };
    base.storage = Some(disk.clone());
    base.overlay = Some(disk);
    assert!(eligible(&base, base.profile));
    type Change = fn(&mut Owner);
    let cases: [(&str, Change); 7] = [
        ("stopped", |owner| owner.phase = "stopped".into()),
        ("recovered-unclean", |owner| {
            owner.phase = "recovered-unclean".into()
        }),
        ("booting", |owner| owner.phase = "booting".into()),
        ("not created", |owner| owner.created = false),
        ("no provider", |owner| owner.process = None),
        ("no storage disk", |owner| owner.storage = None),
        ("no overlay disk", |owner| owner.overlay = None),
    ];
    for (label, change) in cases {
        let mut owner = base.clone();
        change(&mut owner);
        assert!(!eligible(&owner, owner.profile), "{label}");
    }
    // A running pool of another profile is the general path's profile conflict.
    base.profile = Profile::Development;
    assert!(!eligible(&base, Profile::Research));
}

/// The live-provider half of selection needs a real process identity (macOS).
#[cfg(target_os = "macos")]
mod live {
    use super::*;
    use std::fs::OpenOptions;
    use std::io::{Seek, SeekFrom, Write};
    use std::os::unix::fs::OpenOptionsExt;
    use std::process::{Child, Command};

    const GIB: u64 = 1024 * 1024 * 1024;

    struct Live {
        home: Home,
        child: Child,
        alias: PathBuf,
    }

    impl Drop for Live {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            if fs::read_link(&self.alias).ok() == Some(root(&self.home.candidate).join("home")) {
                let _ = fs::remove_file(&self.alias);
            }
        }
    }

    fn disk(path: &Path, gib: u64, tag: u8) {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .unwrap();
        file.set_len(gib * GIB).unwrap();
        file.seek(SeekFrom::Start(1080)).unwrap();
        file.write_all(&[0x53, 0xef]).unwrap();
        file.seek(SeekFrom::Start(1128)).unwrap();
        file.write_all(&[tag; 16]).unwrap();
    }

    fn running(name: &str) -> Live {
        let home = Home::new(name);
        let binary = artifact::root(&home.candidate).join("smolvm-bin");
        fs::remove_file(&binary).unwrap();
        crate::provider::test_executable::sleeping_executable(&binary);
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        let mut owner = Owner::create(
            &home.candidate,
            Profile::Development,
            None,
            NetworkIntent::Isolated,
        )
        .unwrap();
        let alias = owner.short_home.clone();
        let data = owner.real_data_dir(&home.candidate).unwrap();
        state::private_directory(&data).unwrap();
        disk(&data.join("storage.raw"), 32, 1);
        disk(&data.join("overlay.raw"), 10, 2);
        fs::write(data.join("name"), &owner.machine).unwrap();
        let child = Command::new(&binary).arg("120").spawn().unwrap();
        let observed = identity::observe(child.id() as i32).unwrap();
        fs::write(
            data.join("agent.pid"),
            format!("{}\n{}\n", observed.pid, observed.start_micros),
        )
        .unwrap();
        owner.process = Some(observed);
        owner.created = true;
        owner.phase = "running".into();
        owner.guest_boot_id = Some("11111111-1111-1111-1111-111111111111".into());
        owner.storage = Some(identity::disk(&data.join("storage.raw")).unwrap());
        owner.overlay = Some(identity::disk(&data.join("overlay.raw")).unwrap());
        owner.save(&home.candidate).unwrap();
        Live { home, child, alias }
    }

    #[test]
    fn a_live_owned_running_pool_takes_the_fast_path() {
        let live = running("live");
        let selected = select(&live.home.candidate, Profile::Development)
            .unwrap()
            .expect("running pool selected");
        assert_eq!(selected.owner, Owner::load(&live.home.candidate).unwrap());
    }

    #[test]
    fn a_running_pool_whose_provider_belongs_to_another_home_is_refused() {
        let live = running("another-home");
        let other = running("other-home");
        // This home's receipt names the other home's provider: same machine shape, wrong tree.
        let mut owner = Owner::load(&live.home.candidate).unwrap();
        owner.process = Owner::load(&other.home.candidate).unwrap().process;
        owner.save(&live.home.candidate).unwrap();
        assert!(select(&live.home.candidate, Profile::Development).is_err());
    }

    #[test]
    fn a_dead_provider_or_replaced_disk_is_refused() {
        let mut live = running("dead");
        let _ = live.child.kill();
        let _ = live.child.wait();
        assert!(select(&live.home.candidate, Profile::Development).is_err());

        let live = running("disk");
        let data = Owner::load(&live.home.candidate)
            .unwrap()
            .real_data_dir(&live.home.candidate)
            .unwrap();
        fs::remove_file(data.join("storage.raw")).unwrap();
        disk(&data.join("storage.raw"), 32, 9);
        assert!(select(&live.home.candidate, Profile::Development).is_err());
    }

    #[test]
    fn a_resumed_pool_changed_before_the_lease_is_refused() {
        let live = running("changed");
        let selected = select(&live.home.candidate, Profile::Development)
            .unwrap()
            .unwrap();
        let mut owner = Owner::load(&live.home.candidate).unwrap();
        owner.guest_boot_id = Some("22222222-2222-2222-2222-222222222222".into());
        owner.save(&live.home.candidate).unwrap();
        assert_eq!(
            resume(&live.home.candidate, selected, &no_request(), |_| Ok(()))
                .unwrap_err()
                .code,
            "runtime_changed"
        );
    }

    /// HACK-2477: a plain `runtime down` of a running pool with a live project run stops
    /// nothing and names the run. This fixture's live provider (a sleeping process) is the
    /// only one without a VM, so the refusal is checked here; the forced stop and `hack up`
    /// recovering after it are real-VM checks.
    #[test]
    fn runtime_down_refuses_a_live_run_and_stops_nothing() {
        let mut live = running("down-live");
        let candidate = &live.home.candidate;
        let run = "a".repeat(32);
        let receipt = candidate.state_root.join("run/graphs").join(&run);
        state::private_directory(&receipt).unwrap();
        state::write(
            &receipt.join("state.json"),
            &json!({ "phase": "ready-observed" }),
        )
        .unwrap();
        let owner = fs::read(root(candidate).join("owner.json")).unwrap();
        let refused = down(candidate, LiveRuns::Refuse).unwrap_err();
        assert_eq!(refused.code, "runtime_down_live_runs");
        assert_eq!(refused.refusals.as_ref().unwrap().live_runs, vec![run]);
        // Nothing changed: the receipt and the provider are as they were.
        assert_eq!(fs::read(root(candidate).join("owner.json")).unwrap(), owner);
        assert!(live.child.try_wait().unwrap().is_none());
        assert_eq!(status(candidate).unwrap().process_alive, Some(true));
        // A receipt that cannot be read refuses as well, naming nothing.
        state::private_directory(
            &candidate
                .state_root
                .join(format!("run/graphs/{}", "b".repeat(32))),
        )
        .unwrap();
        let refused = down(candidate, LiveRuns::Refuse).unwrap_err();
        assert_eq!(refused.code, "runtime_down_runs_unreadable");
        assert!(refused.refusals.is_none());
        assert!(live.child.try_wait().unwrap().is_none());
    }

    /// HACK-2477: a pool that does not really run is not refused, whatever its receipts
    /// say. A provider that died under a running pool (`process-exited`) and a down that
    /// stalled in `quiescing` get exactly the down a forced one gets, as before the
    /// refusal. In this fixture both stop at the replaced provider binary; on a real pool
    /// a dead provider stops at its identity check and a stalled quiesce resumes.
    #[test]
    fn runtime_down_does_not_refuse_a_dead_provider_or_a_stalled_stop() {
        fn live_receipt(candidate: &Candidate) {
            let receipt = candidate.state_root.join("run/graphs").join("c".repeat(32));
            state::private_directory(&receipt).unwrap();
            state::write(
                &receipt.join("state.json"),
                &json!({ "phase": "ready-observed" }),
            )
            .unwrap();
        }
        let mut dead = running("down-dead");
        let candidate = &dead.home.candidate;
        live_receipt(candidate);
        let _ = dead.child.kill();
        let _ = dead.child.wait();
        assert_eq!(status(candidate).unwrap().phase, "process-exited");
        let plain = down(candidate, LiveRuns::Refuse).unwrap_err();
        let forced = down(candidate, LiveRuns::Interrupt).unwrap_err();
        assert_ne!(plain.code, "runtime_down_live_runs");
        assert_eq!(plain.code, forced.code);

        let mut stalled = running("down-stalled");
        let candidate = &stalled.home.candidate;
        live_receipt(candidate);
        let mut owner = Owner::load(candidate).unwrap();
        owner.phase = "quiescing".into();
        owner.save(candidate).unwrap();
        let plain = down(candidate, LiveRuns::Refuse).unwrap_err();
        let forced = down(candidate, LiveRuns::Interrupt).unwrap_err();
        assert_ne!(plain.code, "runtime_down_live_runs");
        assert_eq!(plain.code, forced.code);
        assert!(stalled.child.try_wait().unwrap().is_none());
    }

    fn no_request() -> StartRequest<'static> {
        StartRequest {
            bridges: super::super::super::super::bridge::Request::Exact(None),
            network: None,
            dependencies: super::super::super::super::dependency_socket::Request::Exact(None),
            project_share: None,
            amd64_emulation: false,
            own_run: None,
        }
    }

    #[test]
    fn a_request_the_running_pool_cannot_serve_is_refused_under_the_lease() {
        let live = running("request");
        let selected = select(&live.home.candidate, Profile::Development)
            .unwrap()
            .unwrap();
        let request = StartRequest {
            amd64_emulation: true,
            ..no_request()
        };
        assert_eq!(
            resume(&live.home.candidate, selected, &request, |_| Ok(()))
                .unwrap_err()
                .code,
            "amd64_emulation_restart_required"
        );
    }

    #[test]
    fn warm_up_falls_back_when_provider_socket_is_non_socket_or_needs_mode_repair() {
        let mut live = running("warm-socket-audit");
        let candidate = &live.home.candidate;
        let mut owner = Owner::load(candidate).unwrap();
        let data = owner.real_data_dir(candidate).unwrap();

        // Replace the dummy child with one that holds storage.raw and overlay.raw open so
        // `disk_audit::verify` succeeds inside `audit_with(..., Repair::Observe, ...)`.
        let _ = live.child.kill();
        let _ = live.child.wait();
        let binary = super::super::binary(candidate);
        let storage_fd = fs::File::open(data.join("storage.raw")).unwrap();
        let overlay_fd = fs::File::open(data.join("overlay.raw")).unwrap();
        live.child = Command::new(&binary)
            .arg("120")
            .stdin(storage_fd)
            .stdout(overlay_fd)
            .spawn()
            .unwrap();
        let observed = identity::observe(live.child.id() as i32).unwrap();
        fs::write(
            data.join("agent.pid"),
            format!("{}\n{}\n", observed.pid, observed.start_micros),
        )
        .unwrap();
        owner.process = Some(observed);
        owner.save(candidate).unwrap();

        // Populate a valid audited provider DB and agent.config.json so `audit_with`
        // passes cleanly on the running pool before we perturb `docker.sock`.
        let db_path =
            root(candidate).join("home/Library/Application Support/smolvm/server/smolvm.db");
        fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let record = json!({
            "name": owner.machine,
            "labels": { "hack-local.owner": owner.token },
            "ssh_agent": false,
            "network": false,
            "ports": [],
            "docker_socket": true,
            "rosetta": false,
            "mounts": [[artifact::engine_root(candidate), "/opt/hack-engine", true]],
            "published_sockets": [],
            "staged_mounts": [],
            "remote_volumes": [],
            "init": [],
            "env": [],
            "entrypoint": [],
            "cmd": []
        });
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch("CREATE TABLE vms(name TEXT PRIMARY KEY, data BLOB NOT NULL)")
            .unwrap();
        conn.execute(
            "INSERT INTO vms VALUES (?1, ?2)",
            rusqlite::params![&owner.machine, serde_json::to_vec(&record).unwrap()],
        )
        .unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode=DELETE")
            .unwrap();
        drop(conn);
        fs::set_permissions(&db_path, fs::Permissions::from_mode(0o600)).unwrap();

        let agent_config = json!({
            "version": 1,
            "mounts": [{
                "source": artifact::engine_root(candidate),
                "target": "/opt/hack-engine",
                "read_only": true,
                "staged": false
            }],
            "ports": [],
            "resources": {
                "cpus": owner.profile.cpus(),
                "memory_mib": owner.profile.memory_mib(),
                "gpu": false,
                "cuda": false,
                "rosetta": false,
                "storage_gib": owner.profile.storage_gib(),
                "overlay_gib": owner.profile.overlay_gib(),
                "network": false
            },
            "forkable": false
        });
        fs::write(
            data.join("agent.config.json"),
            serde_json::to_vec(&agent_config).unwrap(),
        )
        .unwrap();

        let call_up_warm = || {
            up_warm(
                candidate,
                Profile::Development,
                super::super::super::super::SocketRequests::default(),
                Some(NetworkIntent::Isolated),
                None,
                super::super::super::super::prepared_start::Start::default(),
            )
            .unwrap()
        };

        // Without an existing operation.lock, warm probe falls back and never creates it.
        let lock_path = root(candidate).join("operation.lock");
        assert!(!lock_path.exists());
        assert!(matches!(call_up_warm(), WarmUpOutcome::NeedsFullUp));
        assert!(!lock_path.exists());

        // Create a real private docker.sock and verify Repair::Observe audit passes cleanly.
        let _seed_lock = state::Lock::acquire(&root(candidate)).unwrap();
        drop(_seed_lock);
        let docker_sock = data.join("docker.sock");
        // Bind via a short /tmp symlink so long test fixture roots stay under macOS SUN_LEN.
        let short_link = Path::new("/tmp").join(format!("hks-{}", std::process::id()));
        let _ = fs::remove_file(&short_link);
        std::os::unix::fs::symlink(&data, &short_link).unwrap();
        let listener =
            std::os::unix::net::UnixListener::bind(short_link.join("docker.sock")).unwrap();
        fs::remove_file(&short_link).unwrap();
        fs::set_permissions(&docker_sock, fs::Permissions::from_mode(0o700)).unwrap();
        let mut repaired = Vec::new();
        super::super::audit_with(
            candidate,
            &owner,
            super::super::Repair::Observe,
            &mut repaired,
        )
        .unwrap();
        assert!(repaired.is_empty());

        // Case 1: owned docker.sock needing mode repair (0777) -> Repair::Observe refuses
        // and leaves the mode untouched; up_warm falls back to NeedsFullUp without mutating it.
        fs::set_permissions(&docker_sock, fs::Permissions::from_mode(0o777)).unwrap();
        assert_eq!(
            super::super::audit_with(
                candidate,
                &owner,
                super::super::Repair::Observe,
                &mut repaired
            )
            .unwrap_err()
            .code,
            "bridge_socket_identity"
        );
        assert!(repaired.is_empty());
        assert!(matches!(call_up_warm(), WarmUpOutcome::NeedsFullUp));
        assert_eq!(
            fs::symlink_metadata(&docker_sock).unwrap().mode() & 0o777,
            0o777
        );

        // Case 2: docker.sock replaced by a regular file -> Repair::Observe refuses and up_warm falls back.
        drop(listener);
        fs::remove_file(&docker_sock).unwrap();
        fs::write(&docker_sock, b"not a socket").unwrap();
        assert_eq!(
            super::super::audit_with(
                candidate,
                &owner,
                super::super::Repair::Observe,
                &mut repaired
            )
            .unwrap_err()
            .code,
            "bridge_socket_identity"
        );
        assert!(matches!(call_up_warm(), WarmUpOutcome::NeedsFullUp));
    }
}

#[test]
fn off_a_qualified_filesystem_every_start_proves_by_content() {
    let home = Home::new("unqualified");
    for name in ["hfs", "msdos", "nfs"] {
        tree_witness::fake_filesystem_type(Some(name));
        assert_eq!(home.proofs().unwrap(), 3, "{name}");
        assert_eq!(home.proofs().unwrap(), 3, "{name}");
    }
    // Nothing is recorded where it would never be read.
    assert!(!home.witness_path().exists());
    // An unknown filesystem type counts as unqualified too.
    tree_witness::fake_filesystem_type(None);
    if !cfg!(target_os = "macos") {
        assert_eq!(home.proofs().unwrap(), 3);
    }
}

#[test]
fn a_witness_from_another_runtime_build_is_proven_again_once() {
    let home = Home::new("build");
    home.check().unwrap();
    let path = home.witness_path();
    let mut witness: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    witness["build"] = json!("5.0.0-previous+0.1.0:1:2:3:4.5:6.7");
    fs::remove_file(&path).unwrap();
    state::write(&path, &witness).unwrap();
    assert!(home.witness().is_none());
    assert_eq!(home.proofs().unwrap(), 3);
    assert_eq!(home.proofs().unwrap(), 0);
}

#[test]
fn a_fifo_at_the_witness_path_is_refused_without_blocking() {
    let home = Home::new("fifo");
    let path = home.witness_path();
    state::private_directory(path.parent().unwrap()).unwrap();
    let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: a NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let (sender, receiver) = std::sync::mpsc::channel();
    let directory = home.directory.clone();
    let owner = home.owner.clone();
    let worker = std::thread::spawn(move || {
        tree_witness::fake_filesystem_type(Some("apfs"));
        let candidate = Candidate::discover(&directory).unwrap();
        let lease = state::Lock::acquire(&root(&candidate)).unwrap();
        let before = tree_witness::content_proofs();
        let result = verify_trees(&candidate, &owner, &lease, true);
        let _ = sender.send((result, tree_witness::content_proofs() - before));
    });
    let (result, proofs) = receiver
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("a FIFO at the witness path must not block the start");
    // Receiving the result precedes the worker's local drops. Wait for its lease to
    // be released before the next check tries to acquire that same lock.
    worker.join().expect("witness check worker panicked");
    result.unwrap();
    // No usable witness: proven by content, and a regular witness replaces the FIFO.
    assert_eq!(proofs, 3);
    assert!(fs::symlink_metadata(&path).unwrap().is_file());
    assert_eq!(home.proofs().unwrap(), 0);
}

#[test]
fn an_interrupted_witness_write_keeps_the_committed_witness_and_is_recovered() {
    let home = Home::new("interrupted");
    home.check().unwrap();
    let committed = fs::read(home.witness_path()).unwrap();
    // A write interrupted before its rename leaves the temporary (and an older build's
    // fixed `.pending` name) behind; the committed witness is untouched.
    let directory = home.witness_path().parent().unwrap().to_path_buf();
    for leftover in ["provider-trees.json.tmp", "provider-trees.pending"] {
        fs::write(directory.join(leftover), b"{\"partial\":").unwrap();
        fs::set_permissions(directory.join(leftover), fs::Permissions::from_mode(0o600)).unwrap();
    }
    assert_eq!(fs::read(home.witness_path()).unwrap(), committed);
    assert_eq!(home.proofs().unwrap(), 0);
    // The next record under the lease removes the leftovers and publishes a new witness.
    home.touch_smolvm();
    assert_eq!(home.proofs().unwrap(), 1);
    assert_ne!(fs::read(home.witness_path()).unwrap(), committed);
    for leftover in ["provider-trees.json.tmp", "provider-trees.pending"] {
        assert!(!directory.join(leftover).exists(), "{leftover}");
    }
    assert_eq!(home.proofs().unwrap(), 0);
}
