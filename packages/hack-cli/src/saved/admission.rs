//! Authored start ownership, shared with the installed TypeScript reader.
//! Only create a fresh run. A prior intent, recovery, hooks, or a live owner
//! always wins. The long admission lease and short mutation lease are distinct.
use super::{lease::Lease, *};
use hack_runtime_core::provider::shared_https::Lease as HttpsLease;

#[derive(serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HttpsIntent {
    version: u8,
    kind: String,
    identity: HttpsLease,
}
use hack_runtime_core::provider::{graph::native, native_input::Review};
use std::{ffi::CString, sync::atomic::AtomicUsize};

pub(crate) struct Admission {
    ancestors: [Directory; 4],
    store: Directory,
    marker: Record,
    key: String,
    scope: Scope,
    admission: Lease,
    source: Option<Record>,
    start: Option<Record>,
    ready: Option<Record>,
    live: Option<Record>,
    https: Option<Record>,
    fingerprint: Option<EnvRecord>,
    run: String,
    namespace: String,
}

fn create_store(dir: &Directory) -> Option<(Directory, Directory, Record)> {
    dir.ensure_child(c".internal").ok()?;
    let parent = Directory::hold(&dir.path.join(".internal"), false)?;
    parent.ensure_child(c"native-authored-runs").ok()?;
    let store = Directory::hold(&parent.path.join("native-authored-runs"), true)?;
    let path = store.path.join(".gitignore");
    let marker = if absent(&path) {
        Record::create(&store, c".gitignore", b"*\n", 2)?
    } else {
        Record::read(&path, 2)?
    };
    if marker.bytes != b"*\n" {
        return None;
    }
    for held in [&store, &parent, dir] {
        held.check()?;
        held.file.sync_all().ok()?;
    }
    Some((parent, store, marker))
}

#[derive(serde::Serialize)]
struct Envelope<'a, T> {
    scope: &'a Scope,
    record: T,
}

impl Admission {
    pub(crate) fn begin(
        project: &Project,
        home: &Path,
        branch: Option<&str>,
        candidate: &Candidate,
        run: &str,
        signal: &AtomicUsize,
    ) -> Option<Self> {
        if project.dir != project.root.join(".hack") || !live_stop::hex(run, 32) {
            return None;
        }
        let selected = Selection::read(project, home, branch, candidate)?;
        selected.route_history_clear()?;
        if selected.run.is_some() {
            return None;
        }
        let key = selected.prefix.file_name()?.to_str()?.to_owned();
        let namespace = candidate
            .plan_with_branch(&project.root, branch)
            .ok()?
            .namespace;
        let root = Directory::hold(&project.root, false)?;
        let dir = Directory::hold(&project.dir, false)?;
        let native_home = Directory::hold(home, false)?;
        let scope = Scope {
            project_root: project.root.clone(),
            project_dir: project.dir.clone(),
            native_home: home.into(),
            branch: serde_json::to_value(branch).ok()?,
            directories: [root.id.clone(), dir.id.clone(), native_home.id.clone()],
        };
        selected.check()?;
        let (internal, store, marker) = create_store(&dir)?;
        let admission = Lease::acquire(&store, &format!("{key}.admission"), signal)?;
        let result = Self {
            ancestors: [root, dir, native_home, internal],
            store,
            marker,
            key,
            scope,
            admission,
            run: run.into(),
            namespace,
            source: None,
            start: None,
            ready: None,
            live: None,
            https: None,
            fingerprint: None,
        };
        result.check()?;
        Some(result)
    }

    fn path(&self, suffix: &str) -> PathBuf {
        self.store.path.join(format!("{}.{}", self.key, suffix))
    }
    fn https_path(&self) -> PathBuf {
        self.path(&format!("{}.https-lease.json", self.run))
    }
    pub(crate) fn namespace(&self) -> &str {
        &self.namespace
    }

    /// This small record is also the recovery contract for an older owner.
    /// Publish before a byte of the request can enter the control socket.
    pub(crate) fn record_https(&mut self, identity: &HttpsLease) -> Option<()> {
        if self.https.is_some()
            || self.ready.is_some()
            || !identity.valid()
            || identity.run != self.run
            || identity.namespace != self.namespace
            || identity.plan_id != self.reserved()?.review_id()
        {
            return None;
        }
        let intent = HttpsIntent {
            version: 1,
            kind: "native-authored-https-lease".into(),
            identity: identity.clone(),
        };
        let bytes = serde_json::to_vec(&intent).ok()?;
        self.https = Some(self.publish(
            &self.https_path(),
            &bytes,
            4096,
            &AtomicUsize::new(0),
            || Some(()),
        )?);
        self.check()
    }

    fn https_binding(&self, receipt: &Receipt) -> Option<()> {
        let assigned = receipt
            .resources()
            .values()
            .any(|resource| resource.routing.is_some());
        if assigned != self.https.is_some() {
            return None;
        }
        if let Some(file) = &self.https {
            let intent: HttpsIntent = serde_json::from_slice(file.contents()).ok()?;
            if intent.identity.owner != receipt.owner()
                || intent.identity.plan_id != receipt.review().review_id()
            {
                return None;
            }
        }
        Some(())
    }
    fn source_path(&self) -> PathBuf {
        self.store.path.join(format!("{}.source.json", self.run))
    }
    fn held(&self) -> Option<()> {
        for dir in &self.ancestors {
            dir.check()?;
        }
        self.store.check()?;
        self.marker.unchanged()?;
        self.admission.check()?;
        for suffix in [
            "recovery",
            "lock.recovery",
            "admission.recovery.recovery",
            "json.recovery.json",
            "json.recovery.json.pending",
            "hooks.json",
            "live-stop.json.settled",
        ] {
            absent(&self.path(suffix)).then_some(())?;
        }
        for suffix in ["takeover.json", "hook-stop.json"] {
            absent(&self.store.path.join(format!("{}.{}", self.run, suffix))).then_some(())?;
        }
        Some(())
    }
    pub(crate) fn check(&self) -> Option<()> {
        self.held()?;
        for (path, record) in [
            (self.source_path(), &self.source),
            (self.https_path(), &self.https),
            (self.path("start.json"), &self.start),
            (self.path("json"), &self.ready),
            (self.path("live-stop.json"), &self.live),
        ] {
            if let Some(pinned) = record {
                (path == pinned.path).then_some(())?;
                pinned.unchanged()?;
            } else {
                absent(&path).then_some(())?;
            }
        }
        self.admission.check()
    }

    fn publish(
        &self,
        path: &Path,
        bytes: &[u8],
        limit: usize,
        signal: &AtomicUsize,
        fresh: impl FnOnce() -> Option<()>,
    ) -> Option<Record> {
        self.check()?;
        let mut mutation = Lease::acquire(&self.store, &self.key, signal)?;
        fresh()?;
        mutation.check()?;
        self.check()?;
        let name = CString::new(path.file_name()?.to_str()?).ok()?;
        let record = Record::create(&self.store, &name, bytes, limit)?;
        self.held()?;
        record.unchanged()?;
        mutation.release()?;
        Some(record)
    }

    pub(crate) fn source(&mut self, bytes: &[u8], signal: &AtomicUsize) -> Option<PathBuf> {
        if self.source.is_some() {
            return None;
        }
        let path = self.source_path();
        self.source = Some(self.publish(&path, bytes, 1024 * 1024, signal, || Some(()))?);
        self.check()?;
        Some(path)
    }
    pub(crate) fn reserve(&mut self, review: &Review, signal: &AtomicUsize) -> Option<()> {
        self.source.as_ref()?;
        if self.start.is_some() {
            return None;
        }
        review
            .validate(hack_runtime_core::provider::native_input::Scope {
                namespace: &self.namespace,
                run: &self.run,
            })
            .ok()?;
        let bytes = serde_json::to_vec(&Envelope {
            scope: &self.scope,
            record: Start {
                version: 2,
                kind: "native-authored-project-start".into(),
                review,
            },
        })
        .ok()?;
        self.start = Some(self.publish(
            &self.path("start.json"),
            &bytes,
            RECORD_LIMIT,
            signal,
            || Some(()),
        )?);
        self.check()
    }
    /// Publish intent under the same admission as its source. The callback
    /// must return the Child as soon as spawn succeeds, before any other
    /// fallible work. Only this path can retract a reservation for which
    /// the OS never created an owner.
    pub(crate) fn dispatch<T>(
        &mut self,
        review: &Review,
        signal: &AtomicUsize,
        spawn: impl FnOnce(&Self) -> Option<T>,
    ) -> Option<T> {
        self.reserve(review, signal)?;
        if let Some(child) = spawn(self) {
            return Some(child);
        }
        let mut mutation = Lease::acquire(&self.store, &self.key, &AtomicUsize::new(0))?;
        self.check()?;
        mutation.check()?;
        self.start.as_ref()?.retire(&self.store)?;
        self.start = None;
        self.check()?;
        mutation.check()?;
        self.source.as_ref()?.retire(&self.store)?;
        self.source = None;
        mutation.release()?;
        None
    }
    fn reserved(&self) -> Option<Review> {
        let bytes = &self.start.as_ref()?.bytes;
        let start: Stored<Start<Review>> = serde_json::from_slice(bytes).ok()?;
        Some(start.record.review)
    }

    pub(crate) fn ready(
        &mut self,
        receipt: &Receipt,
        detached: bool,
        signal: &AtomicUsize,
        live: impl FnOnce() -> Option<()>,
    ) -> Option<()> {
        self.https_binding(receipt)?;
        if self.ready.is_some()
            || receipt.ready_run(&self.namespace).ok()? != self.run
            || receipt.review() != &self.reserved()?
        {
            return None;
        }
        let bytes = serde_json::to_vec(&Envelope {
            scope: &self.scope,
            record: Ready {
                version: 2,
                kind: "native-authored-project-run".into(),
                receipt: receipt.clone(),
                detached: detached.then_some(true),
            },
        })
        .ok()?;
        self.ready = Some(self.publish(&self.path("json"), &bytes, RECORD_LIMIT, signal, live)?);
        self.check()
    }

    pub(crate) fn publish_stop(
        &mut self,
        owner: &StopOwner,
        signal: &AtomicUsize,
        live: impl FnOnce() -> Option<()>,
    ) -> Option<()> {
        if self.live.is_some() {
            return None;
        }
        let bytes = owner.record(
            &self.scope,
            self.ready.as_ref()?,
            self.start.as_ref()?,
            self.source.as_ref()?,
        )?;
        self.live = Some(self.publish(
            &self.path("live-stop.json"),
            &bytes,
            RECORD_LIMIT,
            signal,
            live,
        )?);
        self.check()
    }

    /// Display attribution also lets the pool reader locate a checkout
    /// with pending recovery. Never follow or replace an existing owner.
    pub(crate) fn inventory(&self, candidate: &Candidate) -> Option<()> {
        self.ready.as_ref()?;
        self.check()?;
        if candidate.state_root != self.scope.native_home.join(".hack-local") {
            return None;
        }
        let mut dir = candidate.state_root.clone();
        let mut chain = vec![Directory::hold(&dir, true)?];
        for part in ["run", "native-graphs", &self.run] {
            dir.push(part);
            chain.push(Directory::hold(&dir, true)?);
        }
        let bytes = serde_json::to_vec(&serde_json::json!({
            "version":1,"run":self.run,"projectRoot":self.scope.project_root,
            "projectDir":self.scope.project_dir,"branch":self.scope.branch,
        }))
        .ok()?;
        if bytes.len() > 16 * 1024 {
            return None;
        }
        let destination = chain.last()?;
        let name = c"inventory-owner.json";
        let stage = CString::new(format!(
            ".inventory-{}.pending",
            crate::process::uuid().ok()?
        ))
        .ok()?;
        let staged = Record::create(destination, &stage, &bytes, 16 * 1024)?;
        let result = (|| {
            self.check()?;
            for entry in &chain {
                entry.check()?;
            }
            staged.unchanged()?;
            destination
                .publish_exclusive(&stage, name, &staged.file)
                .ok()?;
            Some(())
        })();
        if destination.names(&stage, &staged.before) {
            destination.unlink(&stage);
        }
        result?;
        destination.file.sync_all().ok()?;
        self.check()
    }

    fn pending(&self) -> bool {
        self.https.is_some()||self.start.is_some()||self.ready.is_some()||self.live.is_some()
            // A failed durability or identity check can follow an exclusive create.
            ||(self.source.is_some()&&!absent(&self.path("start.json")))
    }

    /// The stale-environment warning is advisory. Never replace a competing
    /// advisory file, and remove only the inode this admission published.
    pub(crate) fn remember(&mut self, bytes: &[u8]) -> Option<()> {
        if self.fingerprint.is_some() || bytes.is_empty() || bytes.len() > 256 * 1024 {
            return None;
        }
        self.check()?;
        let internal = &self.ancestors[3];
        internal.ensure_child(c"native-env-fingerprints").ok()?;
        let dir = &self.scope.project_dir;
        let branch = self.scope.branch.as_str();
        let before = EnvRecord::read(dir, branch)?;
        self.fingerprint = Some(before.publish(bytes, || self.check())?);
        self.check()
    }
    fn forget(&self) -> Option<()> {
        self.fingerprint.as_ref()?.forget()
    }

    /// Before handing the request to the runtime the source alone is safe
    /// to withdraw. Once reserved, leave the intent for proven cleanup.
    pub(crate) fn withdraw(&mut self) -> Option<()> {
        if self.start.is_some() {
            return None;
        }
        let mut mutation = Lease::acquire(&self.store, &self.key, &AtomicUsize::new(0))?;
        self.check()?;
        mutation.check()?;
        self.source.as_ref()?.retire(&self.store)?;
        self.source = None;
        mutation.release()?;
        self.check()
    }

    /// A response from the child is not sufficient. Require the runtime's
    /// own terminal journal and recheck all selected files before retirement.
    pub(crate) fn retire(
        &mut self,
        candidate: &Candidate,
        observed: Option<&Receipt>,
        removed: &Receipt,
        release: impl FnOnce(&HttpsLease) -> Option<()>,
    ) -> Option<()> {
        let ready = self
            .ready
            .as_ref()
            .map(|r| serde_json::from_slice::<Stored<Ready>>(&r.bytes))
            .transpose()
            .ok()?;
        let review = self.reserved()?;
        let mut mutation = Lease::acquire(&self.store, &self.key, &AtomicUsize::new(0))?;
        self.check()?;
        native::confirm_removal(
            candidate,
            &review,
            ready.as_ref().map(|r| &r.record.receipt).or(observed),
            removed,
        )
        .ok()?;
        if let Some(file) = &self.https {
            let intent: HttpsIntent = serde_json::from_slice(file.contents()).ok()?;
            if intent.identity.owner != removed.owner()
                || intent.identity.plan_id != review.review_id()
            {
                return None;
            }
            mutation.check()?;
            self.check()?;
            release(&intent.identity)?;
            self.check()?;
            mutation.check()?;
            file.retire(&self.store)?;
            self.https = None;
        }
        let _ = self.forget();
        // Remove the start last among the two run records. An interruption
        // must never leave a ready run with its startup proof missing.
        for slot in [0, 1, 2, 3] {
            mutation.check()?;
            self.check()?;
            let selected = match slot {
                0 => &mut self.live,
                1 => &mut self.ready,
                2 => &mut self.start,
                _ => &mut self.source,
            };
            if let Some(record) = selected {
                record.retire(&self.store)?;
                *selected = None;
            }
        }
        mutation.release()?;
        self.check()
    }

    pub(crate) fn release(mut self) -> Option<()> {
        self.check()?;
        if self.pending() {
            return None;
        }
        self.admission.release()
    }
}

impl Drop for Admission {
    fn drop(&mut self) {
        // Recovery proves that the interrupted admission belonged to this
        // run. Losing its owner record strands the checkout after a crash.
        if self.pending() {
            self.admission.retain();
        }
    }
}
