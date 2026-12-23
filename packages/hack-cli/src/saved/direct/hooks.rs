//! Shared with native-project-down-hooks.ts. A started phase might already
//! have run. Its process can finish the claim, but a later CLI must never
//! replay it, even when the project has stopped.
use super::{Operation, Phase, Record, Store, absent, hex};
use serde::{Deserialize, Serialize};
use std::{ffi::CString, io};

const LIMIT: usize = 1024;
const KIND: &str = "hack.native-project-down-hooks";

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Step {
    Owed,
    BeforeStarted,
    BeforeFailed,
    AfterOwed,
    AfterStarted,
    Complete,
}

impl Step {
    fn started(self) -> bool {
        matches!(self, Self::BeforeStarted | Self::AfterStarted)
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Entry {
    version: u8,
    kind: String,
    run: String,
    generation: String,
    state: Step,
}

#[derive(Clone, Copy)]
pub(crate) enum Caller<'a> {
    Command(bool),
    Owner(&'a str),
}

pub(crate) struct Journal(Option<(Record, Entry)>);

impl Journal {
    fn snapshot(store: &Store) -> Option<Self> {
        let path = store.path("down-hooks.json");
        if absent(&path) {
            return Some(Self(None));
        }
        let record = Record::read(&path, LIMIT)?;
        let item: Entry = serde_json::from_slice(record.contents()).ok()?;
        if item.version != 1
            || item.kind != KIND
            || !hex(&item.run, 32)
            || !hex(&item.generation, 32)
            || item.run != store.run()?.run
        {
            return None;
        }
        record.unchanged()?;
        Some(Self(Some((record, item))))
    }
    fn unchanged(&self, store: &Store) -> Option<()> {
        match &self.0 {
            None => absent(&store.path("down-hooks.json")).then_some(()),
            Some((record, item)) => {
                if item.run != store.run()?.run {
                    return None;
                }
                record.unchanged()
            }
        }
    }
    pub fn load(store: &Store) -> Option<Self> {
        let journal = Self::read(store)?;
        (!journal.step().is_some_and(Step::started)).then_some(journal)
    }

    pub fn interrupted(store: &Store) -> Option<bool> {
        let active = store.path("restart.lock.operation");
        if !absent(&active) {
            return Some(false);
        }
        let pending = Self::read(store)?.step().is_some_and(Step::started);
        Some(pending && absent(&active))
    }

    fn read(store: &Store) -> Option<Self> {
        let unlocked = || {
            store.check()?;
            absent(&store.path("down-hooks.lock")).then_some(())
        };
        unlocked()?;
        let journal = Self::snapshot(store)?;
        unlocked()?;
        journal.unchanged(store)?;
        Some(journal)
    }

    pub fn step(&self) -> Option<Step> {
        self.0.as_ref().map(|(_, item)| item.state)
    }

    fn replace(&mut self, store: &Store, operation: &Operation, next: Option<Entry>) -> Option<()> {
        if !operation.belongs(&store.root, &store.key) {
            return None;
        }
        let current = || {
            operation.check()?;
            store.check()?;
            self.unchanged(store)
        };
        current()?;
        let target = CString::new(format!("{}.down-hooks.json", store.key)).ok()?;
        let lock = store
            .root
            .claim_child(&format!("{}.down-hooks.lock", store.key))??;
        let write = (|| {
            let verify = || {
                lock.check()?;
                current()
            };
            verify()?;
            match &next {
                None => {
                    self.0.as_ref()?;
                    store.root.unlink(&target);
                }
                Some(entry) if self.0.is_none() => {
                    store
                        .root
                        .publish_json(target.to_str().ok()?, entry, LIMIT)?;
                }
                Some(entry) => {
                    let bytes = serde_json::to_vec(entry).ok()?;
                    if bytes.len() > LIMIT {
                        return None;
                    }
                    store
                        .root
                        .replace(&target, &bytes, || {
                            verify().ok_or_else(|| io::ErrorKind::InvalidData.into())
                        })
                        .ok()?;
                }
            }
            store.root.sync().ok()?;
            lock.check()?;
            let published = Self::snapshot(store)?;
            if published.0.as_ref().map(|(_, e)| e) != next.as_ref() {
                return None;
            }
            Some(published)
        })();
        store.root.retire_child(&lock)?;
        *self = write?;
        operation.check()?;
        store.check()?;
        self.unchanged(store)
    }

    // An explicit down claims the phase with a new generation. The
    // foreground owner may only consume a claim it placed itself.
    fn entry(store: &Store, generation: String, state: Step) -> Option<Entry> {
        Some(Entry {
            version: 1,
            kind: KIND.into(),
            run: store.run()?.run.clone(),
            generation,
            state,
        })
    }

    fn check(&self, store: &Store, operation: &Operation) -> Option<()> {
        operation.check()?;
        store.check()?;
        absent(&store.path("down-hooks.lock")).then_some(())?;
        self.unchanged(store)
    }

    pub fn owe(store: &Store, operation: &Operation, generation: &str) -> Option<()> {
        if !hex(generation, 32) || store.run()?.direct.phase != Phase::Running {
            return None;
        }
        let mut journal = Self::load(store)?;
        if journal.step().is_some() {
            return None;
        }
        let entry = Self::entry(store, generation.to_owned(), Step::Owed)?;
        journal.replace(store, operation, Some(entry))
    }

    fn owned(&self, caller: Caller<'_>) -> bool {
        match caller {
            Caller::Command(_) => true,
            Caller::Owner(key) => self
                .0
                .as_ref()
                .is_some_and(|(_, entry)| entry.generation == key),
        }
    }

    fn generation(caller: Caller<'_>) -> Option<String> {
        match caller {
            Caller::Command(_) => Some(crate::process::uuid().ok()?.replace('-', "")),
            Caller::Owner(key) => Some(key.to_owned()),
        }
    }

    pub fn before<E>(
        &mut self,
        store: &Store,
        operation: &Operation,
        caller: Caller<'_>,
        commands: impl FnOnce(&dyn Fn() -> Option<()>) -> Result<(), E>,
    ) -> Option<Result<(), E>> {
        self.check(store, operation)?;
        let should_run = match self.step() {
            Some(Step::Owed) => self.owned(caller),
            None => matches!(caller, Caller::Command(true)),
            _ => false,
        };
        if !should_run {
            return Some(Ok(()));
        }
        if store.run()?.direct.phase != Phase::Running {
            return None;
        }
        let prior = self.0.as_ref().map(|(_, item)| item.clone());
        let generation = Self::generation(caller)?;
        let claimed = Self::entry(store, generation, Step::BeforeStarted)?;
        self.replace(store, operation, Some(claimed.clone()))?;
        let result = commands(&|| self.check(store, operation));
        let next = if result.is_ok() {
            Some(Entry {
                state: Step::AfterOwed,
                ..claimed
            })
        } else if matches!(caller, Caller::Owner(_)) {
            Some(Entry {
                state: Step::BeforeFailed,
                ..claimed
            })
        } else {
            prior
        };
        self.replace(store, operation, next)?;
        Some(result)
    }

    pub fn after<E>(
        &mut self,
        store: &Store,
        operation: &Operation,
        caller: Caller<'_>,
        commands: impl FnOnce(&dyn Fn() -> Option<()>) -> Result<(), E>,
    ) -> Option<Result<(), E>> {
        self.check(store, operation)?;
        if !self.owned(caller) || self.step() != Some(Step::AfterOwed) {
            return Some(Ok(()));
        }
        if store.run()?.direct.phase != Phase::Idle {
            return None;
        }
        let claimed = Self::entry(store, Self::generation(caller)?, Step::AfterStarted)?;
        self.replace(store, operation, Some(claimed.clone()))?;
        let result = commands(&|| self.check(store, operation));
        self.replace(
            store,
            operation,
            Some(Entry {
                state: Step::Complete,
                ..claimed
            }),
        )?;
        Some(result)
    }

    pub(super) fn available(store: &Store) -> Option<()> {
        let current = Self::load(store)?;
        if current.step().is_some()
            && !matches!(store.run()?.direct.phase, Phase::Idle | Phase::Running)
        {
            return None;
        }
        Some(())
    }

    pub fn admit(store: &Store, operation: &Operation) -> Option<()> {
        let mut current = Self::load(store)?;
        if current.step().is_none() {
            return Some(());
        }
        if store.run()?.direct.phase != Phase::Idle {
            return None;
        }
        current.replace(store, operation, None)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::saved::direct::tests::{fixture, sample};
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };

    fn entry(store: &Store, state: Step) -> Entry {
        Entry {
            version: 1,
            kind: KIND.into(),
            run: store.run().unwrap().run.clone(),
            generation: "a".repeat(32),
            state,
        }
    }
    fn idle(store: &mut Store) {
        let mut run = sample(store);
        store.save(run.clone()).unwrap();
        run.direct.phase = Phase::Idle;
        store.save(run).unwrap();
    }

    #[test]
    fn interrupted_claims_bad_records_and_substitutions_are_never_superseded() {
        for mode in [
            "before", "after", "open", "locked", "other", "link", "replaced", "complete",
        ] {
            let (_base, p, h) = fixture();
            let mut store = Store::open(&p, &h, None, true).unwrap();
            idle(&mut store);
            let mut state = entry(
                &store,
                match mode {
                    "before" => Step::BeforeStarted,
                    "after" => Step::AfterStarted,
                    _ => Step::Complete,
                },
            );
            if mode == "other" {
                state.run = "b".repeat(32);
            }
            let path = store.path("down-hooks.json");
            let write = || {
                store
                    .root
                    .publish_json(path.file_name().unwrap().to_str().unwrap(), &state, LIMIT)
                    .unwrap()
            };
            write();
            if mode == "open" {
                fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            }
            if mode == "locked" {
                fs::create_dir(store.path("down-hooks.lock")).unwrap();
            }
            if mode == "link" {
                let other = path.with_extension("other");
                fs::rename(&path, &other).unwrap();
                symlink(other, &path).unwrap();
            }
            if mode == "replaced" {
                let held = store.acquire().unwrap();
                let mut old = Journal::load(&store).unwrap();
                fs::rename(&path, path.with_extension("original")).unwrap();
                write();
                assert!(old.replace(&store, &held, None).is_none());
            } else if mode == "complete" {
                let held = store.acquire().unwrap();
                Journal::admit(&store, &held).unwrap();
                assert!(absent(&path));
                continue;
            } else {
                if matches!(mode, "before" | "after") {
                    assert_eq!(Journal::interrupted(&store), Some(true));
                }
                assert!(store.acquire().is_none(), "{mode}");
            }
            assert!(path.exists(), "{mode}");
        }
    }

    #[test]
    #[ignore = "needs the Direct VMM TypeScript reference checkout and its pinned Bun"]
    fn typescript_and_rust_share_conditional_down_claims() {
        let (_base, p, h) = fixture();
        let mut store = Store::open(&p, &h, Some("topic-a"), true).unwrap();
        idle(&mut store);
        let script = |source: &str| {
            let status=std::process::Command::new("bun").current_dir(std::env::var_os("HACK_CLI_REFERENCE_ROOT").unwrap())
        .env_clear().env("PATH",std::env::var_os("PATH").unwrap()).env("HOME",h.parent().unwrap())
        .env("HACK_TEST_SCOPE",serde_json::to_string(&store.scope).unwrap())
        .args(["-e",&format!(r#"
        import {{loadNativeDownHookRecord as load,replaceNativeDownHookRecord as replace,admitNativeDownHookGeneration as admit}} from "./src/backends/native-project-down-hooks.ts";
        const scope=JSON.parse(process.env.HACK_TEST_SCOPE);
        const previous=await load(scope);
        {source}
        "#)]).status().unwrap();
            assert!(status.success());
        };
        let held = store.acquire().unwrap();
        let mut first = Journal::load(&store).unwrap();
        first
            .replace(&store, &held, Some(entry(&store, Step::AfterStarted)))
            .unwrap();
        drop(held);
        script(
            r#"
    if(previous?.state!=="after-started") process.exit(3);
    try {await admit(scope);process.exit(4);} catch {}
    if(!(await replace(scope,previous,{...previous,state:"complete"}))) process.exit(5);
    "#,
        );
        let held = store.acquire().unwrap();
        assert!(first.replace(&store, &held, None).is_none());
        Journal::admit(&store, &held).unwrap();
        drop(held);
        script("if(previous!==null) process.exit(6);");
    }
    #[test]
    fn a_different_generation_cannot_claim_either_shutdown_phase() {
        let (_base, p, h) = fixture();
        let mut store = Store::open(&p, &h, None, true).unwrap();
        idle(&mut store);
        let mut run = store.run().unwrap().clone();
        run.run = "d".repeat(32);
        run.direct.phase = Phase::Starting;
        store.save(run.clone()).unwrap();
        run.direct.phase = Phase::Running;
        run.direct.boot = Some(crate::process::uuid().unwrap());
        store.save(run.clone()).unwrap();
        let key = "5".repeat(32);
        let held = store.acquire().unwrap();
        Journal::owe(&store, &held, &key).unwrap();
        let mut claim = Journal::load(&store).unwrap();
        let wrong = "7".repeat(32);
        let stale = Caller::Owner(&wrong);
        claim
            .before::<()>(&store, &held, stale, |_| panic!("stale before"))
            .unwrap()
            .unwrap();
        assert!(claim.step() == Some(Step::Owed));
        let mut peer = Journal::load(&store).unwrap();
        assert!(
            peer.before(&store, &held, Caller::Command(true), |_| Err("retry"))
                .unwrap()
                .is_err()
        );
        assert!(peer.step() == Some(Step::Owed));
        assert!(
            claim
                .before::<()>(&store, &held, Caller::Owner(&key), |_| panic!(
                    "replaced claim"
                ))
                .is_none()
        );
        peer.before::<()>(&store, &held, Caller::Command(true), |current| {
            current().unwrap();
            Ok(())
        })
        .unwrap()
        .unwrap();
        run.direct.phase = Phase::Idle;
        run.direct.boot = None;
        store.publish(&held, run).unwrap();
        peer.after::<()>(&store, &held, Caller::Owner(&key), |_| {
            panic!("stale after")
        })
        .unwrap()
        .unwrap();
        assert!(peer.step() == Some(Step::AfterOwed));
        peer.after::<()>(&store, &held, Caller::Command(true), |_| Ok(()))
            .unwrap()
            .unwrap();
        assert!(peer.step() == Some(Step::Complete));
    }
}
