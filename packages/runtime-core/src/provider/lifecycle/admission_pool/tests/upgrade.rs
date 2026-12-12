//! A real child and sparse disks, without a VM. The installer keeps the home in
//! the first version even when a later version launched the running provider.
use super::*;
use crate::provider::lifecycle::{provider_binary_for_owner, running_start, stop_silent_guest};
use serde_json::json;
use std::os::unix::fs::MetadataExt;

const FIRST: &str = "5.0.0-next.38";
const SECOND: &str = "5.0.0-next.39";

fn installed_pool(launch: &str) -> Pool {
    installed_home(FIRST, launch)
}

fn installed_home(first: &str, launch: &str) -> Pool {
    let root = private_directory();
    let versions = root.join("versions");
    let home = versions.join(first).join("native-home");
    state::private_directory(&home).unwrap();
    let mut candidate = Candidate::discover_installed(&home).unwrap();
    let active = versions.join("5.0.0-next.40/bundle");
    state::private_directory(&active).unwrap();
    candidate.executable = active.join("hack-native");
    fs::copy("/usr/bin/true", active.join("hack-vmm")).unwrap();
    let pool = Pool::launch(
        root.clone(),
        candidate,
        versions.join(launch).join("bundle"),
    );
    let channel = root.metadata().unwrap();
    state::write(
        &root.join(".channel.json"),
        &json!({
            "schema":"hack.prerelease-install/v2", "root":root, "uid":channel.uid(),
            "device":channel.dev(), "inode":channel.ino()
        }),
    )
    .unwrap();
    let home = home.metadata().unwrap();
    let mut installed = json!({});
    for version in [first, FIRST, SECOND] {
        if installed.get(version).is_some() {
            continue;
        }
        let directory = versions.join(version);
        state::private_directory(&directory.join("bundle")).unwrap();
        let binary = directory.join("bundle/hack-vmm");
        if version != launch {
            fs::copy("/usr/bin/true", &binary).unwrap();
        }
        let agent = directory.join("bundle/hack-vm-agent");
        fs::write(&agent, format!("agent-{version}")).unwrap();
        fs::set_permissions(&agent, fs::Permissions::from_mode(0o755)).unwrap();
        let mut receipt = json!({
            "schema":"hack.prerelease-version/v1",
            "metadata":{"schema":"hack.prerelease/v1","version":version,
                        "tag":format!("v{version}"),"platform":"darwin-arm64"},
            "checksums":{"hack-vmm":artifact::digest(&binary).unwrap(), "hack-vm-agent":artifact::digest(&agent).unwrap()},
            "homes":{"native-home":{"device":home.dev(), "inode":home.ino()}}
        });
        if version != first {
            receipt["schema"] = json!("hack.prerelease-version/v2");
            receipt["home_owner"] = json!(first);
        }
        let path = directory.join(".receipt.json");
        state::write(&path, &receipt).unwrap();
        let hash = artifact::digest(&path).unwrap();
        installed[version] = if version == first {
            json!(hash)
        } else {
            json!({"sha256":hash,"home_owner":first})
        };
    }
    state::write(
        &root.join(".selection.json"),
        &json!({
            "schema":"hack.prerelease-selection/v2","installed":installed,
            "selected":SECOND,"previous":first
        }),
    )
    .unwrap();
    pool
}

#[test]
fn retained_vmm_rejoins_and_stops_without_replacing_disks() {
    isolated("upgrade::stop_child");
}

#[test]
#[ignore = "isolated disk release check launched by retained_vmm_rejoins_and_stops_without_replacing_disks"]
fn stop_child() {
    for launch in [FIRST, SECOND] {
        let mut pool = installed_pool(launch);
        let candidate = &pool.candidate;
        let data = pool.data();
        fs::File::create(data.join("vm.lock")).unwrap();
        let storage = data.join("storage.raw");
        let mut file = OpenOptions::new().write(true).open(&storage).unwrap();
        file.write_all(b"retained").unwrap();
        drop(file);
        let receipt = root(candidate).join("owner.json");
        let before = fs::read(&receipt).unwrap();
        if launch == SECOND {
            state::private_directory(&candidate.state_root.join("run/graphs").join("a".repeat(32)))
                .unwrap();
        }
        let status = crate::provider::lifecycle::status(candidate).unwrap();
        assert_eq!(status.process_alive, Some(true));
        assert_eq!(status.pool_idle, Some(launch == FIRST));
        assert_ne!(
            crate::provider::lifecycle::provider_binary_for_offline_recovery(
                candidate,
                &pool.owner
            ),
            pool.owner.process.as_ref().unwrap().executable
        );
        assert!(
            running_start::select(candidate, Profile::Development)
                .unwrap()
                .is_some()
        );
        let selected = select(candidate, Profile::Development)
            .unwrap()
            .into_selection()
            .unwrap();
        selected.reverify(candidate).unwrap();
        assert_eq!(fs::read(&receipt).unwrap(), before);
        let mut next = pool.owner.clone();
        next.process = None;
        assert_eq!(
            provider_binary_for_owner(candidate, &next),
            candidate.executable.with_file_name("hack-vmm")
        );
        // The real provider is reaped by its parent while the stop waits for absence.
        std::thread::scope(|scope| {
            let child = pool.cleanup.child.as_mut().unwrap();
            let reaper = scope.spawn(|| {
                for _ in 0..120 {
                    if let Some(status) = child.try_wait().unwrap() {
                        return status;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                panic!("provider was not stopped");
            });
            stop_silent_guest(candidate, &mut pool.owner).unwrap();
            use std::os::unix::process::ExitStatusExt;
            assert_eq!(reaper.join().unwrap().signal(), Some(libc::SIGTERM));
        });
        assert_eq!(Owner::load(candidate).unwrap().phase, "recovered-unclean");
        verify_disks(candidate, &pool.owner).unwrap();
        let mut marker = [0; 8];
        std::io::Read::read_exact(&mut fs::File::open(storage).unwrap(), &mut marker).unwrap();
        assert_eq!(&marker, b"retained");
    }
}

/// A refusal during admission or at the stop boundary leaves the process,
/// owner and both disks alone.
fn refused(pool: &mut Pool) {
    let candidate = &pool.candidate;
    let receipt = root(candidate).join("owner.json");
    let before = fs::read(&receipt).unwrap();
    assert!(running_start::select(candidate, Profile::Development).is_err());
    assert!(select(candidate, Profile::Development).is_err());
    assert!(stop_silent_guest(candidate, &mut pool.owner).is_err());
    assert!(
        pool.cleanup
            .child
            .as_mut()
            .unwrap()
            .try_wait()
            .unwrap()
            .is_none()
    );
    assert_eq!(fs::read(receipt).unwrap(), before);
    verify_disks(candidate, &pool.owner).unwrap();
}

#[test]
fn retained_vmm_refuses_a_newer_launch_from_a_pinned_older_executor() {
    let mut pool = installed_pool(SECOND);
    let channel = pool.cleanup.directory.clone();
    // A long-lived launcher keeps its original executor after online selection
    // moves to SECOND and a new pool starts there.
    pool.candidate.executable = channel
        .join("versions")
        .join(FIRST)
        .join("bundle/hack-native");
    assert_eq!(
        verify_live(&pool.candidate, &pool.owner).unwrap_err().code,
        "process_identity_mismatch"
    );
    refused(&mut pool);
    pool.candidate.executable = channel.join("versions/unknown/bundle/hack-native");
    refused(&mut pool);

    // A separately built upgrade bundle has no installer version. It still
    // needs the complete channel and live process proof for the old provider.
    pool.candidate.executable = channel.join("manual/hack-native");
    verify_live(&pool.candidate, &pool.owner).unwrap();
    fs::remove_file(channel.join(".selection.json")).unwrap();
    refused(&mut pool);
}

#[test]
fn retained_vmm_requires_current_pid_start_uid_and_exact_path() {
    let mut pool = installed_pool(FIRST);
    let pid = pool.data().join("agent.pid");
    let original = fs::read(&pid).unwrap();
    let observed = pool.owner.process.clone().unwrap();
    fs::write(
        &pid,
        format!("{}\n{}\n", std::process::id(), observed.start_micros),
    )
    .unwrap();
    refused(&mut pool);
    let stale = format!("{}\n{}\n", observed.pid, observed.start_micros + 1);
    fs::write(&pid, &stale).unwrap();
    refused(&mut pool);
    // Even a matching owner and PID file cannot replace the kernel observation.
    pool.owner.process.as_mut().unwrap().start_micros += 1;
    pool.save();
    refused(&mut pool);
    fs::write(
        &pid,
        format!("{}\n{}\nextra\n", observed.pid, observed.start_micros),
    )
    .unwrap();
    pool.owner.process = Some(observed.clone());
    pool.save();
    refused(&mut pool);
    fs::write(&pid, original).unwrap();
    pool.owner.process.as_mut().unwrap().uid += 1;
    pool.save();
    refused(&mut pool);
    for path in [
        pool.cleanup.directory.join("other/bundle/hack-vmm"),
        observed.executable.with_file_name("../bundle/hack-vmm"),
        observed.executable.with_file_name("./hack-vmm"),
    ] {
        pool.owner.process = Some(identity::ProcessIdentity {
            executable: path,
            ..observed.clone()
        });
        pool.save();
        refused(&mut pool);
    }
    pool.owner.process = Some(observed);
    pool.save();
    verify_live(&pool.candidate, &pool.owner).unwrap();
}

#[test]
fn retained_vmm_rechecks_pins_home_and_binary_after_selection() {
    use std::os::unix::fs::symlink;
    let mut pool = installed_pool(SECOND);
    let selection = select(&pool.candidate, Profile::Development)
        .unwrap()
        .into_selection()
        .unwrap();
    let channel = pool.cleanup.directory.clone();
    let index = channel.join(".selection.json");
    let version = channel.join("versions").join(SECOND);
    let path = version.join(".receipt.json");
    let pin = fs::read(&index).unwrap();
    let bytes = fs::read(&path).unwrap();
    let binary = version.join("bundle/hack-vmm");
    let saved = version.join("saved");

    fs::rename(&index, &saved).unwrap();
    refused(&mut pool);
    fs::rename(&saved, &index).unwrap();
    let duplicate = format!(
        r#"{{"installed":{{}},{}"#,
        &std::str::from_utf8(&pin).unwrap()[1..]
    );
    fs::write(&index, duplicate).unwrap();
    refused(&mut pool);
    fs::write(&index, &pin).unwrap();
    fs::write(&path, [bytes.as_slice(), b" "].concat()).unwrap();
    refused(&mut pool);
    let mut receipt: Value = serde_json::from_slice(&bytes).unwrap();
    let mut installed: Value = serde_json::from_slice(&pin).unwrap();
    installed["installed"][SECOND]["home_owner"] = json!(SECOND);
    state::write(&index, &installed).unwrap();
    refused(&mut pool);
    installed["installed"][SECOND]["home_owner"] = json!(FIRST);
    let mut forged = receipt.clone();
    forged["checksums"]["hack-vmm"] = json!("0".repeat(64));
    state::write(&path, &forged).unwrap();
    installed["installed"][SECOND]["sha256"] = json!(artifact::digest(&path).unwrap());
    state::write(&index, &installed).unwrap();
    refused(&mut pool);
    receipt["homes"]["native-home"]["inode"] = json!(0);
    state::write(&path, &receipt).unwrap();
    installed["installed"][SECOND]["sha256"] = json!(artifact::digest(&path).unwrap());
    state::write(&index, &installed).unwrap();
    refused(&mut pool);
    fs::write(&path, bytes).unwrap();
    fs::write(&index, pin).unwrap();
    selection.reverify(&pool.candidate).unwrap();

    for target in [&path, &version.join("bundle"), &binary] {
        fs::rename(target, &saved).unwrap();
        symlink(&saved, target).unwrap();
        refused(&mut pool);
        fs::remove_file(target).unwrap();
        fs::rename(&saved, target).unwrap();
    }
    fs::hard_link(&binary, &saved).unwrap();
    refused(&mut pool);
    fs::remove_file(&saved).unwrap();
    selection.reverify(&pool.candidate).unwrap();
    fs::rename(&binary, &saved).unwrap();
    refused(&mut pool);
    fs::copy("/usr/bin/true", &binary).unwrap();
    assert!(selection.reverify(&pool.candidate).is_err());
    refused(&mut pool);
}

#[test]
fn retained_vmm_clean_stop_reserve_requires_the_same_proof() {
    let pool = stop_pool(installed_pool(FIRST));
    let selected = select(&pool.candidate, Profile::Development)
        .unwrap()
        .into_selection()
        .unwrap();
    assert!(selected.is_stopped());
    selected.reverify(&pool.candidate).unwrap();
    fs::remove_file(pool.cleanup.directory.join(".channel.json")).unwrap();
    assert!(selected.reverify(&pool.candidate).is_err());
    assert_eq!(
        stopped(&pool.candidate, &pool.owner),
        Err(StoppedRefusal::Foreign)
    );
}

#[test]
fn retained_vmm_cold_boot_selects_current_agent_without_rewriting_the_machine() {
    use crate::provider::lifecycle::boot_agent;
    let mut pool = stop_pool(installed_pool(FIRST));
    let versions = pool.cleanup.directory.join("versions");
    let old = versions.join(FIRST).join("bundle/hack-vm-agent");
    let new = versions.join(SECOND).join("bundle/hack-vm-agent");
    pool.candidate.executable = new.with_file_name("hack-native");
    let (machine, spec) = machine_record(&pool, &old);
    let before = fs::read(&machine).unwrap();
    let check = || boot_agent::verify(&pool.candidate, &pool.owner);
    let proof = check().unwrap();
    assert_eq!(Path::new(&proof.path), new);
    assert_eq!(proof.sha256, artifact::digest(&new).unwrap());
    assert_ne!(proof.sha256, artifact::digest(&old).unwrap());
    assert_eq!(proof.machine_sha256, artifact::digest(&machine).unwrap());
    for path in [&new, &old] {
        let agent = fs::read(path).unwrap();
        fs::write(path, b"changed").unwrap();
        assert!(check().is_err());
        fs::write(path, agent).unwrap();
        let saved = path.with_extension("saved");
        fs::rename(path, &saved).unwrap();
        std::os::unix::fs::symlink(&saved, path).unwrap();
        assert!(check().is_err());
        fs::remove_file(path).unwrap();
        fs::rename(saved, path).unwrap();
    }
    assert_eq!(fs::read(&machine).unwrap(), before);
    for field in [
        "agent",
        "storage_disk",
        "overlay_disk",
        "rootfs",
        "labels",
        "name",
    ] {
        let mut changed = spec.clone();
        changed[field] = json!(pool.cleanup.directory.join("other/hack-vm-agent"));
        state::write(&machine, &changed).unwrap();
        assert!(check().is_err(), "{field}");
    }
    state::write(&machine, &spec).unwrap();
    check().unwrap();
    verify_disks(&pool.candidate, &pool.owner).unwrap();

    // After quiescent rollback the creating bundle can be newer. Its agent
    // remains authenticated history, never an executable selected by the spec.
    let mut newer_spec = spec.clone();
    newer_spec["agent"] = json!(new);
    state::write(&machine, &newer_spec).unwrap();
    pool.candidate.executable = old.with_file_name("hack-native");
    let rollback = boot_agent::verify(&pool.candidate, &pool.owner).unwrap();
    assert_eq!(Path::new(&rollback.path), old);
    assert_eq!(rollback.sha256, artifact::digest(&old).unwrap());
    let saved = fs::read(&new).unwrap();
    fs::write(&new, b"changed").unwrap();
    assert!(boot_agent::verify(&pool.candidate, &pool.owner).is_err());
    fs::write(&new, saved).unwrap();
    state::write(&machine, &spec).unwrap();

    // A manual candidate over a managed home verifies its own manifest
    // instead of treating the original bundle as the boot target.
    let manual = pool.cleanup.directory.join("manual");
    state::private_directory(&manual).unwrap();
    pool.candidate.executable = manual.join("hack-native");
    fs::copy(new.with_file_name("hack-vmm"), manual.join("hack-vmm")).unwrap();
    let agent = manual.join("hack-vm-agent");
    fs::copy(&new, &agent).unwrap();
    let manifest = manual.join("SHA256SUMS");
    fs::write(&manifest, format!("{}  hack-vm-agent\n", proof.sha256)).unwrap();
    let check = || boot_agent::verify(&pool.candidate, &pool.owner);
    assert_eq!(create_agent(&pool).unwrap(), old);
    assert_eq!(Path::new(&check().unwrap().path), agent);
    fs::write(agent, b"tampered").unwrap();
    assert!(check().is_err());
    fs::remove_file(manifest).unwrap();
    assert!(check().is_err());
    assert_eq!(fs::read(&machine).unwrap(), before);

    // --runtime-only puts assets and their checksum file in a sibling tree.
    let sidecar = pool.cleanup.directory.join("manual.vmm");
    let native = sidecar.join("assets/native");
    state::private_directory(&native).unwrap();
    fs::rename(manual.join("hack-vmm"), native.join("hack-vmm")).unwrap();
    let agent = native.join("hack-vm-agent");
    fs::copy(&new, &agent).unwrap();
    let sums = sidecar.join("SHA256SUMS");
    assert!(check().is_err());
    fs::write(
        &sums,
        format!("{}  assets/native/hack-vm-agent\n", proof.sha256),
    )
    .unwrap();
    assert_eq!(Path::new(&check().unwrap().path), agent);
    assert_eq!(create_agent(&pool).unwrap(), old);
    fs::write(&agent, b"wrong").unwrap();
    assert!(check().is_err());
}

fn machine_record(pool: &Pool, old: &Path) -> (PathBuf, Value) {
    use crate::provider::config_audit;
    let machine = config_audit::hack_vmm_machine_path(&pool.candidate, &pool.owner.machine);
    state::private_directory(machine.parent().unwrap()).unwrap();
    let spec = json!({
        "name":pool.owner.machine,"labels":{"hack-local.owner":pool.owner.token},
        "agent":old,"rootfs":root(&pool.candidate).join("rootfs"),
        "storage_disk":pool.data().join("storage.raw"),"overlay_disk":pool.data().join("overlay.raw"),
        "volumes":[{"host_path":artifact::engine_root(&pool.candidate),"guest_path":"/opt/hack-engine","readonly":true}],
        "exposed_sockets":[{"guest_path":"/run/hack-local/docker.sock"}]
    });
    state::write(&machine, &spec).unwrap();
    (machine, spec)
}

// Exercise the real create argv shared by fresh pools and legacy migration.
// The published next.38 reader only knows machine.json.agent, never --boot-agent.
fn create_agent(pool: &Pool) -> Result<PathBuf, crate::CandidateError> {
    use crate::provider::lifecycle::{backend::hack_vmm_cli::HackVmmCli, pool_spec};
    let spec = pool_spec(&pool.candidate, &pool.owner, Profile::Development);
    let args = HackVmmCli::resolve(&pool.candidate, &pool.owner)?.create_arguments(&spec)?;
    let paths: Vec<_> = args
        .windows(2)
        .filter(|pair| pair[0] == "--agent")
        .collect();
    assert_eq!(paths.len(), 1);
    Ok(PathBuf::from(&paths[0][1]))
}

#[test]
fn retained_vmm_first_create_keeps_next_38_reader_compatible() {
    use crate::provider::lifecycle::boot_agent;
    let mut pool = stop_pool(installed_pool(FIRST));
    let versions = pool.cleanup.directory.join("versions");
    let old = versions.join(FIRST).join("bundle/hack-vm-agent");
    let new = versions.join(SECOND).join("bundle/hack-vm-agent");
    pool.candidate.executable = new.with_file_name("hack-native");
    let saved = create_agent(&pool).unwrap();
    let (machine, _) = machine_record(&pool, &saved);
    let original = fs::read(&machine).unwrap();
    for _ in 0..2 {
        let current = boot_agent::verify(&pool.candidate, &pool.owner).unwrap();
        assert_eq!(Path::new(&current.path), new);
        let legacy: Value = serde_json::from_slice(&fs::read(&machine).unwrap()).unwrap();
        let init = fs::read(legacy["agent"].as_str().unwrap()).unwrap();
        assert_eq!(
            init,
            fs::read(&old).unwrap(),
            "next.38 guest setup must recognize /init"
        );
        assert_ne!(init, fs::read(&new).unwrap());
        assert_eq!(fs::read(&machine).unwrap(), original);
        verify_disks(&pool.candidate, &pool.owner).unwrap();
    }
    assert_eq!(saved, old);
    for agent in [&old, &new] {
        let original = agent.with_extension("original");
        fs::rename(agent, &original).unwrap();
        assert!(create_agent(&pool).is_err());
        std::os::unix::fs::symlink(&original, agent).unwrap();
        assert!(create_agent(&pool).is_err());
        fs::remove_file(agent).unwrap();
        fs::write(agent, b"replacement").unwrap();
        fs::set_permissions(agent, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(create_agent(&pool).is_err());
        fs::rename(original, agent).unwrap();
        assert_eq!(create_agent(&pool).unwrap(), old);
    }
    fs::remove_file(versions.join(FIRST).join(".receipt.json")).unwrap();
    assert!(create_agent(&pool).is_err());
    assert_eq!(fs::read(&machine).unwrap(), original);
}

#[test]
fn retained_vmm_next_38_can_share_an_earlier_home() {
    let mut pool = stop_pool(installed_home("5.0.0-next.37", FIRST));
    let versions = pool.cleanup.directory.join("versions");
    pool.candidate.executable = versions.join(SECOND).join("bundle/hack-native");
    let old = versions.join(FIRST).join("bundle/hack-vm-agent");
    assert_eq!(create_agent(&pool).unwrap(), old);
    fs::remove_file(old).unwrap();
    assert!(create_agent(&pool).is_err());
}

#[test]
fn retained_vmm_stable_reinstall_requires_the_new_manifest_at_the_same_path() {
    use crate::provider::lifecycle::boot_agent;
    let mut pool = stop_pool(Pool::new());
    let dir = pool.cleanup.directory.join("assets/native");
    state::private_directory(&dir).unwrap();
    pool.candidate.channel = "installed-candidate";
    pool.candidate.executable = dir.join("hack-native");
    fs::copy("/usr/bin/true", dir.join("hack-vmm")).unwrap();
    let agent = dir.join("hack-vm-agent");
    let manifest = dir.join("SHA256SUMS");
    let (record, _) = machine_record(&pool, &agent);
    let before = fs::read(&record).unwrap();
    let check = || boot_agent::verify(&pool.candidate, &pool.owner);
    for bytes in ["first install", "replacement"] {
        let staged = dir.join("staged");
        fs::write(&staged, bytes).unwrap();
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o755)).unwrap();
        fs::rename(staged, &agent).unwrap();
        assert!(check().is_err(), "missing or stale checksum");
        let pin = artifact::digest(&agent).unwrap();
        let line = format!("{pin}  hack-vm-agent\n");
        fs::write(&manifest, line.repeat(2)).unwrap();
        assert!(check().is_err(), "ambiguous checksum");
        fs::write(&manifest, line).unwrap();
        assert_eq!(check().unwrap().sha256, pin);
        assert_eq!(create_agent(&pool).unwrap(), agent);
        assert_eq!(fs::read(&record).unwrap(), before);
    }
    fs::write(agent, b"changed").unwrap();
    assert!(check().is_err());
}

#[test]
fn retained_vmm_runtime_only_cannot_stop_an_unrelated_full_bundle() {
    let root = private_directory();
    let home = root.join("home");
    state::private_directory(&home).unwrap();
    let mut candidate = Candidate::discover_installed(&home).unwrap();
    let full = root.join("full");
    candidate.executable = full.join("hack-native");
    let mut pool = Pool::launch(root.clone(), candidate, full.clone());
    verify_live(&pool.candidate, &pool.owner).unwrap();
    let sibling = root.join("runtime.vmm/assets/native");
    state::private_directory(&sibling).unwrap();
    fs::copy(full.join("hack-vmm"), sibling.join("hack-vmm")).unwrap();
    pool.candidate.executable = root.join("runtime/hack-native");
    assert_eq!(
        provider_binary_for_owner(&pool.candidate, &pool.owner),
        sibling.join("hack-vmm")
    );
    assert_eq!(
        verify_live(&pool.candidate, &pool.owner).unwrap_err().code,
        "process_identity_mismatch"
    );
    refused(&mut pool);
    pool.candidate.executable = full.join("hack-native");
    verify_live(&pool.candidate, &pool.owner).unwrap();
}
