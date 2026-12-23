//! Verify the active Caddy, hostname authority and listener, then prove
//! that the specific open TLS connection reached that same process.
use super::{
    graph,
    probe::{Answer, Trust},
    socket, storage,
};
use crate::{
    native::RuntimeFile,
    saved::{Directory, Record},
};
use hack_runtime_core::{
    Candidate, Hex,
    provider::{
        host_endpoint,
        shared_https::{Binding, Pool},
    },
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
    time::Instant,
};

const ACTIVE: &str = "active-owner.json";

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Authority {
    pub pid: u32,
    pub socket: PathBuf,
    pub sha256: String,
}
impl Authority {
    pub fn read(candidate: &Candidate, pool: &Pool, pid: u32) -> Option<Self> {
        let observed = graph::authority(candidate, pool)?;
        let authority = &observed["authority"];
        if pid == 0
            || !["present", "process_present", "socket_present"]
                .into_iter()
                .all(|p| authority[p] == true)
        {
            return None;
        }
        let socket = PathBuf::from(observed["socket"].as_str()?);
        if !socket.is_absolute() {
            return None;
        }
        let mut identity = socket.as_os_str().to_owned();
        identity.push(".identity");
        let file = Record::registry(Path::new(&identity), 4096)?;
        let owner: Value = serde_json::from_slice(file.contents()).ok()?;
        let sha256 = format!("{:x}", Hex(Sha256::digest(file.contents())));
        let m = socket.symlink_metadata().ok()?;
        if !m.file_type().is_socket()
            || m.uid() != unsafe { libc::getuid() }
            || owner["process"]["pid"] != pid
            || authority["sha256"] != sha256
        {
            return None;
        }
        file.registry_unchanged()?;
        Some(Self {
            pid,
            socket,
            sha256,
        })
    }
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Lock {
    dev: u64,
    ino: u64,
}
impl Lock {
    fn read(dir: &Directory) -> Option<Self> {
        dir.check()?;
        let m = dir.path().symlink_metadata().ok()?;
        Some(Self {
            dev: m.dev(),
            ino: m.ino(),
        })
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Owner {
    public_key: String,
    dev: u64,
    ino: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Receipt {
    version: u8,
    listener: Value,
    caddy_sha256: String,
    ca_sha256: String,
    authority: Authority,
    lock: Lock,
    owner: Owner,
}

pub(super) fn trust(data: &Directory) -> Option<(Trust, Record)> {
    data.check()?;
    let path = data.path().join("caddy/pki/authorities/local/root.crt");
    if path.canonicalize().ok()?.as_os_str() != path.as_os_str() {
        return None;
    }
    let file = Record::registry(&path, 65536)?;
    let trust = Trust::parse(file.contents())?;
    file.registry_unchanged()?;
    Some((trust, file))
}

fn listener(binding: &Binding, pid: i32, peer: Option<u16>) -> Option<Value> {
    let selected = &binding.caddy_binary;
    let mut live = match peer {
        Some(port) => host_endpoint::inspect_listener_peer(pid, binding.https_port, selected, port),
        None => host_endpoint::inspect_listener(pid, binding.https_port, selected),
    }
    .ok()?;
    if pid <= 0
        || live.pid != pid
        || live.start_micros == 0
        || live.port != binding.https_port
        || live.uid != unsafe { libc::getuid() }
        || live.executable.as_os_str() != selected.as_os_str()
        || live.accepted.take() != peer.map(|_| true)
    {
        return None;
    }
    serde_json::to_value(live).ok()
}

pub(super) fn publish(
    binding: &Binding,
    storage: &Directory,
    lock: &Directory,
    challenge: &socket::Challenge,
    authority: &Authority,
    pid: u32,
    ca: Trust,
) -> Option<Record> {
    challenge.check()?;
    let receipt = Receipt {
        version: 1,
        listener: listener(binding, pid.try_into().ok()?, None)?,
        caddy_sha256: binding.caddy_sha256.clone(),
        ca_sha256: ca.sha256,
        authority: authority.clone(),
        lock: Lock::read(lock)?,
        owner: Owner {
            public_key: challenge.public_key.clone(),
            dev: challenge.published.id.0,
            ino: challenge.published.id.1,
        },
    };
    storage.publish_json(ACTIVE, &receipt, 4096)
}

pub(super) struct Active {
    home: Directory,
    storage: Directory,
    data: Directory,
    lock: Directory,
    file: Record,
    receipt: Receipt,
    caddy: RuntimeFile,
    trust: Trust,
    ca: Record,
}
impl Active {
    pub fn read(binding: &Binding, until: Instant) -> Option<Self> {
        let home = Directory::hold(&binding.runtime.home, true)?;
        let storage = Directory::hold(&home.path().join("native-https"), true)?;
        let data = Directory::hold(&storage.path().join("data"), true)?;
        let lock = Directory::hold(&storage.path().join("owner.lock"), true)?;
        let file = Record::read(&storage.path().join(ACTIVE), 4096)?;
        let receipt: Receipt = serde_json::from_slice(file.contents()).ok()?;
        let (trust, ca) = trust(&data)?;
        let (caddy, digest) = RuntimeFile::executable(&binding.caddy_binary, true)?;
        if receipt.version != 1
            || receipt.caddy_sha256 != digest
            || digest != binding.caddy_sha256
            || receipt.ca_sha256 != trust.sha256
        {
            return None;
        }
        let active = Self {
            home,
            storage,
            data,
            lock,
            file,
            receipt,
            caddy,
            trust,
            ca,
        };
        active.verify(binding, None, until)?;
        Some(active)
    }

    fn verify(&self, binding: &Binding, peer: Option<u16>, until: Instant) -> Option<()> {
        let path = self.storage.path().join("owner.sock");
        let r = &self.receipt;
        let pin = || {
            self.home.check()?;
            self.storage.check()?;
            self.data.check()?;
            self.file.unchanged()?;
            self.ca.registry_unchanged()?;
            self.caddy.check(&binding.caddy_binary)?;
            (Instant::now() < until
                && Lock::read(&self.lock)? == r.lock
                && storage::socket(&path)? == (r.owner.dev, r.owner.ino))
                .then_some(())
        };
        pin()?;
        socket::verify(&path, &r.owner.public_key, until)?;
        let pid = r.listener["pid"].as_i64()?.try_into().ok()?;
        if Authority::read(&graph::candidate(binding)?, &binding.pool, r.authority.pid)?
            != r.authority
            || listener(binding, pid, peer)? != r.listener
        {
            return None;
        }
        pin()
    }

    pub(super) fn inspect_root<T>(
        &self,
        binding: &Binding,
        inspect: impl FnOnce(&std::path::Path, &[u8]) -> T,
    ) -> Option<T> {
        let path = self
            .data
            .path()
            .join("caddy/pki/authorities/local/root.crt");
        let result = inspect(&path, self.ca.contents());
        self.verify(
            binding,
            None,
            Instant::now() + std::time::Duration::from_secs(5),
        )?;
        Some(result)
    }

    pub fn ask(
        &self,
        binding: &Binding,
        hostname: &str,
        until: Instant,
        active: impl Fn() -> bool,
    ) -> Option<Answer> {
        self.trust.verify(
            hostname,
            binding.https_port,
            until,
            |peer| self.verify(binding, Some(peer), until),
            active,
        )
    }
}
