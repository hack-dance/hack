//! A fresh graph resolves every selected workload once. The public source
//! file carries metadata only. The private document and the advisory digests
//! are derived from the same source keys after admission.
mod storage;
use super::*;
use crate::{config::GraphPlan, native::https::Publication};
use hack_runtime_core::provider::{
    graph::native::selection, managed_environment::StartupInput, native_input::Review,
};
use serde_json::json;
use storage::Storage;

pub(crate) struct Draft {
    pub(crate) plan: GraphPlan,
    storage: Storage,
    pub(crate) publication: Option<Publication>,
    selection: Selectors,
    run: String,
    bytes: Vec<u8>,
    preview: selection::Preview,
    deadline: Instant,
}
pub(crate) struct Launch {
    attempted: bool,
    plan: GraphPlan,
    storage: Storage,
    pub(crate) publication: Option<Publication>,
    selection: Selectors,
    run: String,
    bytes: Vec<u8>,
    preview: selection::Selected,
    deadline: Instant,
}
pub(crate) struct Delivery {
    pub input: Option<StartupInput>,
    pub fingerprint: Vec<u8>,
}

impl Requested {
    pub(crate) fn start(
        &self,
        project: &Project,
        branch: Option<&str>,
        candidate: &Candidate,
        deadline: Instant,
        signal: &AtomicUsize,
    ) -> Option<Result<Draft, String>> {
        let mut id = [0u8; 16];
        getrandom::fill(&mut id).ok()?;
        let draft = self.for_run(
            project,
            branch,
            candidate,
            deadline,
            signal,
            format!("{:032x}", u128::from_be_bytes(id)),
        )?;
        if let Some(issue) = draft.plan.external_issue() {
            draft.check(candidate, signal)?;
            return Some(Err(issue.to_owned()));
        }
        draft.preflight(signal).map(Ok)
    }
    pub(crate) fn for_run(
        &self,
        project: &Project,
        branch: Option<&str>,
        candidate: &Candidate,
        deadline: Instant,
        signal: &AtomicUsize,
        run: String,
    ) -> Option<Draft> {
        if !lower_hex(&run, 32) {
            return None;
        }
        let profiles = self
            .profiles
            .as_ref()
            .map(|names| names.iter().cloned().collect::<Vec<_>>());
        let selection = Selectors {
            profiles,
            overlay: self.overlay.clone(),
        };
        let profiles = selection.profiles.as_deref().unwrap_or_default();
        let plan = GraphPlan::for_start(project, branch, profiles, self.overlay.clone(), signal)?;
        if plan.plan.host.is_some() || plan.plan.host_bindings.is_some() {
            return None;
        }
        let publication = match plan.route.as_ref() {
            Some((route, preferred)) => Some(Publication::prepare(
                &project.root,
                &plan.plan.name,
                route,
                preferred,
                candidate,
            )?),
            None => None,
        };
        let storage = Storage::select(&plan.plan, &candidate.executable)?;
        let domain = plan.domain();
        let preview = selection::preview(
            candidate,
            selection::Options {
                project: &project.root,
                branch,
                run: &run,
                profiles,
                explicit_overlay: self.overlay.clone(),
                metadata: serde_json::from_value(plan.metadata.clone()).ok()?,
                deadline,
                publish_route: publication.is_some(),
                global_domain: domain,
            },
        )
        .ok()?;
        let identity = preview.authored_review().compiler_identity();
        if identity.semantic_hash != plan.semantic_hash
            || identity.local_resolution_hash != plan.local_hash
            || identity.selected_profiles != plan.plan.selected_profiles
            || identity.image_pins_hash.is_some()
        {
            return None;
        }
        let overlay = match &self.overlay {
            None => json!("inherit"),
            Some(None) => json!("base"),
            Some(Some(name)) => json!({"named":name}),
        };
        #[derive(Serialize)]
        struct Source<'a> {
            version: u8,
            kind: &'static str,
            project: &'a Path,
            branch: Option<&'a str>,
            run: &'a str,
            profiles: &'a [String],
            overlay: Value,
            env_metadata: &'a Value,
            #[serde(skip_serializing_if = "Option::is_none")]
            global_domain: Option<&'a str>,
            #[serde(skip_serializing_if = "std::ops::Not::not")]
            publish_route: bool,
        }
        let bytes = serde_json::to_vec(&Source {
            version: 2,
            kind: "native-graph-source",
            project: &project.root,
            branch,
            run: &run,
            profiles,
            overlay,
            env_metadata: &plan.metadata,
            global_domain: domain,
            publish_route: publication.is_some(),
        })
        .ok()?;
        if bytes.len() > 1024 * 1024 {
            return None;
        }
        let launch = Draft {
            publication,
            storage,
            plan,
            selection,
            run,
            bytes,
            preview,
            deadline,
        };
        launch.check(candidate, signal)?;
        Some(launch)
    }
}
impl Draft {
    /// Reject unreadable inputs before boot or stopping the old generation.
    /// Retain only the selection proof during pulls and pool preparation.
    pub(crate) fn preflight(mut self, signal: &AtomicUsize) -> Option<Self> {
        self.plan.open_managed(signal)?;
        self.plan.forget_values();
        Some(self)
    }

    pub(crate) fn address(&self) -> Option<&str> {
        self.publication.as_ref().map(|p| p.address.as_str())
    }
    pub(crate) fn route_identity(&self) -> Option<[u8; 32]> {
        self.publication.as_ref().map(|p| p.identity)
    }
    pub(crate) fn storage_identity(&self) -> Option<[u8; 32]> {
        self.storage.identity()
    }
    pub(crate) fn check_artifacts(
        &self,
        candidate: &Candidate,
        signal: &AtomicUsize,
    ) -> Option<()> {
        if let Some(published) = &self.publication {
            published.check(candidate)?;
        }
        self.storage.check(&candidate.executable)?;
        self.plan.check(signal)
    }
    pub(crate) fn run(&self) -> &str {
        &self.run
    }
    pub(crate) fn review(&self) -> &Review {
        self.preview.authored_review()
    }
    pub(crate) fn check(&self, candidate: &Candidate, signal: &AtomicUsize) -> Option<()> {
        self.check_artifacts(candidate, signal)?;
        self.preview.assert_fresh(candidate).ok()?;
        (signal.load(Ordering::Relaxed) == 0 && Instant::now() < self.deadline).then_some(())
    }
    pub(crate) fn resolve(
        self,
        candidate: &Candidate,
        pins: &hack_runtime_core::project::native::ImagePins,
    ) -> Option<Launch> {
        let preview = self.preview.resolve(candidate, pins).ok()?;
        let bytes = if pins.is_empty() {
            self.bytes
        } else {
            let mut source: Value = serde_json::from_slice(&self.bytes).ok()?;
            source["image_pins"] = serde_json::to_value(pins).ok()?;
            let bytes = serde_json::to_vec(&source).ok()?;
            if bytes.len() > 1024 * 1024 {
                return None;
            }
            bytes
        };
        Some(Launch {
            attempted: false,
            storage: self.storage,
            publication: self.publication,
            plan: self.plan,
            selection: self.selection,
            run: self.run,
            bytes,
            preview,
            deadline: self.deadline,
        })
    }
}
impl Launch {
    pub(crate) fn private_input(&self) -> bool {
        self.plan.private_input()
    }
    pub(crate) fn accepts(&self, bytes: &[u8]) -> Option<()> {
        let entry = Entry::read(bytes)?;
        (entry.run == self.run
            && entry.selection == self.selection
            && self.plan.matches_services(&entry.fingerprint.services))
        .then_some(())
    }

    pub(crate) fn storage_args(&self, cmd: &mut std::process::Command) {
        self.storage.arguments(cmd);
    }
    pub(crate) fn root(&self) -> &Path {
        self.preview.project_root()
    }
    pub(crate) fn run(&self) -> &str {
        &self.run
    }
    pub(crate) fn source(&self) -> &[u8] {
        &self.bytes
    }
    pub(crate) fn review(&self) -> &Review {
        self.preview.review()
    }
    pub(crate) fn check(&self, candidate: &Candidate, signal: &AtomicUsize) -> Option<()> {
        if let Some(published) = &self.publication {
            published.check(candidate)?;
        }
        self.storage.check(&candidate.executable)?;
        self.plan.check(signal)?;
        self.preview.assert_fresh(candidate).ok()?;
        (signal.load(Ordering::Relaxed) == 0 && Instant::now() < self.deadline).then_some(())
    }

    pub(crate) fn delivery(
        &mut self,
        candidate: &Candidate,
        signal: &AtomicUsize,
    ) -> Option<Delivery> {
        if std::mem::replace(&mut self.attempted, true) {
            return None;
        }
        self.check(candidate, signal)?;
        self.plan.open_managed(signal)?;
        let values = self.plan.values()?;
        self.plan.forget_values();
        let mut salt = [0u8; 16];
        getrandom::fill(&mut salt).ok()?;
        let services = values
            .iter()
            .map(|(service, sources)| Some((service.clone(), service_digest(&salt, sources)?)))
            .collect::<Option<BTreeMap<_, _>>>()?;
        let input =
            StartupInput::prepare(self.review().review_id(), &self.run, self.deadline, values)
                .ok()?;
        let mut fingerprint = serde_json::to_vec(&Entry {
            version: 1,
            owner: "authored".into(),
            run: self.run.clone(),
            selection: self.selection.clone(),
            fingerprint: Fingerprint {
                version: 1,
                salt: format!("{:032x}", u128::from_be_bytes(salt)),
                services,
            },
        })
        .ok()?;
        fingerprint.push(b'\n');
        self.accepts(&fingerprint)?;
        if input.is_some() != self.private_input() {
            return None;
        }
        self.check(candidate, signal)?;
        Some(Delivery { input, fingerprint })
    }
}
