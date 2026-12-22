//! The classic project mapping is shared with the original native frontend.
//! An idle direct mapping still owns the project's data. Never reinterpret a
//! missing boot, an interrupted reservation or a stale home as a fresh project.
use super::{Directory, Id, Record, live_stop::hex};
use crate::{inputs::absent, project::Project, settings};
use hack_runtime_core::{Candidate, Hex};
use serde::{Deserialize, Deserializer, Serialize, de::Error};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

use std::{ffi::CString, io};
const LIMIT: usize = 8192;

fn required<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(d)
}

fn marker<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    match bool::deserialize(d)? {
        true => Ok(true),
        false => Err(D::Error::custom("invalid native selector")),
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Phase {
    Reserving,
    Idle,
    Starting,
    Running,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binding {
    pub phase: Phase,
    #[serde(deserialize_with = "required")]
    pub boot: Option<String>,
}

pub(crate) fn valid_boot(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

/// Pending authorizes cleanup of this attempt, never launch of a guest.
/// Ready binds the exact lifecycle controller entry to this run.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum HostProcesses {
    Pending,
    Ready { receipt: String },
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Run {
    pub run: String,
    pub owner: String,
    pub namespace: String,
    pub plan_id: String,
    pub direct: Binding,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_processes: Option<HostProcesses>,
    pub aws: (),
    #[serde(deserialize_with = "required")]
    pub effective_env_name: Option<String>,
    pub profiles: Vec<String>,
    #[serde(
        default,
        deserialize_with = "marker",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub detached: bool,
    #[serde(
        default,
        deserialize_with = "marker",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub runtime_metadata: bool,
    #[serde(
        default,
        deserialize_with = "marker",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub unmanaged_environment: bool,
    #[serde(
        default,
        deserialize_with = "marker",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub base_only_environment: bool,
}

impl Run {
    fn valid(&self, namespace: &str, authored: bool) -> Option<()> {
        if let Some(state) = &self.host_processes
            && (!authored
                || match state {
                    HostProcesses::Pending => self.direct.phase == Phase::Running,
                    HostProcesses::Ready { receipt } => {
                        self.direct.phase == Phase::Reserving || !hex(receipt, 64)
                    }
                })
        {
            return None;
        }
        if !hex(&self.run, 32)
            || !hex(&self.owner, 32)
            || !hex(&self.plan_id, 64)
            || self.namespace != namespace
            || match (&self.direct.phase, &self.direct.boot) {
                (Phase::Running, Some(id)) => !valid_boot(id),
                (Phase::Running, None) | (_, Some(_)) => true,
                _ => false,
            }
            || (self.unmanaged_environment && self.base_only_environment)
            || ((self.unmanaged_environment || self.base_only_environment)
                && self.effective_env_name.is_none())
            || self
                .effective_env_name
                .as_ref()
                .is_some_and(|s| !settings::valid_overlay_name(s))
            || self
                .profiles
                .windows(2)
                .any(|p| p[0].encode_utf16().cmp(p[1].encode_utf16()).is_ge())
        {
            return None;
        }
        settings::valid_profiles(&self.profiles)
    }
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Scope {
    project_root: PathBuf,
    project_dir: PathBuf,
    native_home: PathBuf,
    #[serde(deserialize_with = "required")]
    branch: Option<String>,
    root_identity: Id,
    dir_identity: Id,
    home_identity: Id,
    #[serde(
        default,
        deserialize_with = "marker",
        skip_serializing_if = "std::ops::Not::not"
    )]
    authored: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Mapping<T, U> {
    version: u8,
    scope: T,
    run: U,
}

pub(crate) struct Store {
    directories: [Directory; 4],
    root: Directory,
    marker: Record,
    key: String,
    scope: Scope,
    pub namespace: String,
    selected: Option<(Record, Run)>,
}

impl Store {
    pub fn open(
        project: &Project,
        home: &Path,
        branch: Option<&str>,
        create: bool,
    ) -> Option<Self> {
        let checkout = Directory::hold(&project.root, false)?;
        let dir = Directory::hold(&project.dir, false)?;
        let native = Directory::hold(home, true)?;
        let namespace = Candidate::discover_installed(home)
            .ok()?
            .plan_with_branch(&project.root, branch)
            .ok()?
            .namespace;
        // Both authored providers reserve the same branch file. An older
        // reader must see an unfamiliar owner, never an empty pool selection.
        let authored = cfg!(any(direct_authored, test))
            && crate::inputs::Authored::selected_path(project, &project.root).is_some();
        let family = if authored {
            c"native-authored-runs"
        } else {
            c"native-runs"
        };
        let scope = Scope {
            authored,
            project_root: project.root.clone(),
            project_dir: project.dir.clone(),
            native_home: home.into(),
            branch: branch.map(str::to_owned),
            root_identity: checkout.id.clone(),
            dir_identity: dir.id.clone(),
            home_identity: native.id.clone(),
        };
        let key = super::instance_key(branch)?;
        if create {
            dir.ensure_child(c".internal").ok()?;
        }
        let internal = Directory::hold(&project.dir.join(".internal"), false)?;
        if create {
            internal.ensure_child(family).ok()?;
        }
        let root = Directory::hold(&internal.path().join(family.to_str().ok()?), true)?;
        let marker_path = root.path().join(".gitignore");
        let marker = if create && absent(&marker_path) {
            Record::create(&root, c".gitignore", b"*\n", 2)?
        } else {
            Record::registry(&marker_path, 2)?
        };
        if marker.contents() != b"*\n" || !project.unchanged() {
            return None;
        }
        if create {
            for d in [&dir, &internal, &root] {
                d.sync().ok()?;
            }
        }
        let mut store = Self {
            directories: [checkout, dir, native, internal],
            root,
            marker,
            key,
            scope,
            namespace,
            selected: None,
        };
        let path = store.path("json");
        if !absent(&path) {
            let record = Record::read(&path, LIMIT)?;
            let mapping: Mapping<Scope, Run> = serde_json::from_slice(record.contents()).ok()?;
            if mapping.version != 1 || mapping.scope != store.scope {
                return None;
            }
            mapping.run.valid(&store.namespace, store.authored())?;
            store.selected = Some((record, mapping.run));
        }
        store.check()?;
        Some(store)
    }

    fn path(&self, suffix: &str) -> PathBuf {
        self.root.path().join(format!("{}.{suffix}", self.key))
    }

    /// A missing run alone is insufficient. The original frontend also
    /// publishes starting/error markers beside this branch's mapping.
    pub fn vacant(&self) -> Option<()> {
        self.check()?;
        if self.run().is_some() {
            return None;
        }
        let prefix = format!("{}.", self.key);
        for entry in std::fs::read_dir(self.root.path()).ok()? {
            let name = entry.ok()?.file_name();
            if name.to_str()?.to_ascii_lowercase().starts_with(&prefix) {
                return None;
            }
        }
        self.check()
    }

    // Only a complete, independently selected sibling can coexist with a
    // vacant instance. A hash-shaped filename alone doesn't identify it.
    pub(super) fn sibling(&self, project: &Project, home: &Path, name: &str) -> Option<Record> {
        let key = name.strip_suffix(".json")?;
        if !self.authored() || !hex(key, 64) || key == self.key {
            return None;
        }
        let record = Record::read(&self.root.path().join(name), LIMIT)?;
        let mapping: Mapping<Scope, Run> = serde_json::from_slice(record.contents()).ok()?;
        let branch = mapping.scope.branch.as_deref();
        if branch.is_some_and(|s| s.is_empty() || s.len() > 256 || s.chars().any(char::is_control))
            || super::instance_key(branch)? != key
        {
            return None;
        }
        let other = Self::open(project, home, branch, false)?;
        if !other.authored()
            || other.namespace == self.namespace
            || !matches!(other.run()?.direct.phase, Phase::Idle | Phase::Running)
        {
            return None;
        }
        record.unchanged()?;
        Some(record)
    }

    pub fn authored(&self) -> bool {
        self.scope.authored
    }

    pub fn run(&self) -> Option<&Run> {
        self.selected.as_ref().map(|(_, run)| run)
    }

    /// A dashboard action belongs to one observed mapping. Even a byte-for-byte
    /// replacement invalidates it. Only the digest travels on the private
    /// status protocol. The Store holds this record through lock acquisition.
    pub(crate) fn dashboard(&self) -> Option<String> {
        use std::os::unix::fs::MetadataExt;
        self.check()?;
        let (record, _) = self.selected.as_ref()?;
        let meta = record.observed();
        let mut digest = Sha256::new();
        digest.update(b"hack-dashboard-direct-v1\0");
        digest.update(meta.dev().to_be_bytes());
        digest.update(meta.ino().to_be_bytes());
        digest.update(meta.ctime().to_be_bytes());
        digest.update(meta.ctime_nsec().to_be_bytes());
        digest.update(record.contents());
        Some(format!("{:x}", Hex(digest.finalize())))
    }

    pub(crate) fn dashboard_matches(&self, expected: Option<&str>) -> Option<()> {
        if let Some(key) = expected
            && self.dashboard()? != key
        {
            return None;
        }
        Some(())
    }

    fn unchanged(&self) -> Option<()> {
        for directory in &self.directories {
            directory.check()?;
        }
        self.root.check()?;
        self.marker.registry_unchanged()?;
        if self.scope.authored {
            for suffix in [
                "recovery",
                "lock.recovery",
                "admission.recovery",
                "admission.recovery.recovery",
                "json.recovery.json",
                "json.recovery.json.pending",
                "start.json",
                "hooks.json",
                "live-stop.json",
            ] {
                if !absent(&self.path(suffix)) {
                    return None;
                }
            }
        }
        if let Some((record, _)) = &self.selected {
            record.unchanged()?;
        } else if !absent(&self.path("json")) {
            return None;
        }
        Some(())
    }

    pub fn check(&self) -> Option<()> {
        self.unchanged()?;
        absent(&self.path("lock")).then_some(())
    }

    #[cfg(test)]
    pub fn save(&mut self, run: Run) -> Option<()> {
        self.write(run, || Some(()))
    }

    pub fn publish(&mut self, operation: &Operation, run: Run) -> Option<()> {
        if !operation.belongs(&self.root, &self.key) {
            return None;
        }
        self.write(run, || operation.check())?;
        operation.check()
    }

    fn write(&mut self, run: Run, guard: impl Fn() -> Option<()>) -> Option<()> {
        guard()?;
        run.valid(&self.namespace, self.authored())?;
        if let Some(prior) = self.run() {
            use Phase::*;
            if prior.owner != run.owner {
                return None;
            }
            match (&prior.direct.phase, &run.direct.phase) {
                (Idle, Starting)
                    if prior.run != run.run
                        && !matches!(run.host_processes, Some(HostProcesses::Ready { .. })) => {}
                (Starting, Starting)
                    if prior.host_processes == Some(HostProcesses::Pending)
                        && matches!(&run.host_processes, Some(HostProcesses::Ready { .. })) =>
                {
                    let mut expected = prior.clone();
                    expected.host_processes.clone_from(&run.host_processes);
                    if expected != run {
                        return None;
                    }
                }
                (Reserving | Running | Starting, Idle) | (Starting, Running) => {
                    let mut expected = prior.clone();
                    expected.direct = run.direct.clone();
                    if expected != run {
                        return None;
                    }
                }
                _ => return None,
            }
        } else if run.direct.phase != Phase::Reserving {
            return None;
        }
        let name = format!("{}.json", self.key);
        let target = CString::new(name).ok()?;
        let mapping = Mapping {
            version: 1,
            scope: &self.scope,
            run: &run,
        };
        let mut bytes = serde_json::to_vec(&mapping).ok()?;
        bytes.push(b'\n');
        if bytes.len() > LIMIT {
            return None;
        }
        self.check()?;
        let lock = self.root.claim_child(&format!("{}.lock", self.key))??;
        let write = (|| {
            guard()?;
            lock.check()?;
            self.unchanged()?;
            if self.selected.is_some() {
                self.root
                    .replace(&target, &bytes, || {
                        guard()
                            .and_then(|_| lock.check())
                            .and_then(|_| self.unchanged())
                            .ok_or_else(|| io::ErrorKind::InvalidData.into())
                    })
                    .ok()?;
            } else {
                self.root
                    .publish_json(target.to_str().ok()?, &mapping, LIMIT)?;
            }
            self.root.sync().ok()?;
            let record = Record::read(&self.path("json"), LIMIT)?;
            (record.contents() == bytes).then_some(record)
        })();
        self.root.retire_child(&lock)?;
        self.selected = Some((write?, run));
        self.check()
    }
}

/// A replacement is a stop only when every selector and the launch
/// identity match and the boot was retired. Do not accept deletion, a
/// replaced checkout or a new owner's idle mapping.
impl Store {
    pub fn stopped(&self) -> Option<bool> {
        let (record, run) = self.selected.as_ref()?;
        if run.direct.phase != Phase::Running {
            return None;
        }
        for directory in &self.directories {
            directory.check()?;
        }
        self.root.check()?;
        self.marker.registry_unchanged()?;
        if record.unchanged().is_some() {
            return Some(false);
        }
        let next = Record::read(&self.path("json"), LIMIT)?;
        let value: Mapping<Scope, Run> = serde_json::from_slice(next.contents()).ok()?;
        let mut expected = run.clone();
        expected.direct = Binding {
            phase: Phase::Idle,
            boot: None,
        };
        if value.version != 1 || value.scope != self.scope || value.run != expected {
            return None;
        }
        next.unchanged()?;
        self.root.check()?;
        Some(true)
    }

    pub fn preparing(&self, run: &Run) -> Option<()> {
        self.check()?;
        if self.run() != Some(run) || run.direct.phase != Phase::Starting || !run.detached {
            return None;
        }
        Directory::hold(&self.path("restart.lock.operation"), true)?.check()
    }

    #[cfg(target_os = "macos")]
    pub fn notifications(&self) -> Option<std::os::fd::OwnedFd> {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        let fd = self.selected.as_ref()?.0.file.as_raw_fd();
        let raw = unsafe { libc::kqueue() };
        if raw < 0 {
            return None;
        }
        let queue = unsafe { OwnedFd::from_raw_fd(raw) };
        if unsafe { libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return None;
        }
        let event = libc::kevent {
            ident: fd as _,
            filter: libc::EVFILT_VNODE,
            flags: libc::EV_ADD | libc::EV_ONESHOT,
            fflags: libc::NOTE_DELETE | libc::NOTE_WRITE | libc::NOTE_RENAME | libc::NOTE_REVOKE,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        let n = unsafe { libc::kevent(raw, &event, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
        (n >= 0).then_some(queue)
    }
}
mod lifetime;
pub(crate) use lifetime::Lifetime;
pub(crate) use operation::Operation;
impl Store {
    pub(crate) fn environment_owner(&self) -> &'static str {
        if self.authored() { "authored" } else { "image" }
    }

    pub(crate) fn environment_record(&self) -> Option<super::EnvRecord> {
        self.check()?;
        super::EnvRecord::load(
            &self.scope.project_dir,
            self.scope.branch.as_deref(),
            self.environment_owner(),
        )
    }

    pub(crate) fn save_environment_record(
        &self,
        lock: &Operation,
        bytes: &[u8],
        accept: impl FnOnce(&[u8]) -> bool,
    ) -> Option<()> {
        if !lock.belongs(&self.root, &self.key) || self.run()?.direct.phase != Phase::Running {
            return None;
        }
        lock.check()?;
        self.check()?;
        self.directories[3]
            .ensure_child(c"native-env-fingerprints")
            .ok()?;
        let before = self.environment_record()?;
        if let Some(prior) = before.bytes()
            && !accept(prior)
        {
            return None;
        }
        let after = before.publish(bytes, || {
            lock.check()?;
            self.check()
        })?;
        after.check()
    }

    pub(crate) fn forget_environment_record(
        &self,
        lock: &Operation,
        record: &super::EnvRecord,
    ) -> Option<()> {
        if !lock.belongs(&self.root, &self.key) || self.run()?.direct.phase != Phase::Idle {
            return None;
        }
        lock.check()?;
        self.check()?;
        record.forget()
    }
}

pub(crate) mod hooks;
mod operation {
    use super::*;
    /// Serialize up, restart and down with both native frontends. The live
    /// check is against the acquired directory, not just its path.
    pub(crate) struct Operation {
        root: Directory,
        lock: Option<Directory>,
        admission: Option<crate::saved::Lease>,
    }

    impl Operation {
        pub(super) fn belongs(&self, root: &Directory, key: &str) -> bool {
            root.id == self.root.id
                && self.lock.as_ref().is_some_and(|held| {
                    held.path() == root.path().join(format!("{key}.restart.lock.operation"))
                })
        }
        pub fn check(&self) -> Option<()> {
            self.root.check()?;
            if let Some(admission) = &self.admission {
                admission.check()?;
            }
            self.lock.as_ref()?.check()
        }
        pub fn release(&mut self) -> Option<()> {
            if let Some(held) = self.lock.take() {
                self.root.retire_child(&held)?;
            }
            if let Some(mut admission) = self.admission.take() {
                admission.release()?;
            }
            Some(())
        }
    }

    impl Drop for Operation {
        fn drop(&mut self) {
            let _ = self.release();
        }
    }

    impl Store {
        pub fn acquire(&self) -> Option<Operation> {
            self.acquire_for(&std::sync::atomic::AtomicUsize::new(0))
        }
        pub fn acquire_for(&self, signal: &std::sync::atomic::AtomicUsize) -> Option<Operation> {
            self.check()?;
            let root = Directory::hold(self.root.path(), true)?;
            let admission = if self.scope.authored {
                Some(crate::saved::Lease::acquire(
                    &root,
                    &format!("{}.admission", self.key),
                    signal,
                )?)
            } else {
                None
            };
            let lock = root.claim_child(&format!("{}.restart.lock.operation", self.key))??;
            let held = Operation {
                root,
                lock: Some(lock),
                admission,
            };
            self.check()?;
            held.check()?;
            hooks::Journal::available(self)?;
            for journal in ["restart", "lost-removal"] {
                for kind in ["lock", "json"] {
                    if !absent(&self.path(&format!("{journal}.{kind}"))) {
                        return None;
                    }
                }
            }
            Some(held)
        }
    }
}
#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::process::uuid;
    use std::{
        fs,
        os::unix::fs::{DirBuilderExt, symlink},
    };

    pub(crate) struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
    pub(crate) fn fixture() -> (Fixture, Project, PathBuf) {
        fixture_under(&std::env::temp_dir())
    }
    pub(crate) fn fixture_under(parent: &std::path::Path) -> (Fixture, Project, PathBuf) {
        let base = parent.canonicalize().unwrap().join(uuid().unwrap());
        let root = base.join("project");
        let home = base.join("native");
        for path in [&base, &root, &root.join(".hack"), &home] {
            fs::DirBuilder::new().mode(0o700).create(path).unwrap();
        }
        fs::write(root.join(".hack/docker-compose.yml"), "services: {}\n").unwrap();
        let project = Project::exact(&root, &root.join(".hack")).unwrap();
        (Fixture(base), project, home)
    }
    pub(crate) fn sample(store: &Store) -> Run {
        Run {
            run: "1".repeat(32),
            owner: "2".repeat(32),
            namespace: store.namespace.clone(),
            plan_id: "3".repeat(64),
            direct: Binding {
                phase: Phase::Reserving,
                boot: None,
            },
            host_processes: None,
            aws: (),
            effective_env_name: Some("dev".into()),
            profiles: vec!["debug".into(), "web".into()],
            detached: true,
            runtime_metadata: true,
            base_only_environment: true,
            unmanaged_environment: false,
        }
    }
    #[test]
    fn only_one_authored_process_receipt_can_bind_a_pending_start() {
        let (_scratch, p, h) = fixture();
        let mut legacy = Store::open(&p, &h, None, true).unwrap();
        let mut run = sample(&legacy);
        run.host_processes = Some(HostProcesses::Pending);
        assert!(legacy.save(run.clone()).is_none());
        fs::remove_file(p.dir.join("docker-compose.yml")).unwrap();
        fs::write(
            p.dir.join("hack.project.json"),
            r#"{"schema_version":1,"name":"shop","services":{"web":{"image":"busybox:1.37"}}}"#,
        )
        .unwrap();
        let mut store = Store::open(&p, &h, None, true).unwrap();
        store.save(run.clone()).unwrap();
        run.direct.phase = Phase::Idle;
        store.save(run.clone()).unwrap();
        run.run = "a".repeat(32);
        run.direct.phase = Phase::Starting;
        store.save(run.clone()).unwrap();
        let mut premature = run.clone();
        premature.direct = Binding {
            phase: Phase::Running,
            boot: Some("30000000-0000-4000-8000-000000000001".into()),
        };
        assert!(store.save(premature.clone()).is_none());
        let attach = |r: &mut Run, k: &str| {
            r.host_processes = Some(HostProcesses::Ready { receipt: k.into() })
        };
        attach(&mut run, "invalid");
        assert!(store.save(run.clone()).is_none());
        attach(&mut run, &"c".repeat(64));
        let mut other = run.clone();
        other.run = "b".repeat(32);
        assert!(store.save(other).is_none());
        store.save(run.clone()).unwrap();
        attach(&mut run, &"d".repeat(64));
        assert!(store.save(run).is_none());
        attach(&mut premature, &"c".repeat(64));
        store.save(premature.clone()).unwrap();
        assert_eq!(
            Store::open(&p, &h, None, false).unwrap().run(),
            Some(&premature)
        );
    }

    #[test]
    fn empty_selection_accepts_only_intact_direct_siblings_and_rechecks_them() {
        use crate::saved::EmptyStore;
        let (_scratch, p, h) = fixture();
        fs::remove_file(p.dir.join("docker-compose.yml")).unwrap();
        fs::write(
            p.dir.join("hack.project.json"),
            r#"{"schema_version":1,"name":"fixture","services":{"web":{"image":"busybox:1.37"}}}"#,
        )
        .unwrap();
        let mut base = Store::open(&p, &h, None, true).unwrap();
        let check = || EmptyStore::for_branch(&p, &h, Some("other"));
        let mut lock = base.acquire().unwrap();
        let mut run = sample(&base);
        base.publish(&lock, run.clone()).unwrap();
        lock.release().unwrap();
        assert!(check().is_none(), "a reservation is unfinished");
        let mut lock = base.acquire().unwrap();
        run.direct.phase = Phase::Idle;
        base.publish(&lock, run.clone()).unwrap();
        lock.release().unwrap();
        let clear = check().expect("other is vacant");
        assert!(EmptyStore::select(&p.root, &p.dir, &h).is_none());
        assert!(EmptyStore::for_branch(&p, &h, None).is_none());
        let branch = Store::open(&p, &h, Some("other"), false).unwrap();
        let mut held = branch.acquire().unwrap();
        assert!(clear.check().is_none() && check().is_none());
        held.release().unwrap();
        let valid = check().unwrap();
        let misplaced = base.root.path().join(format!("{}.json", "b".repeat(64)));
        fs::copy(base.path("json"), &misplaced).unwrap();
        assert!(valid.check().is_none() && check().is_none());
        fs::remove_file(misplaced).unwrap();
        let stable = check().unwrap();
        let path = base.path("json");
        let bytes = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        fs::write(&path, bytes).unwrap();
        fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
        assert!(stable.check().is_none());
        check().unwrap().check().unwrap();
    }

    #[test]
    fn authored_direct_competes_with_pool_admission_and_preserves_unknown_records() {
        let (_scratch, p, h) = fixture();
        fs::remove_file(p.dir.join("docker-compose.yml")).unwrap();
        fs::write(
            p.dir.join("hack.project.json"),
            r#"{"schema_version":1,"name":"fixture","services":{"web":{"image":"busybox:1.37"}}}"#,
        )
        .unwrap();
        let candidate = Candidate::discover_installed(&h).unwrap();
        let mut store = Store::open(&p, &h, None, true).unwrap();
        assert!(store.scope.authored);
        assert!(store.root.path().ends_with("native-authored-runs"));
        assert!(!p.dir.join(".internal/native-runs").exists());
        let signal = std::sync::atomic::AtomicUsize::new(0);
        let mut pool =
            crate::saved::Lease::acquire(&store.root, &format!("{}.admission", store.key), &signal)
                .unwrap();
        assert!(store.acquire_for(&signal).is_none());
        pool.release().unwrap();
        let mut held = store.acquire_for(&signal).unwrap();
        assert!(crate::saved::Selection::read(&p, &h, None, &candidate).is_none());
        let run = sample(&store);
        store.publish(&held, run.clone()).unwrap();
        held.release().unwrap();
        assert!(crate::saved::Selection::read(&p, &h, None, &candidate).is_none());
        assert_eq!(Store::open(&p, &h, None, false).unwrap().run(), Some(&run));
        let pending = store.path("start.json");
        fs::write(&pending, b"partial").unwrap();
        assert!(store.acquire().is_none());
        assert!(Store::open(&p, &h, None, false).is_none());
        assert_eq!(fs::read(pending).unwrap(), b"partial");
        let branch = Store::open(&p, &h, Some("other"), false).unwrap();
        let previous = branch.path("json");
        fs::write(&previous, b"other-owner").unwrap();
        assert!(Store::open(&p, &h, Some("other"), true).is_none());
        assert_eq!(fs::read(previous).unwrap(), b"other-owner");
    }

    #[test]
    fn enrollment_survives_down_and_is_bound_to_checkout_home_and_branch() {
        let (base, p, h) = fixture();
        let mut store = Store::open(&p, &h, None, true).unwrap();
        let mut run = sample(&store);
        store.save(run.clone()).unwrap();
        run.direct.phase = Phase::Idle;
        store.save(run.clone()).unwrap();
        let mut other = Store::open(&p, &h, Some("other"), false).unwrap();
        assert!(other.run().is_none());
        assert!(other.save(run.clone()).is_none());
        let mut reopened = Store::open(&p, &h, None, false).unwrap();
        assert_eq!(reopened.run(), Some(&run));
        run.run = "4".repeat(32);
        run.plan_id = "5".repeat(64);
        run.direct.phase = Phase::Starting;
        reopened.save(run.clone()).unwrap();
        assert!(store.check().is_none());
        run.direct = Binding {
            phase: Phase::Running,
            boot: Some(uuid().unwrap()),
        };
        reopened.save(run.clone()).unwrap();
        run.direct = Binding {
            phase: Phase::Idle,
            boot: None,
        };
        reopened.save(run.clone()).unwrap();
        let name = reopened.path("json");
        let wire = fs::read_to_string(&name).unwrap();
        assert!(wire.starts_with("{\"version\":1,\"scope\":{\"projectRoot\":"));
        assert!(wire.contains("\"aws\":null"));
        assert!(!wire.contains("unmanagedEnvironment"));
        fs::rename(&h, base.0.join("retained")).unwrap();
        fs::DirBuilder::new().mode(0o700).create(&h).unwrap();
        assert!(reopened.check().is_none());
        assert!(Store::open(&p, &h, None, false).is_none());
        fs::rename(&p.dir, base.0.join("old")).unwrap();
        symlink(base.0.join("old"), &p.dir).unwrap();
        assert!(Store::open(&p, &h, None, false).is_none());
    }
    #[test]
    fn missing_unknown_or_conflicting_selectors_cannot_open_or_replace_a_run() {
        let (_base, p, h) = fixture();
        let mut store = Store::open(&p, &h, None, true).unwrap();
        let run = sample(&store);
        store.save(run.clone()).unwrap();
        let path = store.path("json");
        let mut changed = run.clone();
        changed.owner = "4".repeat(32);
        assert!(store.save(changed).is_none());
        let lock = store
            .root
            .claim_child(&format!("{}.lock", store.key))
            .unwrap()
            .unwrap();
        assert!(store.save(run.clone()).is_none());
        store.root.retire_child(&lock).unwrap();
        let bytes = fs::read(&path).unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        for bad in [
            serde_json::json!({"profiles":["web","debug"]}),
            serde_json::json!({"profiles":["d","d"]}),
            serde_json::json!({"unmanagedEnvironment":true}),
            serde_json::json!({"detached":false}),
            serde_json::json!({"gcloud":{"mode":"file"}}),
            serde_json::json!({"aws":{"profile":"example"}}),
            serde_json::json!({"direct":{"phase":"running","boot":null}}),
            serde_json::json!({"direct":{"phase":"idle"}}),
            serde_json::json!({"namespace":"0".repeat(64)}),
        ] {
            let mut v = saved.clone();
            v["run"]
                .as_object_mut()
                .unwrap()
                .extend(bad.as_object().unwrap().clone());
            fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();
            assert!(Store::open(&p, &h, None, false).is_none());
        }
        for key in ["effectiveEnvName", "profiles", "aws", "direct"] {
            let mut v = saved.clone();
            v["run"].as_object_mut().unwrap().remove(key);
            fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();
            assert!(Store::open(&p, &h, None, false).is_none());
        }
        fs::write(&path, bytes).unwrap();
        assert!(store.check().is_none());
        assert!(Store::open(&p, &h, None, false).is_some());
    }
    #[test]
    #[ignore = "needs the Direct VMM TypeScript reference checkout and its pinned Bun"]
    fn typescript_and_rust_can_resume_each_others_mapping() {
        let (base, p, h) = fixture();
        let mut store = Store::open(&p, &h, Some("topic-a"), true).unwrap();
        let run = sample(&store);
        store.save(run.clone()).unwrap();
        let reference = std::env::var_os("HACK_CLI_REFERENCE_ROOT").unwrap();
        let status=std::process::Command::new("bun").current_dir(reference)
            .env_clear().env("PATH",std::env::var_os("PATH").unwrap()).env("HOME",&base.0)
            .env("HACK_TEST_SCOPE",serde_json::to_string(&store.scope).unwrap())
            .args(["-e",r#"
                import {loadNativeProjectRun, saveNativeProjectRun} from "./src/backends/native-project-run.ts";
                const scope=JSON.parse(process.env.HACK_TEST_SCOPE);
                const previous=await loadNativeProjectRun(scope);
                if (previous?.direct?.phase!=="reserving" || previous.profiles.join(",")!=="debug,web") process.exit(2);
                await saveNativeProjectRun({...scope,expected:previous,run:{...previous,direct:{phase:"idle",boot:null}}});
            "#]).status().unwrap();
        assert!(status.success());
        assert!(store.check().is_none());
        let next = Store::open(&p, &h, Some("topic-a"), false).unwrap();
        let mut expected = run;
        expected.direct.phase = Phase::Idle;
        assert_eq!(next.run(), Some(&expected));
    }

    #[test]
    fn concurrent_operation_journal_and_replaced_locks_prevent_mutation() {
        let (_base, p, h) = fixture();
        let mut store = Store::open(&p, &h, None, true).unwrap();
        let mut run = sample(&store);
        store.save(run.clone()).unwrap();
        let held = store.acquire().unwrap();
        assert!(store.acquire().is_none());
        let name = store.path("restart.lock.operation");
        fs::rename(&name, store.path("old")).unwrap();
        let mut other = store.acquire().unwrap();
        assert!(held.check().is_none());
        drop(held);
        other.check().unwrap();
        other.release().unwrap();
        fs::write(store.path("down-hooks.json"), b"{}").unwrap();
        assert!(store.acquire().is_none());
        run.direct.phase = Phase::Running;
        run.direct.boot = Some(uuid().unwrap());
        assert!(store.save(run.clone()).is_none());
        run.direct.phase = Phase::Idle;
        run.direct.boot = None;
        run.profiles.clear();
        assert!(store.save(run).is_none());
    }
}
