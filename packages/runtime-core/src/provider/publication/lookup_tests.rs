//! Exercise real registry writes, caching, racy-clock guards, ancestor checks,
//! and post-observation revalidation through the production cached lookup path.
use super::*;
use std::os::unix::fs::symlink;
use std::sync::mpsc::sync_channel;
use std::time::Duration;

struct Fixture {
    candidate: Candidate,
    live: Entry,
    sibling: Entry,
}

impl Fixture {
    fn new() -> Self {
        let base = crate::private_test_root(&std::env::temp_dir(), "hack-publication-lookup");
        Self::in_checkout(base)
    }

    fn in_checkout(base: PathBuf) -> Self {
        let candidate = Candidate::discover(&base).unwrap();
        let owner_token = "a".repeat(32);
        let smolvm_dir = candidate.state_root.join("run/smolvm");
        let home_dir = smolvm_dir.join("home");
        state::private_directory(&smolvm_dir).unwrap();
        state::private_directory(&home_dir).unwrap();
        let owner_json = serde_json::json!({
            "version": 1,
            "checkout": candidate.checkout,
            "token": owner_token,
            "machine": format!("hack-{}", &owner_token[..12]),
            "short_home": format!("{}/hkl-{}", state::SHORT_HOME_PARENT, &owner_token[..12]),
            "created": false,
            "phase": "stopped",
            "process": null,
            "storage": null,
            "overlay": null,
            "guest_boot_id": "boot-1",
            "daemon_pid": 1,
            "daemon_start": 1,
            "rootfs_digest": null,
            "clean_stop": {
                "guest_boot_id": "boot-1",
                "daemon_pid": 1,
                "daemon_start": 1,
            },
        });
        state::write(&smolvm_dir.join("owner.json"), &owner_json).unwrap();
        assert_eq!(
            state::Owner::load_for_hostname_lookup(&candidate)
                .unwrap()
                .token,
            owner_token
        );

        let mut live = Entry {
            owner: owner_token,
            run: "b".repeat(32),
            reservation: "c".repeat(32),
            slot: 0,
            port: 0,
            unix: true,
            hostnames: vec!["live.example.test".into()],
            token: "d".repeat(32),
            process: identity::ProcessIdentity {
                linux_boot_id: None,
                linux_pid_ns_ino: None,
                linux_pidfs_ino: None,
                pid: 4242,
                start_micros: 1,
                // SAFETY: geteuid has no preconditions.
                uid: unsafe { libc::geteuid() },
                executable: PathBuf::new(),
            },
            digest: "e".repeat(64),
            directory: Some((1, 2)),
            binary: Some(BinaryStage {
                device: 1,
                inode: 3,
                ready: true,
            }),
            reaped: None,
        };
        live.process.executable = directory(&live).join("publisher");
        let mut sibling = live.clone();
        sibling.run = "f".repeat(32);
        sibling.reservation = "0".repeat(32);
        sibling.slot = 1;
        sibling.hostnames = vec!["sibling.example.test".into()];
        sibling.process.executable = directory(&sibling).join("publisher");
        sibling.directory = None;
        sibling.binary = None;
        let fixture = Self {
            candidate,
            live,
            sibling,
        };
        save(&fixture.candidate, &fixture.committed()).unwrap();
        fixture
    }

    fn committed(&self) -> BTreeMap<String, Entry> {
        BTreeMap::from([(self.live.reservation.clone(), self.live.clone())])
    }

    fn claiming_sibling(&self) -> BTreeMap<String, Entry> {
        let mut entries = self.committed();
        entries.insert(self.sibling.reservation.clone(), self.sibling.clone());
        entries
    }

    fn lookup_with_cache(
        &self,
        name: &str,
        cache: &mut PublicationLookupCache,
        observe: impl FnOnce(&Entry) -> Result<(), CandidateError>,
    ) -> Result<serde_json::Value, CandidateError> {
        lookup_hostname_cached_inner(
            &self.candidate,
            name,
            cache,
            |entry, _| observe(entry),
            |_| Ok(()),
        )
    }

    fn lookup(
        &self,
        name: &str,
        observe: impl FnOnce(&Entry) -> Result<(), CandidateError>,
    ) -> Result<serde_json::Value, CandidateError> {
        let mut cache = PublicationLookupCache::new();
        self.lookup_with_cache(name, &mut cache, observe)
    }

    fn assert_live_lookup(&self) {
        let found = self
            .lookup(&self.live.hostnames[0], |_| Ok(()))
            .expect("sibling journal must not deny the live hostname");
        assert_eq!(found["reservation"], self.live.reservation);
        assert_eq!(found["run"], self.live.run);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.candidate.checkout);
    }
}

#[test]
fn legacy_journal_refusal_denies_live_route_but_committed_lookup_ignores_pending() {
    let fixture = Fixture::new();
    let entries = fixture.claiming_sibling();
    let c = &fixture.candidate;
    let _lease = state::Lock::acquire(&c.state_root.join("run/smolvm")).unwrap();
    // Leave the real pending file behind after syncing it, without committing.
    assert!(save_before_rename(c, &entries, &|| Err(error())).is_err());
    let pending = root(c).join("state.pending");
    let before = fs::read(&pending).unwrap();
    // The old lookup used this same settled-registry reader. The authority
    // converts publisher_intent to HTTP 403 before inspecting the publisher.
    assert_eq!(
        load(c, &fixture.live.owner).err().unwrap().code,
        "publisher_intent"
    );
    fixture.assert_live_lookup();
    assert!(
        fixture
            .lookup(&fixture.sibling.hostnames[0], |_| panic!(
                "pending claim was selected"
            ))
            .is_err()
    );
    assert_eq!(fs::read(pending).unwrap(), before);
}

#[test]
fn committed_lookup_checks_the_selected_claim_after_observation() {
    let fixture = Fixture::new();
    let name = &fixture.live.hostnames[0];
    let c = &fixture.candidate;
    let _lease = state::Lock::acquire(&c.state_root.join("run/smolvm")).unwrap();
    let entries = fixture.claiming_sibling();
    let found = fixture.lookup(name, |_| save(c, &entries)).unwrap();
    assert_eq!(found["reservation"], fixture.live.reservation);

    // Selected claim removed during observation must fail closed through the
    // production cached lookup path both when cold/racy and when warm/settled.
    let mut after = entries.clone();
    after.remove(&fixture.live.reservation);
    assert_eq!(
        fixture
            .lookup(name, |_| save(c, &after))
            .err()
            .unwrap()
            .code,
        "publication_changed"
    );

    // Repeat with a warm settled cache so removing the production post-observation
    // recheck is caught even on warm hits.
    save(c, &entries).unwrap();
    let mut warm_cache = PublicationLookupCache::new();
    warm_cache.advance_clock_past_racy_window();
    fixture
        .lookup_with_cache(name, &mut warm_cache, |_| Ok(()))
        .unwrap();
    assert_eq!(warm_cache.registry_misses, 1);
    let err = fixture
        .lookup_with_cache(name, &mut warm_cache, |_| save(c, &after))
        .unwrap_err();
    assert_eq!(err.code, "publication_changed");
    assert!(warm_cache.post_observation_rechecks >= 1);
}

#[test]
fn racy_same_tick_files_are_never_cached_or_trusted_to_skip_recheck() {
    let fixture = Fixture::new();
    let name = &fixture.live.hostnames[0];
    let mut cache = PublicationLookupCache::new();
    // Pin the lookup clock right at state.json's current mtime/ctime (same-tick
    // coarse-clock write within the 2-second racy window).
    let state_meta = fs::symlink_metadata(root(&fixture.candidate).join("state.json")).unwrap();
    let same_tick_nanos =
        FileFingerprint::timestamp_nanos(state_meta.ctime(), state_meta.ctime_nsec()).unwrap();
    cache.set_now_nanos_for_test(Some(same_tick_nanos));

    for expected_misses in [2u64, 4u64] {
        let found = fixture
            .lookup_with_cache(name, &mut cache, |_| Ok(()))
            .unwrap();
        assert_eq!(found["reservation"], fixture.live.reservation);
        assert_eq!(
            cache.registry_hits, 0,
            "racy state.json must never be served from cache"
        );
        // Each racy lookup reads state.json before observation AND re-reads it
        // after observation instead of trusting fingerprint equality.
        assert_eq!(cache.registry_misses, expected_misses);
        assert!(cache.post_observation_rechecks >= expected_misses / 2);
    }

    // Advance the clock strictly past the 2-second racy window: now state.json is
    // settled and can populate the cache and skip the redundant second read on hits.
    cache.set_now_nanos_for_test(Some(same_tick_nanos + RACY_WINDOW_NANOS + 1));
    fixture
        .lookup_with_cache(name, &mut cache, |_| Ok(()))
        .unwrap();
    let misses_after_populate = cache.registry_misses;
    let rechecks_after_populate = cache.post_observation_rechecks;
    fixture
        .lookup_with_cache(name, &mut cache, |_| Ok(()))
        .unwrap();
    // Lookup 1 populates state.json and re-hits it on the post-observation check
    // (because the clean-stopped absent-alias owner is never cached); lookup 2 hits
    // state.json on both initial and post-observation checks.
    assert_eq!(cache.registry_hits, 3);
    assert_eq!(cache.owner_hits, 0);
    assert_eq!(cache.registry_misses, misses_after_populate);
    assert!(cache.post_observation_rechecks > rechecks_after_populate);
}

#[cfg(target_os = "macos")]
#[test]
fn coarse_clock_staged_binary_never_uses_stale_cache() {
    let fixture = Fixture::new();
    let mut cache = PublicationLookupCache::new();

    // Same-tick staged binary must stay out of verified_binaries until settled.
    let mut binary_entry = fixture.live.clone();
    binary_entry.reservation = format!(
        "{:016x}{:016x}",
        u64::from(std::process::id()),
        system_now_nanos().unwrap_or(1) as u64
    );
    let payload = b"coarse-clock-staged-binary";
    binary_entry.digest = format!("{:x}", crate::Hex(Sha256::digest(payload)));
    let (bin_path, stage) = ensure_cached_binary(
        &fixture.candidate,
        &binary_entry.digest,
        payload,
        binary_entry.process.uid,
    )
    .unwrap();
    let pub_dir = directory(&binary_entry);
    fs::DirBuilder::new().mode(0o700).create(&pub_dir).unwrap();
    struct RemoveDirOnDrop(PathBuf);
    impl Drop for RemoveDirOnDrop {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = RemoveDirOnDrop(pub_dir.clone());
    let pub_meta = fs::symlink_metadata(&pub_dir).unwrap();
    binary_entry.process.executable = bin_path.clone();
    binary_entry.directory = Some((pub_meta.dev(), pub_meta.ino()));
    binary_entry.binary = Some(stage);

    let bin_meta = fs::symlink_metadata(&bin_path).unwrap();
    let bin_tick =
        FileFingerprint::timestamp_nanos(bin_meta.ctime(), bin_meta.ctime_nsec()).unwrap();
    cache.set_now_nanos_for_test(Some(bin_tick));
    verify_staged_binary_with_cache(&binary_entry, Some(&mut cache)).unwrap();
    verify_staged_binary_with_cache(&binary_entry, Some(&mut cache)).unwrap();
    assert_eq!(cache.binary_hash_hits, 0);
    assert_eq!(cache.binary_hash_misses, 2);

    cache.set_now_nanos_for_test(Some(bin_tick + RACY_WINDOW_NANOS + 1));
    verify_staged_binary_with_cache(&binary_entry, Some(&mut cache)).unwrap();
    verify_staged_binary_with_cache(&binary_entry, Some(&mut cache)).unwrap();
    assert_eq!(cache.binary_hash_hits, 1);
}

#[test]
fn clean_stopped_owner_pending_write_during_observation_refuses_with_missing_home() {
    let fixture = Fixture::new();
    let name = &fixture.live.hostnames[0];
    let mut cache = PublicationLookupCache::new();
    cache.advance_clock_past_racy_window();

    // Baseline succeeds with a settled clean-stopped owner and absent HOME alias,
    // and never caches the owner token because the alias exception must be
    // revalidated at the final boundary.
    fixture
        .lookup_with_cache(name, &mut cache, |_| Ok(()))
        .unwrap();
    assert_eq!(cache.owner_hits, 0);

    // A pending owner write appears during publisher observation while owner.json
    // and state.json remain unchanged: the final owner check MUST reload and refuse.
    let pending_path = fixture
        .candidate
        .state_root
        .join("run/smolvm/owner.pending");
    let rechecks_before = cache.post_observation_rechecks;
    let err = fixture
        .lookup_with_cache(name, &mut cache, |_| {
            fs::write(&pending_path, b"pending").unwrap();
            Ok(())
        })
        .unwrap_err();
    assert_eq!(err.code, "provider_home_missing");
    assert!(cache.post_observation_rechecks > rechecks_before);
}

#[cfg(target_os = "macos")]
#[test]
fn live_owner_alias_removed_during_observation_refuses_with_missing_home() {
    let base = crate::private_test_root(&std::env::temp_dir(), "hack-pub-live-alias");
    let candidate = Candidate::discover(&base).unwrap();
    let smolvm_dir = candidate.state_root.join("run/smolvm");
    let home_dir = smolvm_dir.join("home");
    state::private_directory(&smolvm_dir).unwrap();
    state::private_directory(&home_dir).unwrap();

    // Create the temporary alias exclusively so we never touch an existing
    // entry, retrying with a fresh random suffix on collision.
    let mut created: Option<(String, PathBuf, (u64, u64))> = None;
    for _ in 0..8 {
        let mut bytes = [0_u8; 6];
        File::open("/dev/urandom")
            .unwrap()
            .read_exact(&mut bytes)
            .unwrap();
        let unique: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let candidate_path = Path::new(state::SHORT_HOME_PARENT).join(format!("hkl-{unique}"));
        match symlink(&home_dir, &candidate_path) {
            Ok(()) => {
                let meta = fs::symlink_metadata(&candidate_path).unwrap();
                created = Some((unique, candidate_path, (meta.dev(), meta.ino())));
                break;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => panic!("failed to create test alias: {err}"),
        }
    }
    let (unique, short_home, alias_id) =
        created.expect("failed to allocate unique test short_home alias");
    let owner_token = format!("{unique}{}", "b".repeat(20));

    struct Cleanup {
        base: PathBuf,
        short_home: PathBuf,
        alias_id: (u64, u64),
    }
    impl Drop for Cleanup {
        fn drop(&mut self) {
            // Only remove short_home if it is still the exact symlink created
            // by this fixture (never an unrelated replacement).
            if let Ok(meta) = fs::symlink_metadata(&self.short_home)
                && meta.file_type().is_symlink()
                && (meta.dev(), meta.ino()) == self.alias_id
            {
                let _ = fs::remove_file(&self.short_home);
            }
            let _ = fs::remove_dir_all(&self.base);
        }
    }
    let _cleanup = Cleanup {
        base,
        short_home: short_home.clone(),
        alias_id,
    };
    let owner_json = serde_json::json!({
        "version": 1,
        "checkout": candidate.checkout,
        "token": owner_token,
        "machine": format!("hack-{}", &owner_token[..12]),
        "short_home": short_home,
        "created": true,
        "phase": "running",
        "process": null,
        "storage": null,
        "overlay": null,
        "guest_boot_id": "boot-1",
        "daemon_pid": 1,
        "daemon_start": 1,
        "rootfs_digest": null,
        "clean_stop": null,
    });
    state::write(&smolvm_dir.join("owner.json"), &owner_json).unwrap();
    let mut entry = Entry {
        owner: owner_token,
        run: "b".repeat(32),
        reservation: "c".repeat(32),
        slot: 0,
        port: 0,
        unix: true,
        hostnames: vec!["live-alias.example.test".into()],
        token: "d".repeat(32),
        process: identity::ProcessIdentity {
            linux_boot_id: None,
            linux_pid_ns_ino: None,
            linux_pidfs_ino: None,
            pid: 4242,
            start_micros: 1,
            // SAFETY: geteuid has no preconditions.
            uid: unsafe { libc::geteuid() },
            executable: PathBuf::new(),
        },
        digest: "e".repeat(64),
        directory: Some((1, 2)),
        binary: Some(BinaryStage {
            device: 1,
            inode: 3,
            ready: true,
        }),
        reaped: None,
    };
    entry.process.executable = directory(&entry).join("publisher");
    save(
        &candidate,
        &BTreeMap::from([(entry.reservation.clone(), entry.clone())]),
    )
    .unwrap();

    // Warm both owner and registry caches past the racy window.
    let mut cache = PublicationLookupCache::new();
    cache.advance_clock_past_racy_window();
    for _ in 0..2 {
        lookup_hostname_cached_inner(
            &candidate,
            "live-alias.example.test",
            &mut cache,
            |_, _| Ok(()),
            |_| Ok(()),
        )
        .unwrap();
    }
    assert_eq!(cache.owner_hits, 1);
    assert_eq!(cache.registry_hits, 1);

    // Removing the live owner's HOME alias during observation while owner.json and
    // state.json remain unchanged MUST fail the post-observation check with
    // provider_home_missing instead of serving the cached route.
    let rechecks_before = cache.post_observation_rechecks;
    let err = lookup_hostname_cached_inner(
        &candidate,
        "live-alias.example.test",
        &mut cache,
        |_, _| {
            fs::remove_file(&short_home).unwrap();
            Ok(())
        },
        |_| Ok(()),
    )
    .unwrap_err();
    assert_eq!(err.code, "provider_home_missing");
    assert!(cache.post_observation_rechecks > rechecks_before);
}

#[test]
fn warm_cached_lookup_refuses_aliased_ancestor_above_state_root() {
    let outer = crate::private_test_root(&std::env::temp_dir(), "hack-pub-ancestor");
    let inner = outer.join("inner");
    let checkout = inner.join("checkout");
    fs::create_dir_all(&checkout).unwrap();
    let fixture = Fixture::in_checkout(checkout);
    let name = &fixture.live.hostnames[0];

    // Warm the registry cache past the racy window.
    let mut cache = PublicationLookupCache::new();
    cache.advance_clock_past_racy_window();
    fixture
        .lookup_with_cache(name, &mut cache, |_| Ok(()))
        .unwrap();
    fixture
        .lookup_with_cache(name, &mut cache, |_| Ok(()))
        .unwrap();
    assert_eq!(cache.registry_hits, 3);

    // Rename an ancestor above state_root and replace it with a symlink to the
    // moved directory: every file inode and timestamp below state_root is unchanged,
    // yet warm lookup MUST revalidate ancestors and refuse with aliased_state.
    let moved = outer.join("moved");
    fs::rename(&inner, &moved).unwrap();
    symlink(&moved, &inner).unwrap();
    let err = fixture
        .lookup_with_cache(name, &mut cache, |_| Ok(()))
        .unwrap_err();
    assert_eq!(err.code, "aliased_state");

    // Clean up outer root explicitly (fixture's Drop sees the symlink).
    let _ = fs::remove_file(&inner);
    let _ = fs::remove_dir_all(&outer);
}

#[test]
fn live_hostname_lookup_survives_concurrent_sibling_publication_and_retirement() {
    const CYCLES: usize = 128;
    const LOOKUPS_PER_WINDOW: usize = 8;
    const WRITES_PER_CYCLE: usize = 3;
    let fixture = &Fixture::new();
    let absent = fixture.committed();
    let claimed = fixture.claiming_sibling();
    let mut staged = claimed.clone();
    staged
        .get_mut(&fixture.sibling.reservation)
        .unwrap()
        .directory = Some((1, 4));

    std::thread::scope(|scope| {
        let (pending_tx, pending_rx) = sync_channel(0);
        let (resume_tx, resume_rx) = sync_channel(0);
        scope.spawn(move || {
            for _ in 0..CYCLES {
                let c = &fixture.candidate;
                let _lease = state::Lock::acquire(&c.state_root.join("run/smolvm")).unwrap();
                for entries in [&claimed, &staged, &absent] {
                    save_before_rename(c, entries, &|| {
                        pending_tx.send(()).unwrap();
                        resume_rx.recv_timeout(Duration::from_secs(10)).unwrap();
                        Ok(())
                    })
                    .unwrap();
                }
            }
        });
        for _ in 0..CYCLES * WRITES_PER_CYCLE {
            pending_rx.recv_timeout(Duration::from_secs(10)).unwrap();
            for _ in 0..LOOKUPS_PER_WINDOW {
                fixture.assert_live_lookup();
            }
            resume_tx.send(()).unwrap();
            for _ in 0..LOOKUPS_PER_WINDOW {
                fixture.assert_live_lookup();
            }
        }
    });
    fixture.assert_live_lookup();
}
