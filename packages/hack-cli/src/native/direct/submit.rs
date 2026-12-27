//! Only a public normalized document crosses the file boundary. The runtime
//! receives managed values over the private input of that exact request.
#[cfg(all(test, direct_project))]
mod runtime;

use super::{
    Call, Client, Run, Store, config, input,
    review::{FILE, Options, Review},
    status::Status,
};
use crate::{
    process::uuid,
    saved::{
        Directory, Record,
        direct::{Operation, Phase},
    },
};
use hack_runtime_core::{Candidate, provider::image_policy::ImagePolicy};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{collections::BTreeMap, path::Path};

struct Document {
    home: Directory,
    dir: Directory,
    file: Record,
}
impl Document {
    fn publish(home: &Path, review: &Review) -> Option<Self> {
        let normalized = &review.input.compose()?.normalized;
        let home = Directory::hold(home, true)?;
        let dir = home.claim_child(&format!(".direct-review-{}", uuid().ok()?))??;
        let Some(file) = Record::create(&dir, c"compose.json", normalized, 256 * 1024) else {
            let _ = home.retire_child(&dir);
            return None;
        };
        Some(Self { home, dir, file })
    }
    fn check(&self) -> Option<()> {
        self.home.check()?;
        self.dir.check()?;
        self.file.unchanged()
    }
}
impl Drop for Document {
    fn drop(&mut self) {
        if self.file.retire(&self.dir).is_some() {
            let _ = self.home.retire_child(&self.dir);
        }
    }
}

#[derive(Serialize)]
struct Payload<'a> {
    input: Input<'a>,
}
#[derive(Serialize)]
struct Input<'a> {
    compose_file: &'static str,
    normalized_file: &'a Path,
    original: &'a str,
    plan: &'a str,
    profiles: &'a [String],
    shared_source: bool,
    https: bool,
    environment: &'a BTreeMap<String, input::Values>,
    #[serde(skip_serializing_if = "Option::is_none")]
    builds: Option<&'a input::build::Builds>,
}

// A capability reply is valid only for a pure check without a build map.
// Older runtimes give an ordinary negative eligibility reply for this plan.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BuildProbe {
    eligible: bool,
    #[serde(default, deserialize_with = "confirmed_builder")]
    oci_builds: bool,
}

// Missing is the legacy reply. An explicit false, null or non-boolean is
// not a response in either protocol and cannot authorize a second engine.
fn confirmed_builder<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    if bool::deserialize(d)? {
        Ok(true)
    } else {
        Err(serde::de::Error::custom("invalid build capability"))
    }
}

enum Action {
    BuildProbe,
    Check,
    Enroll,
    Up,
    Restart,
}

impl Action {
    fn name(&self) -> &'static str {
        match self {
            Self::BuildProbe | Self::Check => "check",
            Self::Enroll => "enroll",
            Self::Up => "up",
            Self::Restart => "restart",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    eligible: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Enrollment {
    enrolled: bool,
}

pub(super) struct Launch<'a> {
    pub candidate: &'a Candidate,
    pub options: Options<'a>,
    pub shared_source: bool,
    pub timeout_ms: u64,
    pub tag_mode: Option<&'a str>,
}

impl Launch<'_> {
    pub(super) fn flags(&self) -> Option<Vec<String>> {
        let mut flags = config::images::flags()?;
        if let Some(mode) = self.tag_mode {
            if !matches!(mode, "refresh" | "offline") {
                return None;
            }
            flags.extend(["--image-tag-mode".to_owned(), mode.to_owned()]);
        }
        ImagePolicy::from_flags(&flags.iter().map(String::as_str).collect::<Vec<_>>()).ok()?;
        Some(flags)
    }
    pub fn review(&self, client: &Client<'_>) -> Option<Review> {
        self.flags()?;
        if !(60_000..=super::prepare::MAX_START_MS).contains(&self.timeout_ms)
            || client.branch != self.options.branch
        {
            return None;
        }
        self.options.review(self.candidate, client.signal)
    }
}

pub(super) struct Start<'a> {
    pub launch: &'a Launch<'a>,
    pub client: &'a Client<'a>,
    pub review: &'a Review,
    pub lock: &'a Operation,
}
impl Start<'_> {
    pub fn routes(&self) -> Option<Option<crate::native::https::DirectRoutes>> {
        crate::native::https::DirectRoutes::prepare(
            &self.client.project.root,
            self.client.home,
            self.launch.options.name,
            self.review.https,
            &self.review.routes,
        )
    }
    pub fn current(&self, store: &Store) -> Option<()> {
        self.client.check(store)?;
        self.lock.check()?;
        #[cfg(direct_authored)]
        if let input::Source::Authored(snapshot) = &self.review.input.source {
            snapshot.check(self.launch.candidate, self.client.signal)?;
            if let Some(prior) = store.run()
                && prior.direct.phase == Phase::Idle
                && prior.host_processes.is_some()
            {
                crate::compose::NativeHooks::retired_processes(
                    self.client.project,
                    self.client.branch,
                    prior,
                )?;
            }
        }
        (store.authored() == self.review.input.compose().is_none()
            && self.review.namespace == store.namespace
            && &self.launch.review(self.client)? == self.review)
            .then_some(())?;
        self.lock.check()?;
        self.client.check(store)
    }

    fn request<T: DeserializeOwned>(&self, store: &Store, run: &Run, kind: Action) -> Option<T> {
        let action = kind.name();
        let review = self.review;
        if run.namespace != review.namespace
            || run.profiles != review.profiles
            || (run.direct.phase != Phase::Running && run.plan_id != review.id)
            || run.effective_env_name != review.input.name
            || run.unmanaged_environment != review.input.unmanaged
            || run.base_only_environment != review.input.base_only
            || run.runtime_metadata != self.launch.options.metadata
        {
            return None;
        }
        #[cfg(direct_authored)]
        if let input::Source::Authored(snapshot) = &review.input.source {
            let details = snapshot.payload(review, self.launch.shared_source);
            return self.submit(store, run, action, details, || {
                snapshot.check(self.launch.candidate, self.client.signal)?;
                if matches!(action, "up" | "restart") {
                    snapshot.confirm_processes(self.client, run, &review.id)?;
                }
                Some(())
            });
        }
        let doc = Document::publish(self.client.home, review)?;
        let file = doc.dir.path().join("compose.json");
        let mut input = Input::new(&file, review, self.launch.shared_source)?;
        if matches!(kind, Action::BuildProbe) {
            input.builds.take()?;
        }
        self.submit(store, run, action, Payload { input }, || doc.check())
    }

    fn submit<T: DeserializeOwned>(
        &self,
        store: &Store,
        run: &Run,
        action: &str,
        details: impl Serialize,
        check: impl Fn() -> Option<()>,
    ) -> Option<T> {
        let timeout_ms = match action {
            "up" => self.launch.timeout_ms,
            // In-place restart uses the existing guest and its shorter control deadline.
            "restart" => self.launch.timeout_ms.min(super::prepare::MAX_RESTART_MS),
            _ => 30_000,
        };
        let flags = self.launch.flags()?;
        let reply = self.client.send(
            store,
            run,
            Call {
                action,
                flags: &flags,
                details,
                timeout_ms,
                held: Some(self.lock),
            },
            || {
                self.current(store)?;
                if self.launch.flags()? != flags {
                    return None;
                }
                check()
            },
        )?;
        self.lock.check()?;
        check()?;
        Some(reply)
    }

    pub fn eligible(&self, store: &Store, run: &Run) -> Option<bool> {
        if self
            .review
            .input
            .compose()
            .is_some_and(|c| !c.builds.is_empty())
        {
            let probe: BuildProbe = self.request(store, run, Action::BuildProbe)?;
            // The placeholder can never be a runnable image. A positive
            // reply here is ambiguous, so do not try another engine.
            if probe.eligible {
                return None;
            }
            self.current(store)?;
            if !probe.oci_builds {
                return Some(false);
            }
        }
        let selection: Selection = self.request(store, run, Action::Check)?;
        self.current(store)?;
        Some(selection.eligible)
    }

    pub fn enroll(&self, store: &Store, run: &Run) -> Option<()> {
        if run.direct.phase != Phase::Reserving {
            return None;
        }
        let result: Enrollment = self.request(store, run, Action::Enroll)?;
        result.enrolled.then_some(())
    }

    pub fn start(&self, store: &Store, run: &Run, restart: bool) -> Option<Status> {
        if run.direct.phase != Phase::Running && (restart || run.direct.phase != Phase::Starting) {
            return None;
        }
        let result: Status = self.request(
            store,
            run,
            if restart { Action::Restart } else { Action::Up },
        )?;
        result.check(run)?;
        self.confirm(&result)?;
        Some(result)
    }

    pub fn confirm(&self, result: &Status) -> Option<()> {
        if !result.ready()
            || (self.review.https.is_some() && !result.routes_match(&self.review.routes))
            || result
                .services
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                != self.review.input.services.iter().collect()
        {
            return None;
        }
        Some(())
    }
}

impl<'a> Input<'a> {
    fn new(file: &'a Path, review: &'a Review, shared_source: bool) -> Option<Self> {
        let source = review.input.compose()?;
        Some(Self {
            compose_file: FILE,
            normalized_file: file,
            original: &source.original,
            plan: &review.id,
            profiles: &review.profiles,
            shared_source,
            https: review.https.is_some(),
            environment: &source.environment,
            builds: (!source.builds.is_empty()).then_some(&source.builds),
        })
    }
}
