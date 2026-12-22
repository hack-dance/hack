//! A checkout mountpoint changes its parent's source metadata. Only the
//! reviewed directory creation can account for that change. The runtime
//! always receives the complete, freshly reviewed plan.
use super::{
    super::{Store, review::Review, submit::Start},
    Plan,
};
use hack_runtime_core::project::PlanData;
use std::{collections::BTreeSet, path::Path};

pub(in crate::native::direct) enum Prepared {
    Original,
    Pool,
    Created(Box<Review>),
}

struct Change<'a> {
    leaves: BTreeSet<&'a str>,
    parents: BTreeSet<&'a str>,
}

impl Change<'_> {
    // Compare every runtime field except metadata changed by mkdir.
    // This projection stays local and cannot be passed to the runtime.
    fn comparison(&self, mut plan: PlanData) -> Option<Vec<u8>> {
        let inventory = &mut plan.source_selection;
        // Derived from entries, ignore files, and excluded paths.
        inventory.metadata_sha256.clear();
        inventory
            .excluded_paths
            .retain(|p| !self.leaves.contains(p.as_str()));
        inventory.entries.retain_mut(|e| {
            if e.kind == "directory" {
                if self.leaves.contains(e.path.as_str()) {
                    return false;
                }
                if self.parents.contains(e.path.as_str()) {
                    e.modified_nanos = 0;
                    e.bytes = 0;
                }
            }
            true
        });
        serde_json::to_vec(&plan).ok()
    }

    fn read(&self, start: &Start<'_>, store: &Store, plan: &Plan) -> Option<(Review, Vec<u8>)> {
        let mut comparison = None;
        start.client.check(store)?;
        start.lock.check()?;
        plan.current(start.client.project)?;
        let review = start.launch.options.review_with(
            start.launch.candidate,
            start.client.signal,
            |data| {
                comparison = Some(self.comparison(data)?);
                Some(())
            },
        )?;
        plan.current(start.client.project)?;
        start.lock.check()?;
        start.client.check(store)?;
        Some((review, comparison?))
    }
}

impl Start<'_> {
    pub(in crate::native::direct) fn prepare_directories(
        &self,
        store: &Store,
        detached: bool,
    ) -> Option<Prepared> {
        let Some(source) = self.review.input.compose() else {
            return Some(Prepared::Original);
        };
        let plan = &source.local;
        let directories = plan.mounts.directories();
        let leaves: BTreeSet<_> = directories.missing().collect();
        if leaves.is_empty() {
            return Some(Prepared::Original);
        }
        let parents = leaves
            .iter()
            .filter_map(|&p| Path::new(p).parent()?.to_str())
            .collect();
        let change = Change { leaves, parents };

        let proposal = self.proposal(store, detached)?;
        if store.run().is_none() && !self.eligible(store, &proposal)? {
            return Some(Prepared::Pool);
        }
        let (before, original) = change.read(self, store, plan)?;
        if before != *self.review {
            return None;
        }
        let observe = || {
            let (after, project) = change.read(self, store, plan)?;
            // The first review shares the creator's receipt. A second
            // preflight observation can only describe the absent leaf.
            if project != original
                || after.input != self.review.input
                || after.namespace != before.namespace
                || after.profiles != before.profiles
                || after.routes != before.routes
                || after.https != before.https
            {
                return None;
            }
            Some(after)
        };
        directories.prepare(|| observe().map(drop))?;
        let mut next = observe()?;
        next.input.compose_mut()?.local.bind(plan)?;
        Some(Prepared::Created(Box::new(next)))
    }
}
