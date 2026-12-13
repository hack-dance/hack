//! Explicit stopped-pool policy extension. The journal owns both sides of the
//! provider/owner commit; ordinary startup cannot cross an unfinished update.
use super::{
    NetworkIntent, config_audit, identity, lifecycle, process,
    state::{self, Owner},
};
use crate::{Candidate, CandidateError, reject_aliased_state};
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

fn refused() -> CandidateError {
    CandidateError::new(
        "network_update",
        "Stopped network extension is incomplete or its owned inputs changed; repeat the same extension only after resolving ownership.",
    )
}
fn root(candidate: &Candidate) -> PathBuf {
    candidate.state_root.join("run/smolvm")
}
pub(super) fn database(candidate: &Candidate) -> PathBuf {
    #[cfg(target_os = "macos")]
    let relative = "home/Library/Application Support/smolvm/server/smolvm.db";
    #[cfg(not(target_os = "macos"))]
    let relative = "home/.local/share/smolvm/server/smolvm.db";
    root(candidate).join(relative)
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    version: u32,
    requested: Vec<String>,
    database_identity: (u64, u64),
    owner_before: Value,
    owner_after: Value,
    record_before: Value,
    record_after: Value,
}

pub(super) fn require_complete(candidate: &Candidate) -> Result<(), CandidateError> {
    for name in ["network-update.json", "network-update.pending"] {
        match fs::symlink_metadata(root(candidate).join(name)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(refused()),
        }
    }
    Ok(())
}
fn file_identity(path: &Path) -> Result<(u64, u64), CandidateError> {
    file_identity_with(path, refused)
}
/// Exact private file identity; `refused` names the calling update's closed code.
pub(super) fn file_identity_with(
    path: &Path,
    refused: fn() -> CandidateError,
) -> Result<(u64, u64), CandidateError> {
    let m = fs::symlink_metadata(path).map_err(|_| refused())?;
    if m.len() > 16 * 1024 * 1024
        || !m.is_file()
        || m.nlink() != 1
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o022 != 0
    {
        return Err(refused());
    }
    Ok((m.dev(), m.ino()))
}
fn stopped(candidate: &Candidate, owner: &Owner) -> Result<File, CandidateError> {
    stopped_with(candidate, owner, refused)
}
/// Prove a created pool is stopped and its provider released: no live retained process,
/// verified registry and disks, the provider VM lock held exclusively, and no disk handles.
/// The returned lock must be held through both commits of a stopped-pool update.
pub(super) fn stopped_with(
    candidate: &Candidate,
    owner: &Owner,
    refused: fn() -> CandidateError,
) -> Result<File, CandidateError> {
    let file_identity = |path: &Path| file_identity_with(path, refused);
    if ![
        "stopped",
        "stopped-before-engine",
        "stopped-after-engine-failure",
        "recovered-unclean",
        "failed-boot-stopped",
    ]
    .contains(&owner.phase.as_str())
        || !owner.created
        || owner.storage.is_none()
        || owner.overlay.is_none()
        || owner
            .process
            .as_ref()
            .map(|p| identity::alive(p.pid))
            .transpose()?
            .unwrap_or(true)
    {
        return Err(refused());
    }
    let retained = owner.process.as_ref().ok_or_else(refused)?;
    if lifecycle::recorded_process(candidate, owner)? != *retained {
        return Err(refused());
    }
    super::graph::verify_owner_registry(candidate, owner)?;
    lifecycle::verify_disks(candidate, owner)?;
    let directory = owner.real_data_dir(candidate)?;
    let path = directory.join("vm.lock");
    let expected = file_identity(&path)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
        .map_err(|_| refused())?;
    let m = lock.metadata().map_err(|_| refused())?;
    if (m.dev(), m.ino()) != expected {
        return Err(refused());
    }
    // SAFETY: the live owned file descriptor remains held through both commits.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(refused());
    }
    let handles = process::capture(
        process::clean_command(Path::new("/usr/sbin/lsof"))
            .args(["-n", "-P", "-t", "--"])
            .arg(directory.join("storage.raw"))
            .arg(directory.join("overlay.raw")),
        Duration::from_secs(5),
    )?;
    if handles.status.code() != Some(1) || !handles.stdout.is_empty() || !handles.stderr.is_empty()
    {
        return Err(refused());
    }
    Ok(lock)
}
fn merged(
    before: &NetworkIntent,
    requested: &[String],
    addresses: &[String],
) -> Result<NetworkIntent, CandidateError> {
    let NetworkIntent::ApprovedHosts { hosts, cidrs } = before else {
        return Err(refused());
    };
    let mut names: BTreeSet<_> = hosts.iter().cloned().collect();
    names.extend(requested.iter().cloned());
    let mut new_cidrs = cidrs.clone();
    for address in addresses {
        if !new_cidrs.contains(address) {
            new_cidrs.push(address.clone());
        }
    }
    let value = NetworkIntent::ApprovedHosts {
        hosts: names.into_iter().collect(),
        cidrs: new_cidrs,
    };
    value.validate()?;
    Ok(value)
}
fn resolve(hosts: &[String]) -> Result<Vec<String>, CandidateError> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut addresses = BTreeSet::new();
    for host in hosts {
        let budget = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_secs(5));
        if budget.is_zero() {
            return Err(refused());
        }
        let output = process::capture(
            process::clean_command(Path::new("/usr/bin/dscacheutil"))
                .args(["-q", "host", "-a", "name", host]),
            budget,
        )?;
        if !output.status.success() || output.stdout.len() >= 65536 || !output.stderr.is_empty() {
            return Err(refused());
        }
        let text = std::str::from_utf8(&output.stdout).map_err(|_| refused())?;
        let resolved = parse_addresses(text)?;
        addresses.extend(resolved);
    }
    Ok(addresses.into_iter().collect())
}
fn parse_addresses(text: &str) -> Result<Vec<String>, CandidateError> {
    let mut addresses = BTreeSet::new();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if !["ip_address", "ipv6_address"].contains(&key.trim()) {
            continue;
        }
        let ip: std::net::IpAddr = value.trim().parse().map_err(|_| refused())?;
        addresses.insert(format!("{ip}/{}", if ip.is_ipv4() { 32 } else { 128 }));
    }
    if addresses.is_empty() {
        return Err(refused());
    }
    let result: Vec<_> = addresses.into_iter().collect();
    NetworkIntent::ApprovedHosts {
        hosts: vec!["validation.example".into()],
        cidrs: result.clone(),
    }
    .validate()?;
    Ok(result)
}
fn owner_value(owner: &Owner) -> Result<Value, CandidateError> {
    serde_json::to_value(owner).map_err(|_| refused())
}
fn plan(
    owner: &Owner,
    record: Value,
    requested: Vec<String>,
    addresses: Vec<String>,
    database_identity: (u64, u64),
) -> Result<Journal, CandidateError> {
    let network = merged(&owner.network, &requested, &addresses)?;
    super::boot_budget::check_owner(owner)?;
    let mut owner_after = owner_value(owner)?;
    owner_after["network"] = serde_json::to_value(&network).map_err(|_| refused())?;
    let NetworkIntent::ApprovedHosts { hosts, cidrs } = &network else {
        return Err(refused());
    };
    let mut record_after = record.clone();
    record_after["dns_filter_hosts"] = json!(hosts);
    record_after["allowed_cidrs"] = json!(cidrs);
    Ok(Journal {
        version: 1,
        requested,
        database_identity,
        owner_before: owner_value(owner)?,
        owner_after,
        record_before: record,
        record_after,
    })
}
fn internet_plan(
    owner: &Owner,
    record: Value,
    database_identity: (u64, u64),
) -> Result<Journal, CandidateError> {
    super::boot_budget::check_owner(owner)?;
    let mut owner_after = owner_value(owner)?;
    owner_after["network"] = json!(NetworkIntent::Internet);
    let mut record_after = record.clone();
    record_after["network"] = json!(true);
    record_after["network_backend"] = json!("virtio-net");
    record_after["dns_filter_hosts"] = Value::Null;
    record_after["allowed_cidrs"] = Value::Null;
    Ok(Journal {
        version: 2,
        requested: vec![],
        database_identity,
        owner_before: owner_value(owner)?,
        owner_after,
        record_before: record,
        record_after,
    })
}
fn validate(j: &Journal) -> Result<(Owner, Owner), CandidateError> {
    let before: Owner = serde_json::from_value(j.owner_before.clone()).map_err(|_| refused())?;
    let after: Owner = serde_json::from_value(j.owner_after.clone()).map_err(|_| refused())?;
    let expected = if j.version == 2 && j.requested.is_empty() {
        internet_plan(&before, j.record_before.clone(), j.database_identity)?
    } else if j.version == 1 {
        NetworkIntent::approved_hosts(j.requested.clone())?;
        let NetworkIntent::ApprovedHosts { cidrs, .. } = &after.network else {
            return Err(refused());
        };
        plan(
            &before,
            j.record_before.clone(),
            j.requested.clone(),
            cidrs.clone(),
            j.database_identity,
        )?
    } else {
        return Err(refused());
    };
    if expected.owner_after != j.owner_after || expected.record_after != j.record_after {
        return Err(refused());
    }
    before.network.verify(&j.record_before)?;
    after.network.verify(&j.record_after)?;
    Ok((before, after))
}
fn validate_sides(j: &Journal, owner: &Value, record: &Value) -> Result<(), CandidateError> {
    if (owner != &j.owner_before && owner != &j.owner_after)
        || (record != &j.record_before && record != &j.record_after)
        || (j.owner_before != j.owner_after
            && owner == &j.owner_after
            && record == &j.record_before)
    {
        return Err(refused());
    }
    Ok(())
}
#[cfg(test)]
fn verify_record_process(owner: &Owner, record: &Value) -> Result<(), CandidateError> {
    verify_record_process_with(owner, record, refused)
}
pub(super) fn verify_record_process_with(
    owner: &Owner,
    record: &Value,
    refused: fn() -> CandidateError,
) -> Result<(), CandidateError> {
    let process = owner.process.as_ref().ok_or_else(refused)?;
    if record["pid"] != json!(process.pid)
        || record["pid_start_time"] != json!(process.start_micros)
    {
        return Err(refused());
    }
    Ok(())
}
#[cfg(test)]
fn apply_database(path: &Path, machine: &str, j: &Journal) -> Result<(), CandidateError> {
    apply_record(
        path,
        machine,
        j.database_identity,
        &j.record_before,
        &j.record_after,
        refused,
    )
}
pub(super) enum RecordStore {
    SmolVm(PathBuf),
    HackVmm(PathBuf),
}

impl RecordStore {
    pub(super) fn for_owner(candidate: &Candidate, owner: &Owner) -> Result<Self, CandidateError> {
        let hack_vmm_path = config_audit::hack_vmm_machine_path(candidate, &owner.machine);
        if hack_vmm_path.exists() {
            return Ok(Self::HackVmm(hack_vmm_path));
        }
        let legacy_db = database(candidate);
        if legacy_db.exists() {
            return Ok(Self::SmolVm(legacy_db));
        }
        Ok(Self::HackVmm(hack_vmm_path))
    }

    pub(super) fn path(&self) -> &Path {
        match self {
            Self::SmolVm(path) | Self::HackVmm(path) => path.as_path(),
        }
    }

    pub(super) fn read(&self, machine: &str) -> Result<Value, CandidateError> {
        match self {
            Self::SmolVm(path) => config_audit::read_database(path, machine),
            Self::HackVmm(path) => config_audit::read_hack_vmm_machine(path, machine),
        }
    }

    pub(super) fn verify_process(
        &self,
        owner: &Owner,
        record: &Value,
        refused: fn() -> CandidateError,
    ) -> Result<(), CandidateError> {
        match self {
            Self::SmolVm(_) => verify_record_process_with(owner, record, refused),
            // `stopped_with` already verified `lifecycle::recorded_process` against `state.json`.
            Self::HackVmm(_) => Ok(()),
        }
    }

    pub(super) fn apply(
        &self,
        machine: &str,
        database_identity: (u64, u64),
        record_before: &Value,
        record_after: &Value,
        refused: fn() -> CandidateError,
    ) -> Result<(), CandidateError> {
        match self {
            Self::SmolVm(path) => apply_record(
                path,
                machine,
                database_identity,
                record_before,
                record_after,
                refused,
            ),
            Self::HackVmm(path) => apply_hack_vmm_record(
                path,
                machine,
                database_identity,
                record_before,
                record_after,
                refused,
            ),
        }
    }
}

fn apply_hack_vmm_record(
    path: &Path,
    machine: &str,
    database_identity: (u64, u64),
    record_before: &Value,
    record_after: &Value,
    refused: fn() -> CandidateError,
) -> Result<(), CandidateError> {
    use std::io::Write;
    let mut raw = config_audit::read_hack_vmm_raw(path, machine).map_err(|_| refused())?;
    let current = config_audit::normalize_hack_vmm_record(&raw).map_err(|_| refused())?;
    if current == *record_after {
        return Ok(());
    }
    if current != *record_before {
        return Err(refused());
    }
    if file_identity_with(path, refused)? != database_identity {
        return Err(refused());
    }
    if record_before["mounts"] != record_after["mounts"] {
        let mounts = record_after["mounts"].as_array().ok_or_else(refused)?;
        let mut volumes = Vec::with_capacity(mounts.len());
        for (idx, item) in mounts.iter().enumerate() {
            let tuple = item.as_array().ok_or_else(refused)?;
            if tuple.len() != 3 {
                return Err(refused());
            }
            let host = tuple[0].as_str().ok_or_else(refused)?;
            let guest = tuple[1].as_str().ok_or_else(refused)?;
            let readonly = tuple[2].as_bool().ok_or_else(refused)?;
            volumes.push(json!({
                "tag": format!("share-{idx}"),
                "host_path": host,
                "guest_path": guest,
                "readonly": readonly,
            }));
        }
        raw["volumes"] = Value::Array(volumes);
    }
    if record_before["network"] != record_after["network"]
        || record_before["network_backend"] != record_after["network_backend"]
        || record_before["dns_filter_hosts"] != record_after["dns_filter_hosts"]
        || record_before["allowed_cidrs"] != record_after["allowed_cidrs"]
    {
        if record_after["network"] == json!(true)
            && record_after["network_backend"] == json!("virtio-net")
            && record_after["dns_filter_hosts"].is_null()
            && record_after["allowed_cidrs"].is_null()
        {
            raw["net_mode"] = json!("internet");
            raw["allow_hosts"] = json!([]);
            raw["allow_cidrs"] = json!([]);
        } else if record_after["network"] == json!(true)
            && record_after["network_backend"] == json!("virtio-net")
            && record_after["dns_filter_hosts"].is_array()
            && record_after["allowed_cidrs"].is_array()
        {
            raw["net_mode"] = json!("approved-hosts");
            raw["allow_hosts"] = record_after["dns_filter_hosts"].clone();
            raw["allow_cidrs"] = record_after["allowed_cidrs"].clone();
        } else {
            return Err(refused());
        }
    }
    let normalized_after = config_audit::normalize_hack_vmm_record(&raw).map_err(|_| refused())?;
    if normalized_after != *record_after {
        return Err(refused());
    }
    let bytes = serde_json::to_vec_pretty(&raw).map_err(|_| refused())?;
    if bytes.len() > 65536 {
        return Err(refused());
    }
    let parent = path.parent().ok_or_else(refused)?;
    let pending = parent.join("machine.json.pending");
    let _ = fs::remove_file(&pending);
    {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&pending)
            .map_err(|_| refused())?;
        file.write_all(&bytes).map_err(|_| refused())?;
        file.sync_all().map_err(|_| refused())?;
    }
    if file_identity_with(path, refused)? != database_identity {
        let _ = fs::remove_file(&pending);
        return Err(refused());
    }
    fs::rename(&pending, path).map_err(|_| {
        let _ = fs::remove_file(&pending);
        refused()
    })?;
    File::open(parent)
        .and_then(|f| f.sync_all())
        .map_err(|_| refused())?;
    Ok(())
}

/// Move this pool's single provider record from exactly `before` to exactly `after`
/// inside one immediate transaction. Repeating after a commit is a no-op; any other
/// record, row count or database replacement refuses without writes.
pub(super) fn apply_record(
    path: &Path,
    machine: &str,
    database_identity: (u64, u64),
    record_before: &Value,
    record_after: &Value,
    refused: fn() -> CandidateError,
) -> Result<(), CandidateError> {
    let file_identity = |path: &Path| file_identity_with(path, refused);
    if file_identity(path)? != database_identity {
        return Err(refused());
    }
    // Existing audited schema only. No CREATE, replacement, or unrelated row writes.
    let mut connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| refused())?;
    connection
        .busy_timeout(Duration::from_millis(200))
        .map_err(|_| refused())?;
    connection
        .pragma_update(None, "synchronous", "FULL")
        .map_err(|_| refused())?;
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| refused())?;
    let count: i64 = transaction
        .query_row("SELECT count(*) FROM vms", [], |r| r.get(0))
        .map_err(|_| refused())?;
    let bytes: Vec<u8> = transaction
        .query_row(
            "SELECT substr(data,1,65537) FROM vms WHERE name=?1",
            [machine],
            |r| r.get(0),
        )
        .map_err(|_| refused())?;
    if count != 1 || bytes.len() > 65536 {
        return Err(refused());
    }
    let current: Value = serde_json::from_slice(&bytes).map_err(|_| refused())?;
    if current != *record_before && current != *record_after {
        return Err(refused());
    }
    if file_identity(path)? != database_identity {
        return Err(refused());
    }
    if current == *record_before {
        let bytes = serde_json::to_vec(record_after).map_err(|_| refused())?;
        if bytes.len() > 65536 {
            return Err(refused());
        }
        let changed = transaction
            .execute(
                "UPDATE vms SET data=?1 WHERE name=?2",
                rusqlite::params![bytes, machine],
            )
            .map_err(|_| refused())?;
        if changed != 1 {
            return Err(refused());
        }
    }
    transaction.commit().map_err(|_| refused())?;
    if file_identity(path)? != database_identity {
        return Err(refused());
    }
    Ok(())
}
/// Extend an existing stopped approved-host pool without restarting or replacing disks.
/// Repeating the same request reconciles only the journal's exact before/after states.
pub fn extend_network(candidate: &Candidate, hosts: Vec<String>) -> Result<Value, CandidateError> {
    NetworkIntent::approved_hosts(hosts.clone())?;
    update_network(candidate, hosts, false)
}
/// Explicitly enable public internet on an exactly owned stopped pool. No boot,
/// disk replacement, inbound publication or application mutation is performed.
pub fn enable_internet(candidate: &Candidate) -> Result<Value, CandidateError> {
    update_network(candidate, vec![], true)
}
fn update_network(
    candidate: &Candidate,
    mut hosts: Vec<String>,
    internet: bool,
) -> Result<Value, CandidateError> {
    hosts.sort();
    reject_aliased_state(&root(candidate))?;
    let _lock = state::Lock::acquire(&root(candidate))?;
    // Stopped-pool updates never interleave: one journal owns the provider record at a time.
    super::share_update::require_complete(candidate)?;
    // Check the conservative network boot budget before restoring a released alias.
    super::boot_budget::check_owner(&Owner::load_for_alias_restore(candidate)?)?;
    // The update stages owner writes, which need the alias a clean stop released.
    lifecycle::restore_released_short_home(candidate)?;
    let owner = Owner::load(candidate)?;
    let _vm_lock = stopped(candidate, &owner)?;
    let path = root(candidate).join("network-update.json");
    let store = RecordStore::for_owner(candidate, &owner)?;
    let record = store.read(&owner.machine)?;
    store.verify_process(&owner, &record, refused)?;
    let j: Journal = match fs::symlink_metadata(&path) {
        Ok(_) => {
            file_identity(&path)?;
            state::read(&path)?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            require_complete(candidate)?;
            config_audit::verify_value(candidate, &owner, &record)?;
            let j = if internet {
                internet_plan(&owner, record.clone(), file_identity(store.path())?)?
            } else {
                let NetworkIntent::ApprovedHosts {
                    hosts: existing, ..
                } = &owner.network
                else {
                    return Err(refused());
                };
                let added: Vec<_> = hosts
                    .iter()
                    .filter(|h| !existing.contains(h))
                    .cloned()
                    .collect();
                plan(
                    &owner,
                    record.clone(),
                    hosts.clone(),
                    resolve(&added)?,
                    file_identity(store.path())?,
                )?
            };
            state::write(&path, &j)?;
            j
        }
        Err(_) => return Err(refused()),
    };
    let (before, after) = validate(&j)?;
    let current_owner = owner_value(&owner)?;
    if (j.version == 2) != internet
        || j.requested != hosts
        || (current_owner != j.owner_before && current_owner != j.owner_after)
        || (record != j.record_before && record != j.record_after)
    {
        return Err(refused());
    }
    validate_sides(&j, &current_owner, &record)?;
    config_audit::verify_value(candidate, &before, &j.record_before)?;
    config_audit::verify_value(candidate, &after, &j.record_after)?;
    if owner_value(&Owner::load(candidate)?)? != current_owner {
        return Err(refused());
    }
    lifecycle::verify_disks(candidate, &owner)?;
    store.apply(
        &owner.machine,
        j.database_identity,
        &j.record_before,
        &j.record_after,
        refused,
    )?;
    config_audit::verify_value(candidate, &after, &store.read(&owner.machine)?)?;
    lifecycle::verify_disks(candidate, &owner)?;
    // A fully written interrupted owner staging file is removable only if exact.
    let pending = root(candidate).join("owner.pending");
    match fs::symlink_metadata(&pending) {
        Ok(_) => {
            file_identity(&pending)?;
            let staged: Value = state::read(&pending)?;
            if staged != j.owner_after {
                return Err(refused());
            }
            fs::remove_file(&pending).map_err(|_| refused())?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(refused()),
    }
    if owner_value(&Owner::load(candidate)?)? != current_owner {
        return Err(refused());
    }
    if current_owner != j.owner_after {
        after.save(candidate)?;
    }
    config_audit::verify(candidate, &Owner::load(candidate)?)?;
    fs::remove_file(&path).map_err(|_| refused())?;
    File::open(root(candidate))
        .and_then(|f| f.sync_all())
        .map_err(|_| refused())?;
    Ok(
        json!({"kind":if internet {"network_internet_enabled"} else {"network_extended"}, "owner":owner.token, "machine":owner.machine, "network":after.network, "restarted":false, "disks_preserved":true}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Fixture {
        directory: PathBuf,
        db: PathBuf,
        journal: Journal,
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.directory);
        }
    }
    fn fixture() -> Fixture {
        // Parallel tests share this process, and macOS clocks are microsecond-grained.
        static NEXT_FIXTURE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let directory = std::env::temp_dir().join(format!(
            "network-update-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT_FIXTURE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        fs::create_dir(&directory).unwrap();
        let directory = fs::canonicalize(directory).unwrap();
        let db = directory.join("provider.db");
        let connection = Connection::open(&db).unwrap();
        connection
            .execute(
                "CREATE TABLE vms(name TEXT PRIMARY KEY, data BLOB NOT NULL)",
                [],
            )
            .unwrap();
        let record = json!({"name":"fixture", "network":true,"network_backend":"virtio-net",
            "allowed_cidrs":["1.1.1.1/32"],"dns_filter_hosts":["registry.example.com"],"unrelated":{"preserved":true}});
        connection
            .execute(
                "INSERT INTO vms VALUES('fixture', ?1)",
                [serde_json::to_vec(&record).unwrap()],
            )
            .unwrap();
        drop(connection);
        let owner: Owner = serde_json::from_value(json!({
            "version":1,"checkout":"/fixture","token":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","machine":"fixture",
            "short_home":"/fixture","created":true,"phase":"stopped","process":null,
            "storage":null,"overlay":null,"guest_boot_id":null,"daemon_pid":null,"daemon_start":null,"rootfs_digest":null,
            "network":{"approved-hosts":{"hosts":["registry.example.com"],"cidrs":["1.1.1.1/32"]}}
        })).unwrap();
        let journal = plan(
            &owner,
            record,
            vec!["packages.example.com".into()],
            vec!["8.8.8.8/32".into()],
            file_identity(&db).unwrap(),
        )
        .unwrap();
        Fixture {
            directory,
            db,
            journal,
        }
    }
    #[test]
    fn internet_transition_preserves_record_and_recovers_only_ordered_sides() {
        let f = fixture();
        let owner: Owner = serde_json::from_value(f.journal.owner_before.clone()).unwrap();
        let j = internet_plan(
            &owner,
            f.journal.record_before.clone(),
            f.journal.database_identity,
        )
        .unwrap();
        let (_, after) = validate(&j).unwrap();
        assert_eq!(after.network, NetworkIntent::Internet);
        assert_eq!(j.record_after["unrelated"], j.record_before["unrelated"]);
        assert!(j.record_after["allowed_cidrs"].is_null());
        assert!(j.record_after["dns_filter_hosts"].is_null());
        validate_sides(&j, &j.owner_before, &j.record_before).unwrap();
        apply_database(&f.db, "fixture", &j).unwrap();
        let record = config_audit::read_database(&f.db, "fixture").unwrap();
        assert_eq!(record, j.record_after);
        validate_sides(&j, &j.owner_before, &record).unwrap();
        validate_sides(&j, &j.owner_after, &record).unwrap();
        assert!(validate_sides(&j, &j.owner_after, &j.record_before).is_err());
        let mut changed = j;
        changed.owner_after["token"] = json!("foreign");
        assert!(validate(&changed).is_err());
    }
    #[test]
    fn interrupted_sides_resume_exact_transaction_and_preserve_other_fields() {
        let f = fixture();
        validate(&f.journal).unwrap();
        validate_sides(
            &f.journal,
            &f.journal.owner_before,
            &f.journal.record_before,
        )
        .unwrap();
        let path = f.directory.join("journal.json");
        state::write(&path, &f.journal).unwrap();
        let saved: Journal = state::read(&path).unwrap();
        apply_database(&f.db, "fixture", &saved).unwrap();
        let current = config_audit::read_database(&f.db, "fixture").unwrap();
        assert_eq!(current, saved.record_after);
        assert_eq!(current["unrelated"], saved.record_before["unrelated"]);
        validate_sides(&saved, &saved.owner_before, &current).unwrap();
        // Crash after database commit, then after owner commit: neither repeats an effect.
        apply_database(&f.db, "fixture", &saved).unwrap();
        validate_sides(&saved, &saved.owner_after, &current).unwrap();
        assert!(validate_sides(&saved, &saved.owner_after, &saved.record_before).is_err());
        let mut changed = saved.owner_before.clone();
        changed["phase"] = json!("running");
        assert!(validate_sides(&saved, &changed, &current).is_err());
    }
    #[test]
    fn foreign_record_extra_row_and_replaced_database_refuse_without_writes() {
        let f = fixture();
        let connection = Connection::open(&f.db).unwrap();
        let mut changed = f.journal.record_before.clone();
        changed["unrelated"] = json!(false);
        connection
            .execute(
                "UPDATE vms SET data=?1",
                [serde_json::to_vec(&changed).unwrap()],
            )
            .unwrap();
        assert!(apply_database(&f.db, "fixture", &f.journal).is_err());
        assert_eq!(
            config_audit::read_database(&f.db, "fixture").unwrap(),
            changed
        );
        connection
            .execute(
                "UPDATE vms SET data=?1",
                [serde_json::to_vec(&f.journal.record_before).unwrap()],
            )
            .unwrap();
        connection
            .execute("INSERT INTO vms VALUES('foreign', ?1)", [b"{}".as_slice()])
            .unwrap();
        assert!(apply_database(&f.db, "fixture", &f.journal).is_err());
        connection
            .execute("DELETE FROM vms WHERE name='foreign'", [])
            .unwrap();
        drop(connection);
        let replacement = f.directory.join("replacement.db");
        fs::copy(&f.db, &replacement).unwrap();
        fs::rename(&replacement, &f.db).unwrap();
        assert!(apply_database(&f.db, "fixture", &f.journal).is_err());
    }
    #[test]
    fn journal_cannot_change_other_owner_or_record_fields_or_remove_pins() {
        let mut f = fixture();
        f.journal.owner_after["machine"] = json!("foreign");
        assert!(validate(&f.journal).is_err());
        f.journal.owner_after["machine"] = json!("fixture");
        f.journal.record_after["unrelated"] = json!(false);
        assert!(validate(&f.journal).is_err());
        f.journal.record_after["unrelated"] = f.journal.record_before["unrelated"].clone();
        f.journal.owner_after["network"]["approved-hosts"]["cidrs"] = json!(["8.8.8.8/32"]);
        assert!(validate(&f.journal).is_err());
    }
    #[test]
    fn dns_parsing_refuses_empty_private_metadata_subnets_and_malformed_answers() {
        assert_eq!(parse_addresses("name: packages.example.com\nip_address: 8.8.8.8\nip_address: 8.8.8.8\nipv6_address: 2606:4700::6810:922\n").unwrap().len(), 2);
        for text in [
            "",
            "name: empty.example",
            "ip_address: 127.0.0.1",
            "ip_address: 169.254.169.254",
            "ip_address: 10.0.0.1",
            "ipv6_address: ::1",
            "ipv6_address: fc00::1",
            "ip_address: 8.8.8.0/24",
            "ip_address: broken",
        ] {
            assert!(parse_addresses(text).is_err());
        }
    }
    #[test]
    fn only_approved_hosts_can_extend_and_duplicates_refuse() {
        assert!(
            merged(
                &NetworkIntent::Isolated,
                &["packages.example.com".into()],
                &["8.8.8.8/32".into()]
            )
            .is_err()
        );
        assert!(NetworkIntent::approved_hosts(vec!["packages.example.com".into(); 2]).is_err());
        let f = fixture();
        let (before, _) = validate(&f.journal).unwrap();
        let no_change = merged(&before.network, &["registry.example.com".into()], &[]).unwrap();
        assert_eq!(no_change, before.network);
    }
    #[test]
    fn unfinished_or_aliased_journal_fences_startup() {
        let f = fixture();
        let mut candidate = Candidate::discover(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
        candidate.state_root = f.directory.clone();
        fs::create_dir_all(root(&candidate)).unwrap();
        require_complete(&candidate).unwrap();
        for name in ["network-update.json", "network-update.pending"] {
            let path = root(&candidate).join(name);
            fs::write(&path, b"incomplete").unwrap();
            assert!(require_complete(&candidate).is_err());
            fs::remove_file(&path).unwrap();
            std::os::unix::fs::symlink("missing", &path).unwrap();
            assert!(require_complete(&candidate).is_err());
            fs::remove_file(path).unwrap();
        }
    }
    #[test]
    fn database_process_must_match_retained_identity_even_when_state_is_running() {
        let f = fixture();
        let (mut owner, _) = validate(&f.journal).unwrap();
        owner.process = Some(identity::ProcessIdentity {
            linux_boot_id: None,
            linux_pid_ns_ino: None,
            linux_pidfs_ino: None,
            pid: 123,
            start_micros: 456,
            uid: 0,
            executable: "/fixture".into(),
        });
        let mut record = json!({"state":"running", "pid":123,"pid_start_time":456});
        verify_record_process(&owner, &record).unwrap();
        record["pid_start_time"] = json!(457);
        assert!(verify_record_process(&owner, &record).is_err());
        record["pid_start_time"] = json!(456);
        record["pid"] = Value::Null;
        assert!(verify_record_process(&owner, &record).is_err());
    }
    #[test]
    fn running_or_missing_process_and_live_retained_process_refuse_before_effects() {
        let f = fixture();
        let candidate = Candidate::discover(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
        let (mut owner, _) = validate(&f.journal).unwrap();
        let disk = identity::DiskIdentity {
            device: 1,
            inode: 1,
            bytes: 1,
            uuid: "fixture".into(),
        };
        owner.storage = Some(disk.clone());
        owner.overlay = Some(disk);
        assert!(stopped(&candidate, &owner).is_err());
        owner.process = Some(identity::ProcessIdentity {
            linux_boot_id: None,
            linux_pid_ns_ino: None,
            linux_pidfs_ino: None,
            pid: std::process::id() as i32,
            start_micros: 1,
            uid: 0,
            executable: "/fixture".into(),
        });
        assert!(stopped(&candidate, &owner).is_err());
        owner.phase = "running".into();
        assert!(stopped(&candidate, &owner).is_err());
        assert_eq!(
            config_audit::read_database(&f.db, "fixture").unwrap(),
            f.journal.record_before
        );
    }

    #[test]
    fn hack_vmm_record_updates_mounts_and_network_atomically_and_idempotently() {
        // The record audit refuses aliased state, and macOS temp_dir() is under the
        // /var -> /private/var symlink, so build the fixture under the resolved directory.
        let dir = fs::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!(
                "hack-vmm-record-update-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
        std::os::unix::fs::DirBuilderExt::mode(fs::DirBuilder::new().recursive(true), 0o700)
            .create(&dir)
            .unwrap();
        let path = dir.join("machine.json");
        let initial = json!({
            "name": "fixture",
            "cpus": 2,
            "memory_mib": 2048,
            "storage_gib": 20,
            "overlay_gib": 4,
            "rosetta": false,
            "labels": {"hack.owner": "tok"},
            "volumes": [
                {"tag": "share-0", "host_path": "/opt/engine", "guest_path": "/opt/hack-engine", "readonly": true},
                {"tag": "share-1", "host_path": "/work/a", "guest_path": "/mnt/hp/a", "readonly": false}
            ],
            "exposed_sockets": [
                {"guest_path": "/run/hack-local/docker.sock", "vsock_port": 5001, "host_socket_path": "/tmp/docker.sock", "mode": 384}
            ],
            "mounted_sockets": [],
            "net_mode": "approved-hosts",
            "allow_hosts": ["example.com"],
            "allow_cidrs": ["93.184.216.34/32"],
            "created_unix_ms": 1234
        });
        fs::write(&path, serde_json::to_vec_pretty(&initial).unwrap()).unwrap();
        let before = config_audit::read_hack_vmm_machine(&path, "fixture").unwrap();
        let id = file_identity(&path).unwrap();

        // 1. Add a second project share mount.
        let mut after_mounts = before.clone();
        after_mounts["mounts"]
            .as_array_mut()
            .unwrap()
            .push(json!(["/work/b", "/mnt/hp/b", false]));
        apply_hack_vmm_record(&path, "fixture", id, &before, &after_mounts, refused).unwrap();
        assert_eq!(
            config_audit::read_hack_vmm_machine(&path, "fixture").unwrap(),
            after_mounts
        );
        // Repeating after commit is idempotent even though atomic rename changed the inode.
        apply_hack_vmm_record(&path, "fixture", id, &before, &after_mounts, refused).unwrap();
        // Raw machine.json preserves untouched fields and assigns share-2 tag.
        let raw_after_mounts = config_audit::read_hack_vmm_raw(&path, "fixture").unwrap();
        assert_eq!(raw_after_mounts["cpus"], json!(2));
        assert_eq!(raw_after_mounts["volumes"][2]["tag"], json!("share-2"));
        assert_eq!(
            raw_after_mounts["volumes"][2]["host_path"],
            json!("/work/b")
        );

        // 2. Enable internet egress.
        let id2 = file_identity(&path).unwrap();
        let mut after_net = after_mounts.clone();
        after_net["network"] = json!(true);
        after_net["network_backend"] = json!("virtio-net");
        after_net["dns_filter_hosts"] = Value::Null;
        after_net["allowed_cidrs"] = Value::Null;
        apply_hack_vmm_record(&path, "fixture", id2, &after_mounts, &after_net, refused).unwrap();
        let raw_after_net = config_audit::read_hack_vmm_raw(&path, "fixture").unwrap();
        assert_eq!(raw_after_net["net_mode"], json!("internet"));
        assert_eq!(raw_after_net["allow_hosts"], json!([]));
        assert_eq!(raw_after_net["allow_cidrs"], json!([]));
        assert_eq!(
            config_audit::read_hack_vmm_machine(&path, "fixture").unwrap(),
            after_net
        );

        // 3. Stale expected record refuses without modifying machine.json.
        assert!(
            apply_hack_vmm_record(&path, "fixture", id2, &before, &after_mounts, refused).is_err()
        );
        assert_eq!(
            config_audit::read_hack_vmm_machine(&path, "fixture").unwrap(),
            after_net
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
