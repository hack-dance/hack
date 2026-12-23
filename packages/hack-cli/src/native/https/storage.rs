//! An HTTPS owner has one generation and a private directory per home.
//! Keep file handles until the exact generation and its leases retire.
use crate::{
    inputs::absent,
    saved::{Directory, Record},
};
use hack_runtime_core::provider::shared_https::{Binding, Configuration, Endpoint, Lease};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::Path,
    time::{Duration, Instant},
};

pub(super) const LIMIT: usize = 16_384;
pub(super) const CONFIG: &str = "configuration.json";
pub(super) const ENDPOINT: &str = "endpoint.json";
const FAILURE: &str = "startup-failure.json";

pub(super) fn socket(path: &Path) -> Option<(u64, u64)> {
    let m = path.symlink_metadata().ok()?;
    (m.file_type().is_socket() && m.uid() == unsafe { libc::getuid() } && m.mode() & 0o777 == 0o600)
        .then_some((m.dev(), m.ino()))
}

pub(super) struct Store {
    pub home: Directory,
    pub storage: Directory,
    pub root: Directory,
    pub leases: Directory,
    pub config: Configuration,
    file: Record,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Release {
    version: u8,
    identity: Lease,
    binding: Binding,
    final_owner: bool,
}

fn open_config(root: &Directory) -> Option<(Configuration, Record)> {
    root.check()?;
    let file = Record::read(&root.path().join(CONFIG), LIMIT)?;
    let config: Configuration = serde_json::from_slice(file.contents()).ok()?;
    (config.valid()
        && config
            .binding
            .runtime
            .home
            .join("native-https/shared-owner")
            .as_os_str()
            == root.path().as_os_str())
    .then_some(())?;
    root.check()?;
    Some((config, file))
}

impl Store {
    pub fn open(home: &Path) -> Option<Self> {
        let home = Directory::hold(home, true)?;
        let storage = Directory::hold(&home.path().join("native-https"), true)?;
        let root = Directory::hold(&storage.path().join("shared-owner"), true)?;
        let leases = Directory::hold(&root.path().join("leases"), true)?;
        let (config, file) = open_config(&root)?;
        let store = Self {
            home,
            storage,
            root,
            leases,
            config,
            file,
        };
        store.check()?;
        Some(store)
    }

    /// Hold the same empty-directory admission lock as v1 clients and
    /// previous-boot recovery. Only a new generation may launch a child.
    pub fn ensure(
        binding: Binding,
        deadline: Instant,
        active: impl Fn() -> bool,
        spawn: impl FnOnce(&Path) -> Option<()>,
    ) -> Option<Self> {
        binding.valid().then_some(())?;
        let home = Directory::hold(&binding.runtime.home, true)?;
        let storage = home.private_child("native-https")?;
        let lock_name = "shared-owner-admission.lock";
        let until = deadline.min(Instant::now() + Duration::from_secs(15));
        let lock = loop {
            if Instant::now() >= until || !active() {
                return None;
            }
            if let Some(lock) = storage.claim_child(lock_name)? {
                break lock;
            }
            if !absent(&storage.path().join(lock_name)) {
                Directory::hold(&storage.path().join(lock_name), true)?;
            }
            std::thread::sleep(Duration::from_millis(25));
        };
        let result = (|| {
            home.check()?;
            lock.check()?;
            if let Some(root) = storage.claim_child("shared-owner")? {
                root.claim_child("leases")??;
                let config = Configuration {
                    version: 1,
                    owner_generation: super::random_id()?,
                    binding: binding.clone(),
                };
                let file = root.publish_json(CONFIG, &config, LIMIT)?;
                lock.check()?;
                root.check()?;
                file.unchanged()?;
                if !active() {
                    return None;
                }
                spawn(&root.path().join(CONFIG))?;
            }
            let selected = Self::open(home.path())?;
            let current = &selected.config.binding;
            // Path equality normalizes repeated separators and dots. The
            // contract binds exact spellings, including the executable path.
            (serde_json::to_vec(current).ok()? == serde_json::to_vec(&binding).ok()?)
                .then_some(selected)
        })();
        storage.retire_child(&lock)?;
        result
    }

    pub fn check(&self) -> Option<()> {
        self.home.check()?;
        self.storage.check()?;
        self.root.check()?;
        self.leases.check()?;
        self.file.unchanged()
    }

    pub fn mark_failure(&self, stage: &str, cleanup_unconfirmed: bool) -> Option<()> {
        self.check()?;
        self.root.publish_json(FAILURE,&serde_json::json!({
           "version":1, "ownerGeneration":self.config.owner_generation,
           "configurationSha256":format!("{:x}",hack_runtime_core::Hex(Sha256::digest(self.file.contents()))),
           "diagnostic":{"stage":stage,"nativeCode":null,"cleanupUnconfirmed":cleanup_unconfirmed}
        }),LIMIT)?;
        Some(())
    }

    pub fn endpoint(&self) -> Option<Option<(Endpoint, Record)>> {
        self.check()?;
        if !absent(&self.root.path().join(FAILURE)) {
            return None;
        }
        let path = self.root.path().join(ENDPOINT);
        if absent(&path) {
            return Some(None);
        }
        let record = Record::read(&path, LIMIT)?;
        let endpoint: Endpoint = serde_json::from_slice(record.contents()).ok()?;
        if !endpoint.matches(&self.config.owner_generation) {
            return None;
        }
        Directory::hold(endpoint.socket.parent()?, true)?;
        (socket(&endpoint.socket)? == (endpoint.dev, endpoint.ino))
            .then_some(Some((endpoint, record)))
    }

    fn releases(&self) -> Option<Directory> {
        self.storage
            .private_child("released-leases")?
            .private_child(&self.config.owner_generation)
    }
    pub fn record_name(lease: &Lease) -> String {
        format!("{}.json", lease.lease_id)
    }
    /// Release is durable before the owner removes the live lease file.
    /// A reader must never create a release directory or accept both records.
    pub fn unreleased(&self, lease: &Lease) -> Option<()> {
        self.check()?;
        self.config.owns(lease).then_some(())?;
        let root = self.storage.path().join("released-leases");
        if !absent(&root) {
            let releases = Directory::hold(&root, true)?;
            let dir = root.join(&self.config.owner_generation);
            if !absent(&dir) {
                let generation = Directory::hold(&dir, true)?;
                if !absent(&dir.join(Self::record_name(lease)))
                    || !absent(&dir.join("owner-retired.json"))
                {
                    return None;
                }
                generation.check()?;
            }
            releases.check()?;
        }
        self.check()
    }

    pub fn admit(&self, lease: &Lease) -> Option<Record> {
        self.check()?;
        self.config.owns(lease).then_some(())?;
        let name = Self::record_name(lease);
        if !absent(&self.releases()?.path().join(&name)) {
            return None;
        }
        self.leases.publish_json(&name, lease, LIMIT)
    }
    pub fn release(&self, lease: &Lease, final_owner: bool) -> Option<()> {
        self.check()?;
        self.config.owns(lease).then_some(())?;
        let dir = self.releases()?;
        let name = Self::record_name(lease);
        if absent(&dir.path().join(&name)) {
            dir.publish_json(
                &name,
                &Release {
                    version: 1,
                    identity: lease.clone(),
                    binding: self.config.binding.clone(),
                    final_owner,
                },
                LIMIT,
            )?;
        }
        let record = Record::read(&dir.path().join(&name), LIMIT)?;
        let release: Release = serde_json::from_slice(record.contents()).ok()?;
        (release.version == 1
            && &release.identity == lease
            && release.binding == self.config.binding
            && release.final_owner == final_owner)
            .then_some(())?;
        dir.check()?;
        record.unchanged()
    }
    /// An acknowledgement is not a durable release. A new generation may
    /// already exist at the active path, so read only this generation's proof.
    pub fn confirmed(&self, lease: &Lease) -> Option<()> {
        self.config.owns(lease).then_some(())?;
        self.home.check()?;
        self.storage.check()?;
        let releases = Directory::hold(&self.storage.path().join("released-leases"), true)?;
        let dir = Directory::hold(&releases.path().join(&lease.owner_generation), true)?;
        let file = Record::read(&dir.path().join(Self::record_name(lease)), LIMIT)?;
        let record: Release = serde_json::from_slice(file.contents()).ok()?;
        if record.version != 1 || record.identity != *lease || record.binding != self.config.binding
        {
            return None;
        }
        if record.final_owner {
            let owner = Record::read(&dir.path().join("owner-retired.json"), LIMIT)?;
            let actual: serde_json::Value = serde_json::from_slice(owner.contents()).ok()?;
            let mut expected = serde_json::to_value(&self.config).ok()?;
            expected["retired"] = true.into();
            if actual != expected {
                return None;
            }
            owner.unchanged()?;
        }
        file.unchanged()?;
        releases.check()?;
        dir.check()
    }
    pub fn retire(&self, endpoint: &Record) -> Option<()> {
        self.check()?;
        if fs::read_dir(self.leases.path()).ok()?.next().is_some() {
            return None;
        }
        endpoint.unchanged()?;
        let mut value = serde_json::to_value(&self.config).ok()?;
        value["retired"] = true.into();
        self.releases()?
            .publish_json("owner-retired.json", &value, LIMIT)?;
        endpoint.retire(&self.root)?;
        self.file.retire(&self.root)?;
        self.root.retire_child(&self.leases)?;
        self.storage.retire_child(&self.root)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hack_runtime_core::provider::shared_https::{Binary, LeaseRequest, Pool, Runtime};
    use std::{os::unix::fs::DirBuilderExt, path::PathBuf};
    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
    pub(super) fn binding(home: &Path) -> Binding {
        Binding {
            runtime: Runtime {
                home: home.into(),
                binary: home.join("runtime"),
            },
            frontend: Binary {
                binary: home.join("cli"),
                sha256: "1".repeat(64),
            },
            runtime_sha256: "2".repeat(64),
            pool: Pool {
                kind: Default::default(),
                owner: "3".repeat(32),
                boot_id: "11111111-2222-3333-4444-555555555555".into(),
            },
            caddy_binary: home.join("caddy"),
            caddy_sha256: "4".repeat(64),
            https_port: 18443,
            certificate_name_limit: 256,
        }
    }
    #[test]
    fn same_binding_shares_one_generation_and_released_attempts_are_never_reused() {
        let dir = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(super::super::random_id().unwrap());
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let _fixture = Fixture(dir.clone());
        let b = binding(&dir);
        let deadline = Instant::now() + Duration::from_secs(4);
        let held =
            Store::ensure(b.clone(), deadline, || true, |p| p.is_file().then_some(())).unwrap();
        let same =
            Store::ensure(b.clone(), deadline, || true, |_| panic!("unexpected spawn")).unwrap();
        assert_eq!(held.config, same.config);
        let mut changed = b;
        changed.https_port += 1;
        assert!(
            Store::ensure(changed, deadline, || true, |_| panic!("replacement spawn")).is_none()
        );
        let lease = held
            .config
            .identify(&LeaseRequest {
                run: "a".repeat(32),
                attempt: "b".repeat(32),
                namespace: "c".repeat(64),
                plan_id: "d".repeat(64),
            })
            .unwrap();
        let releases = held.storage.path().join("released-leases");
        let existed = releases.exists();
        same.unreleased(&lease).unwrap();
        assert_eq!(releases.exists(), existed);
        let file = held.admit(&lease).unwrap();
        assert!(same.admit(&lease).is_none());
        same.unreleased(&lease).unwrap();
        held.release(&lease, false).unwrap();
        file.unchanged().unwrap();
        assert!(same.unreleased(&lease).is_none());
        file.retire(&held.leases).unwrap();
        assert!(same.admit(&lease).is_none());
        let path = held.root.path().join(CONFIG);
        fs::rename(&path, held.root.path().join("replaced")).unwrap();
        held.root.publish_json(CONFIG, &held.config, LIMIT).unwrap();
        assert!(held.check().is_none());
        assert!(same.file.retire(&same.root).is_none());
        assert!(path.exists());
    }
}
