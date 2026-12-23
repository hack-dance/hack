//! Reconstruct a journal from its immutable intent, reservation and phase
//! markers. A hostname on disk is never enough to establish ownership.
use super::{
    Anchor, Directory, Entry, Intent, Marker, Reference, Release, Reservation, Store, files, hex,
};
use std::collections::BTreeMap;

#[derive(PartialEq)]
pub(super) struct Journal {
    pub intent: Intent,
    pub anchor: Anchor,
    pub reservation: Option<(Reservation, Anchor)>,
    pub armed: bool,
    pub complete: bool,
    pub retained: bool,
    pub stopped: bool,
    pub aborted: bool,
}
impl Journal {
    pub(super) fn marker(&self) -> Marker {
        Marker {
            version: 1,
            intent_hash: self.anchor.hash.clone(),
            reservation_hash: self.reservation.as_ref().map(|(_, a)| a.hash.clone()),
        }
    }
    pub(super) fn matches(&self, r: &Reference) -> bool {
        self.intent.attempt_id == r.attempt_id
            && self.intent.generation_identity == r.generation_identity
            && self.anchor == r.intent
            && self
                .reservation
                .as_ref()
                .is_some_and(|(_, a)| a == &r.reservation)
    }
    pub(super) fn uncertain(&self) -> bool {
        !self.stopped && (self.retained || (self.armed && !self.complete))
    }
}
pub(super) type Entries = BTreeMap<String, Entry>;
pub(super) struct Inventory {
    pub records: BTreeMap<String, Journal>,
    pub live: Entries,
    pub retired: Entries,
}
impl Inventory {
    pub(super) fn find(&self, r: &Reference) -> Option<&Journal> {
        self.records.get(&r.attempt_id).filter(|j| j.matches(r))
    }
    pub(super) fn held(&self, j: &Journal) -> Option<()> {
        (!j.aborted
            && j.reservation
                .as_ref()?
                .0
                .entries
                .iter()
                .all(|e| self.live.get(&e.claim.hostname) == Some(e)))
        .then_some(())
    }
}
impl Store {
    fn journal(
        &self,
        reader: &mut files::Read<'_>,
        id: &str,
        dir: &Directory,
    ) -> Option<Option<Journal>> {
        let Some((intent, anchor)) = reader.read::<Intent>(dir, "intent.json")? else {
            return files::names(dir)?
                .iter()
                .all(|n| n.strip_suffix(".tmp").is_some_and(|s| hex(s, 32)))
                .then_some(None);
        };
        if intent.version != 1
            || intent.attempt_id != id
            || !hex(&intent.generation_identity, 32)
            || intent.binding != self.binding
            || intent.owner != self.owner
            || !intent.claims.iter().all(|c| self.owns(c))
            || !intent
                .claims
                .windows(2)
                .all(|w| w[0].hostname < w[1].hostname)
        {
            return None;
        }
        let reservation = reader.read::<Reservation>(dir, "reserved.json")?;
        if let Some((r, _)) = &reservation
            && (r.version != 1
                || r.intent_hash != anchor.hash
                || !r.entries.iter().all(|e| e.anchor.valid())
                || !r.entries.iter().map(|e| &e.claim).eq(&intent.claims))
        {
            return None;
        }
        let mut marker = |name: &str| -> Option<bool> {
            let Some((value, _)) = reader.read::<Marker>(dir, name)? else {
                return Some(false);
            };
            (value.version == 1
                && (name == "aborted.json" || reservation.is_some())
                && value.intent_hash == anchor.hash
                && value.reservation_hash.as_ref() == reservation.as_ref().map(|(_, a)| &a.hash))
            .then_some(true)
        };
        let armed = marker("armed.json")?;
        let complete = marker("complete.json")?;
        let retained = marker("retained.json")?;
        let stopped = marker("stopped.json")?;
        let aborted = marker("aborted.json")?;
        if complete && !armed || aborted && (armed || complete || retained || stopped) {
            return None;
        }
        Some(Some(Journal {
            intent,
            anchor,
            reservation,
            armed,
            complete,
            retained,
            stopped,
            aborted,
        }))
    }
    fn releases(&self) -> Option<Entries> {
        let mut reader = self.files.reader();
        let mut retired = Entries::new();
        let dir = self.files.releases();
        for name in files::names(dir)? {
            if !hex(name.strip_suffix(".json")?, 64) {
                return None;
            }
            let (release, _) = reader.read::<Release>(dir, &name)??;
            if release.version != 1
                || release.binding != self.binding
                || release.owner != self.owner
            {
                return None;
            }
            for entry in release.entries {
                if !self.owns(&entry.claim) || !entry.anchor.valid() {
                    return None;
                }
                let key = entry.claim.claim_token.clone();
                if retired.get(&key).is_some_and(|old| *old != entry) {
                    return None;
                }
                retired.insert(key, entry);
            }
        }
        Some(retired)
    }
    pub(super) fn inventory(&mut self) -> Option<Inventory> {
        self.files.refresh()?;
        let mut reader = self.files.reader();
        let mut records = BTreeMap::new();
        for (id, dir) in self.files.attempts() {
            if let Some(j) = self.journal(&mut reader, id, dir)? {
                records.insert(id.clone(), j);
            }
        }
        let retired = self.releases()?;
        let mut live = Entries::new();
        for record in records.values().filter(|r| !r.aborted) {
            for (index, claim) in record.intent.claims.iter().enumerate() {
                let expected = record.reservation.as_ref().map(|(r, _)| &r.entries[index]);
                if let Some(old) = retired.get(&claim.claim_token) {
                    if old.claim != *claim || expected.is_some_and(|e| old != e) {
                        return None;
                    }
                    continue;
                }
                let Some(actual) = self
                    .files
                    .lookup(&claim.hostname)?
                    .filter(|e| e.claim == *claim)
                else {
                    if expected.is_some() {
                        return None;
                    }
                    continue;
                };
                if expected.is_some_and(|e| *e != actual)
                    || live.get(&claim.hostname).is_some_and(|old| *old != actual)
                {
                    return None;
                }
                live.insert(claim.hostname.clone(), actual);
            }
        }
        self.files.check()?;
        Some(Inventory {
            records,
            live,
            retired,
        })
    }
    // Released names may remain in a completed receipt as absence
    // obligations. Every active site must still have its exact reserved
    // claim, without a retirement or a later replacement.
    pub(crate) fn verify_active(
        &mut self,
        r: &Reference,
        names: &[String],
        sites: &[super::super::Site],
    ) -> Option<()> {
        let snapshot = self.inventory()?;
        let record = snapshot.find(r)?;
        if !record.complete
            || record.uncertain()
            || record.stopped
            || record.aborted
            || !record
                .intent
                .claims
                .iter()
                .map(|claim| &claim.hostname)
                .eq(names)
        {
            return None;
        }
        let entries = &record.reservation.as_ref()?.0.entries;
        for name in sites.iter().flat_map(|site| &site.hostnames) {
            let entry = entries.get(names.binary_search(name).ok()?)?;
            if snapshot.retired.contains_key(&entry.claim.claim_token)
                || snapshot.live.get(name) != Some(entry)
            {
                return None;
            }
        }
        Some(())
    }
    pub(crate) fn reopen(
        &mut self,
        r: &Reference,
        names: &[String],
        require_complete: bool,
    ) -> Option<()> {
        let snapshot = self.inventory()?;
        let record = snapshot.find(r)?;
        if require_complete
            && (!record.complete || record.retained || record.stopped || record.aborted)
        {
            return None;
        }
        record
            .intent
            .claims
            .iter()
            .map(|c| &c.hostname)
            .eq(names)
            .then_some(())
    }
}
