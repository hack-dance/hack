use super::super::root;
use super::*;

/// A pool whose receipt names no process, in `phase`, with no provider binary installed.
struct Pool {
    candidate: Candidate,
    checkout: std::path::PathBuf,
}

impl Pool {
    fn new(label: &str) -> Self {
        let checkout = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "hack-interrupted-{label}-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            crate::next_test_scratch()
        ));
        fs::create_dir(&checkout).unwrap();
        let candidate = Candidate::discover(&checkout).unwrap();
        state::private_directory(&root(&candidate)).unwrap();
        Self {
            candidate,
            checkout,
        }
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.checkout);
    }
}

#[test]
fn next36_interrupted_create_with_smolvm_db_recovers_on_down_and_up() {
    use std::os::unix::fs::PermissionsExt as _;

    struct ShortHomeCleanup(std::path::PathBuf);
    impl Drop for ShortHomeCleanup {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    let setup_next36_interrupted_home = |label: &str, extra_foreign: bool| {
        let pool = Pool::new(label);
        let mut owner = Owner::create_with_project_share(
            &pool.candidate,
            super::super::super::Profile::Development,
            None,
            super::super::super::NetworkIntent::Isolated,
            None,
            None,
        )
        .unwrap();
        let cleanup = ShortHomeCleanup(owner.short_home.clone());
        owner.created = false;
        owner.phase = "creating".into();
        owner.process = None;
        owner.save(&pool.candidate).unwrap();

        let db_path = super::super::smolvm_database_path(&pool.candidate);
        fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch("CREATE TABLE vms(name TEXT PRIMARY KEY, data BLOB NOT NULL)")
            .unwrap();
        conn.execute(
            "INSERT INTO vms VALUES (?1, ?2)",
            rusqlite::params![&owner.machine, b"{}".to_vec()],
        )
        .unwrap();
        if extra_foreign {
            conn.execute(
                "INSERT INTO vms VALUES (?1, ?2)",
                rusqlite::params!["foreign-vm", b"{}".to_vec()],
            )
            .unwrap();
        }
        drop(conn);
        (pool, owner, cleanup)
    };

    // 1. `down` recovers an interrupted next.36 create, deletes the verified legacy smolvm.db
    //    row, transitions to `initializing`, and is idempotent on repeat calls.
    let (down_pool, down_owner, _down_cleanup) =
        setup_next36_interrupted_home("next36-down", false);
    assert!(config_audit::machine_recorded(&down_pool.candidate, &down_owner).unwrap());
    let after_down =
        super::super::down(&down_pool.candidate, super::super::LiveRuns::Refuse).unwrap();
    assert_eq!(after_down.phase, "initializing");
    assert!(!config_audit::machine_recorded(&down_pool.candidate, &down_owner).unwrap());
    assert_eq!(
        Owner::load(&down_pool.candidate).unwrap().phase,
        "initializing"
    );
    let second_down =
        super::super::down(&down_pool.candidate, super::super::LiveRuns::Refuse).unwrap();
    assert_eq!(second_down.phase, "initializing");

    // 2. The `up` pre-create recovery path (`recover_interrupted_create_for_up`) recovers an
    //    interrupted next.36 home directly into `initializing` with `smolvm.db` cleared, ready
    //    for fresh `hack-vmm` creation with no manual cleanup.
    let (up_pool, mut up_owner, _up_cleanup) = setup_next36_interrupted_home("next36-up", false);
    assert!(config_audit::machine_recorded(&up_pool.candidate, &up_owner).unwrap());
    {
        let lock = state::Lock::acquire(&root(&up_pool.candidate)).unwrap();
        super::super::recover_interrupted_create_for_up(&up_pool.candidate, &mut up_owner, &lock)
            .unwrap();
    }
    assert_eq!(up_owner.phase, "initializing");
    assert!(!up_owner.created);
    assert!(!config_audit::machine_recorded(&up_pool.candidate, &up_owner).unwrap());
    assert_eq!(
        Owner::load(&up_pool.candidate).unwrap().phase,
        "initializing"
    );

    // 2b. Explicit `recover` recovers the interrupted next.36 home cleanly too.
    let (recover_pool, recover_owner, _recover_cleanup) =
        setup_next36_interrupted_home("next36-recover", false);
    assert!(config_audit::machine_recorded(&recover_pool.candidate, &recover_owner).unwrap());
    let recovered = super::super::recover(&recover_pool.candidate).unwrap();
    assert_eq!(recovered.phase, "initializing");
    assert!(!config_audit::machine_recorded(&recover_pool.candidate, &recover_owner).unwrap());
    assert!(!Owner::load(&recover_pool.candidate).unwrap().created);

    // 3. `HackVmmCli::delete_forced` also clears a legacy smolvm.db record when invoked
    //    directly against an upgraded Phase 3 home whose hack-vmm machine.json is absent.
    let (cli_pool, cli_owner, _cli_cleanup) = setup_next36_interrupted_home("next36-cli", false);
    let stub_vmm = cli_pool
        .candidate
        .state_root
        .join("providers/hack-vmm/bin/hack-vmm");
    fs::create_dir_all(stub_vmm.parent().unwrap()).unwrap();
    fs::write(&stub_vmm, b"#!/bin/sh\nexit 99\n").unwrap();
    fs::set_permissions(&stub_vmm, fs::Permissions::from_mode(0o700)).unwrap();
    SelectedLifecycleBackend::resolve(&cli_pool.candidate, &cli_owner)
        .unwrap()
        .delete_forced()
        .unwrap();
    assert!(!config_audit::machine_recorded(&cli_pool.candidate, &cli_owner).unwrap());

    // 4. A foreign record in smolvm.db still refuses on `down` without altering owner.json.
    let (foreign_pool, _, _foreign_cleanup) = setup_next36_interrupted_home("next36-foreign", true);
    let err =
        super::super::down(&foreign_pool.candidate, super::super::LiveRuns::Refuse).unwrap_err();
    assert_eq!(err.code, "unaudited_provider_config");
    assert_eq!(
        Owner::load(&foreign_pool.candidate).unwrap().phase,
        "creating"
    );

    // 5. Non-legacy (`hack-vmm`) interrupted creates (no `smolvm.db`) are NOT auto-recovered
    //    by `up` or `down`, preserving the modelled `recovery_required` gate until explicit
    //    `runtime recover`.
    let non_legacy_pool = Pool::new("non-legacy-creating");
    let mut non_legacy_owner = Owner::create_with_project_share(
        &non_legacy_pool.candidate,
        super::super::super::Profile::Development,
        None,
        super::super::super::NetworkIntent::Isolated,
        None,
        None,
    )
    .unwrap();
    let _non_legacy_cleanup = ShortHomeCleanup(non_legacy_owner.short_home.clone());
    non_legacy_owner.phase = "creating".into();
    non_legacy_owner.created = false;
    non_legacy_owner.process = None;
    {
        let lock = state::Lock::acquire(&root(&non_legacy_pool.candidate)).unwrap();
        non_legacy_owner.save(&non_legacy_pool.candidate).unwrap();
        super::super::recover_interrupted_create_for_up(
            &non_legacy_pool.candidate,
            &mut non_legacy_owner,
            &lock,
        )
        .unwrap();
    }
    assert_eq!(non_legacy_owner.phase, "creating");
    assert_eq!(
        Owner::load(&non_legacy_pool.candidate).unwrap().phase,
        "creating"
    );
    let down_err =
        super::super::down(&non_legacy_pool.candidate, super::super::LiveRuns::Refuse).unwrap_err();
    assert_ne!(down_err.code, "unaudited_provider_config");
    assert_eq!(
        Owner::load(&non_legacy_pool.candidate).unwrap().phase,
        "creating"
    );

    // 6. A second interrupted `hack-vmm` create AFTER successful legacy recovery (when the
    //    empty `smolvm.db` file still exists on disk without any `vms` row) must NOT be
    //    misclassified as legacy or auto-recovered by `up` or `down`.
    assert!(
        super::super::smolvm_database_path(&up_pool.candidate).is_file(),
        "legacy recovery leaves the emptied smolvm.db file on disk"
    );
    up_owner.phase = "creating".into();
    up_owner.created = false;
    up_owner.process = None;
    {
        let lock = state::Lock::acquire(&root(&up_pool.candidate)).unwrap();
        up_owner.save(&up_pool.candidate).unwrap();
        super::super::recover_interrupted_create_for_up(&up_pool.candidate, &mut up_owner, &lock)
            .unwrap();
    }
    assert_eq!(up_owner.phase, "creating");
    assert_eq!(Owner::load(&up_pool.candidate).unwrap().phase, "creating");
    let second_create_down_err =
        super::super::down(&up_pool.candidate, super::super::LiveRuns::Refuse).unwrap_err();
    assert_ne!(second_create_down_err.code, "unaudited_provider_config");
    assert_eq!(Owner::load(&up_pool.candidate).unwrap().phase, "creating");
    // Also the crash window after legacy row deletion but before owner.save: an empty
    // DB no longer permits automatic recovery, but explicit recovery must finish it.
    assert_eq!(
        super::super::recover(&up_pool.candidate).unwrap().phase,
        "initializing"
    );
}

#[test]
fn non_legacy_recovered_initializing_pool_down_succeeds_without_provider_verify() {
    struct ShortHomeCleanup(std::path::PathBuf);
    impl Drop for ShortHomeCleanup {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    // Non-legacy `hack-vmm` home (no `smolvm.db` and no prepared provider tree) left in
    // `creating` with no provider process: `down` must NOT auto-recover it.
    let pool = Pool::new("non-legacy-recover-down");
    let mut owner = Owner::create_with_project_share(
        &pool.candidate,
        super::super::super::Profile::Development,
        None,
        super::super::super::NetworkIntent::Isolated,
        None,
        None,
    )
    .unwrap();
    let _cleanup = ShortHomeCleanup(owner.short_home.clone());
    owner.phase = "creating".into();
    owner.created = false;
    owner.process = None;
    owner.save(&pool.candidate).unwrap();

    let err = super::super::down(&pool.candidate, super::super::LiveRuns::Refuse).unwrap_err();
    assert_ne!(err.code, "unaudited_provider_config");
    assert_eq!(Owner::load(&pool.candidate).unwrap().phase, "creating");

    // Explicit `runtime recover` moves the non-legacy pool to `initializing` (`!created`,
    // `process: None`). A subsequent `runtime down` must treat it as already stopped,
    // skipping `verify_for_stop` and `verify_live` (proven here because no provider tree is
    // installed) and returning `initializing`.
    let recovered = super::super::recover(&pool.candidate).unwrap();
    assert_eq!(recovered.phase, "initializing");
    let loaded = Owner::load(&pool.candidate).unwrap();
    assert_eq!(loaded.phase, "initializing");
    assert!(!loaded.created);
    assert!(loaded.process.is_none());

    let after_down = super::super::down(&pool.candidate, super::super::LiveRuns::Refuse).unwrap();
    assert_eq!(after_down.phase, "initializing");
    assert_eq!(Owner::load(&pool.candidate).unwrap().phase, "initializing");
}

#[test]
fn runtime_up_recovers_next36_creating_home_and_reaches_hack_vmm_create() {
    use std::os::unix::fs::PermissionsExt as _;

    struct TestHooksGuard;
    impl Drop for TestHooksGuard {
        fn drop(&mut self) {
            super::super::super::admission::set_test_admitted_development(false);
            super::super::super::network_tools::set_test_skip_verify(false);
            super::super::super::tree_witness::fake_filesystem_type(None);
        }
    }
    struct ShortHomeCleanup(std::path::PathBuf);
    impl Drop for ShortHomeCleanup {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    let _hooks = TestHooksGuard;
    super::super::super::admission::set_test_admitted_development(true);
    super::super::super::network_tools::set_test_skip_verify(true);
    super::super::super::tree_witness::fake_filesystem_type(Some("apfs"));

    let setup_home = |label: &str, with_legacy_row: bool, empty_db: bool| {
        let pool = Pool::new(label);
        let mut owner = Owner::create_with_project_share(
            &pool.candidate,
            super::super::super::Profile::Development,
            None,
            super::super::super::NetworkIntent::Isolated,
            None,
            None,
        )
        .unwrap();
        let cleanup = ShortHomeCleanup(owner.short_home.clone());
        owner.created = false;
        owner.phase = "creating".into();
        owner.process = None;
        owner.save(&pool.candidate).unwrap();

        // Seed prepared engine tree + receipt so `start_pool_observed` passes `ProveTrees`
        // and `leased_trees::recheck`.
        let engine_root = super::super::super::artifact::engine_root(&pool.candidate);
        fs::create_dir_all(&engine_root).unwrap();
        fs::write(engine_root.join("dockerd"), b"engine").unwrap();
        state::write(
            &pool.candidate.state_root.join("providers/docker.json"),
            &super::super::super::artifact::Artifact {
                version: super::super::super::artifact::ENGINE_VERSION.into(),
                archive_sha256: super::super::super::artifact::ENGINE_SHA256.into(),
                tree_sha256: super::super::super::artifact::rootfs_digest(&engine_root, None)
                    .unwrap(),
            },
        )
        .unwrap();

        // Seed `providers/hack-vmm/agent-rootfs` so `prepare_rootfs` succeeds.
        let agent_rootfs = pool
            .candidate
            .state_root
            .join("providers/hack-vmm/agent-rootfs");
        fs::create_dir_all(agent_rootfs.join("etc")).unwrap();
        fs::write(agent_rootfs.join("etc/os-release"), b"ID=alpine\n").unwrap();

        // Seed stub `libkrun` and stub `hack-vmm` answering preflight (`version`,
        // `inspect-abi`) and logging `machine create` invocations before failing cleanly so
        // no real VM starts.
        #[cfg(target_os = "macos")]
        let libkrun_name = "libkrun.dylib";
        #[cfg(not(target_os = "macos"))]
        let libkrun_name = "libkrun.so";
        let libkrun = pool
            .candidate
            .state_root
            .join("providers/hack-vmm/lib")
            .join(libkrun_name);
        fs::create_dir_all(libkrun.parent().unwrap()).unwrap();
        fs::write(&libkrun, b"stub-libkrun").unwrap();

        let create_log = pool.candidate.state_root.join("hack-vmm-create.log");
        let stub_vmm = pool
            .candidate
            .state_root
            .join("providers/hack-vmm/bin/hack-vmm");
        fs::create_dir_all(stub_vmm.parent().unwrap()).unwrap();
        // Reach machine creation with a complete local provider. The VMM stub
        // records the selected agent without booting a guest.
        let agent = stub_vmm.with_file_name("hack-vm-agent");
        fs::write(&agent, b"#!/bin/sh\nexit 70\n").unwrap();
        fs::set_permissions(&agent, fs::Permissions::from_mode(0o755)).unwrap();
        let script = format!(
            r#"#!/bin/sh
case "$1" in
  version)
printf '{{"name":"hack-vmm","version":"0.1.0","protocol_version":2}}\n'
;;
  inspect-abi)
printf '{{"library_path":"%s","required_present":2,"required_total":2,"optional_present":0,"optional_total":0,"all_required_present":true,"symbols":[{{"name":"krun_create_ctx","required":true,"present":true}},{{"name":"krun_start_enter","required":true,"present":true}}]}}\n' "$3"
;;
  machine)
printf '%s\n' "$@" >> '{}'
exit 42
;;
  *)
exit 64
;;
esac
"#,
            create_log.display()
        );
        fs::write(&stub_vmm, script).unwrap();
        fs::set_permissions(&stub_vmm, fs::Permissions::from_mode(0o700)).unwrap();

        if with_legacy_row || empty_db {
            let db_path = super::super::smolvm_database_path(&pool.candidate);
            fs::create_dir_all(db_path.parent().unwrap()).unwrap();
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch("CREATE TABLE vms(name TEXT PRIMARY KEY, data BLOB NOT NULL)")
                .unwrap();
            if with_legacy_row {
                conn.execute(
                    "INSERT INTO vms VALUES (?1, ?2)",
                    rusqlite::params![&owner.machine, b"{}".to_vec()],
                )
                .unwrap();
            }
        }

        (pool, owner, create_log, cleanup)
    };

    // 1. Real `provider::up` on a `next.36` home left in `creating` with a verified
    //    `smolvm.db` row runs through `start_pool_observed`, deletes the legacy row,
    //    transitions past the `recovery_required` gate, and invokes `hack-vmm machine create`.
    let (legacy_pool, legacy_owner, legacy_log, _legacy_cleanup) =
        setup_home("up-next36-creating", true, false);
    let err = crate::provider::up(&legacy_pool.candidate).unwrap_err();
    assert_ne!(
        err.code, "recovery_required",
        "legacy next.36 home must auto-recover on `runtime up`: {}",
        err.message
    );
    assert_eq!(err.code, "provider_command_failed", "{}", err.message);
    assert!(
        !config_audit::machine_recorded(&legacy_pool.candidate, &legacy_owner).unwrap(),
        "legacy smolvm.db row must be deleted during `runtime up`"
    );
    let logged = fs::read_to_string(&legacy_log).unwrap();
    let mut args = logged.lines();
    assert_eq!(args.next(), Some("machine"));
    assert_eq!(args.next(), Some("create"));
    let agent = legacy_pool
        .candidate
        .state_root
        .join("providers/hack-vmm/bin/hack-vm-agent");
    assert_eq!(args.find(|arg| *arg == "--agent"), Some("--agent"));
    assert_eq!(args.next(), Some(agent.to_str().unwrap()));
    assert!(!args.any(|arg| arg == "--agent"));

    // 2. Real `provider::up` on a non-legacy `hack-vmm` home left in `creating` (no
    //    `smolvm.db`) still refuses with `recovery_required` and never calls `machine create`.
    let (non_legacy_pool, _, non_legacy_log, _non_legacy_cleanup) =
        setup_home("up-non-legacy-creating", false, false);
    let err = crate::provider::up(&non_legacy_pool.candidate).unwrap_err();
    assert_eq!(err.code, "recovery_required", "{}", err.message);
    assert!(!non_legacy_log.exists());
    assert_eq!(
        Owner::load(&non_legacy_pool.candidate).unwrap().phase,
        "creating"
    );

    // 3. Real `provider::up` on an interrupted create with an emptied `smolvm.db` (no `vms`
    //    row, as left after an earlier legacy recovery) refuses with `recovery_required`.
    let (empty_db_pool, _, empty_db_log, _empty_db_cleanup) =
        setup_home("up-empty-db-creating", false, true);
    let err = crate::provider::up(&empty_db_pool.candidate).unwrap_err();
    assert_eq!(err.code, "recovery_required", "{}", err.message);
    assert!(!empty_db_log.exists());
    assert_eq!(
        Owner::load(&empty_db_pool.candidate).unwrap().phase,
        "creating"
    );
}

#[test]
fn incomplete_create_directory_recovery_removes_only_empty_owned_directory() {
    use std::os::unix::fs::symlink;
    for kind in ["empty", "partial", "symlink", "foreign-row"] {
        let pool = Pool::new(kind);
        let mut owner = Owner::create_with_project_share(
            &pool.candidate,
            crate::provider::Profile::Development,
            None,
            crate::provider::NetworkIntent::Isolated,
            None,
            None,
        )
        .unwrap();
        struct Alias(std::path::PathBuf);
        impl Drop for Alias {
            fn drop(&mut self) {
                let _ = fs::remove_file(&self.0);
            }
        }
        let _alias = Alias(owner.short_home.clone());
        if kind == "foreign-row" {
            let database = super::super::smolvm_database_path(&pool.candidate);
            fs::create_dir_all(database.parent().unwrap()).unwrap();
            let connection = rusqlite::Connection::open(&database).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE vms(name TEXT PRIMARY KEY, data BLOB NOT NULL);
                 INSERT INTO vms VALUES ('foreign-machine', X'7b7d');",
                )
                .unwrap();
        }
        owner.phase = "creating".into();
        owner.save(&pool.candidate).unwrap();
        let machine_dir = config_audit::hack_vmm_machine_path(&pool.candidate, &owner.machine)
            .parent()
            .unwrap()
            .to_owned();
        fs::create_dir_all(machine_dir.parent().unwrap()).unwrap();
        let foreign = pool.checkout.join("foreign");
        fs::create_dir(&foreign).unwrap();
        fs::write(foreign.join("sentinel"), b"preserve").unwrap();
        if kind == "symlink" {
            symlink(&foreign, &machine_dir).unwrap();
        } else {
            fs::create_dir(&machine_dir).unwrap();
            if kind == "partial" {
                fs::write(machine_dir.join("sentinel"), b"preserve").unwrap();
            }
        }
        let before = fs::read(root(&pool.candidate).join("owner.json")).unwrap();
        let result = super::super::recover(&pool.candidate);
        if kind == "empty" {
            assert_eq!(result.unwrap().phase, "initializing");
            assert!(!machine_dir.exists());
            assert_eq!(
                super::super::down(&pool.candidate, super::super::LiveRuns::Refuse)
                    .unwrap()
                    .phase,
                "initializing"
            );
        } else {
            assert_eq!(
                result.unwrap_err().code,
                if kind == "foreign-row" {
                    "unaudited_provider_config"
                } else if kind == "partial" {
                    "recovery_required"
                } else {
                    "provider_config_invalid"
                }
            );
            assert_eq!(
                fs::read(root(&pool.candidate).join("owner.json")).unwrap(),
                before
            );
            if kind == "foreign-row" {
                assert!(machine_dir.is_dir());
                assert_eq!(fs::read_dir(&machine_dir).unwrap().count(), 0);
            } else {
                assert_eq!(fs::read(machine_dir.join("sentinel")).unwrap(), b"preserve");
            }
        }
        assert_eq!(fs::read(foreign.join("sentinel")).unwrap(), b"preserve");
    }
}
