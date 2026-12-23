use super::{Entry, Reference, Release, Store, token};

pub(crate) enum Retirement<'a> {
    Verify(&'a [Reference]),
    Recover(&'a [Reference]),
    Release(&'a [String]),
}

impl Store {
    pub(super) fn record_release(&self, id: &str, entries: &[Entry]) -> Option<()> {
        self.files.release(
            id,
            &Release {
                version: 1,
                binding: self.binding.clone(),
                owner: self.owner.clone(),
                entries: entries.to_vec(),
            },
        )
    }

    /// Recovery is limited to the pending and current saved attempts. Verify
    /// absence again after stopping; a lookup failure is never absence.
    pub(crate) fn retire(
        &mut self,
        mode: Retirement<'_>,
        verify: impl FnOnce(&[String]) -> bool,
    ) -> Option<()> {
        let snapshot = self.inventory()?;
        let (keep, refs): (&[String], &[Reference]) = match &mode {
            Retirement::Release(keep) => (keep, &[]),
            Retirement::Recover(refs) | Retirement::Verify(refs) => (&[], refs),
        };
        for r in refs {
            snapshot.find(r)?;
        }
        if snapshot.records.values().any(|record| {
            record.uncertain()
                && !(matches!(mode, Retirement::Recover(_))
                    && refs.iter().any(|r| record.matches(r)))
        }) {
            return None;
        }
        let mut entries: Vec<_> = snapshot
            .live
            .iter()
            .filter(|(name, _)| !keep.contains(name))
            .map(|(_, e)| e.clone())
            .collect();
        // A crash can leave an exact file behind after a durable release.
        // The new owner of the same hostname must never be touched.
        for old in snapshot.retired.values() {
            if keep.contains(&old.claim.hostname) {
                continue;
            }
            let Some(actual) = self.files.lookup(&old.claim.hostname)? else {
                continue;
            };
            if actual.claim.owner != self.owner || actual.claim.claim_token != old.claim.claim_token
            {
                continue;
            }
            if actual != *old {
                return None;
            }
            if !entries.contains(old) {
                entries.push(actual);
            }
        }
        let names = entries
            .iter()
            .map(|e| e.claim.hostname.clone())
            .collect::<Vec<_>>();
        self.files.check()?;
        if !verify(&names) {
            return None;
        }
        let latest = self.inventory()?;
        if latest.records != snapshot.records
            || latest.live != snapshot.live
            || latest.retired != snapshot.retired
        {
            return None;
        }
        if matches!(mode, Retirement::Verify(_)) {
            return Some(());
        }
        for record in latest.records.values() {
            if !record.stopped && !record.aborted && refs.iter().any(|r| record.matches(r)) {
                self.files
                    .append(&record.intent.attempt_id, "stopped.json", &record.marker())?;
            }
        }
        self.record_release(&token()?, &entries)?;
        self.files.remove(&entries)
    }
}
