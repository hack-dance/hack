//! Move only proven originals into reserved names. Every boundary is
//! resumable from either side. Never overwrite a competing name or
//! delete an edited candidate to complete a rollback.
use super::*;
use std::os::unix::fs::MetadataExt;
use wire::{Edited, Source};

const ACTIVE: &CStr = c"hack.project.json";
const STAGED: &CStr = c"native.publish";
const ROLLED: &CStr = c"native.rollback";
const EDITED: &CStr = c"native.edited";

impl Saved {
    fn path(&self, name: &CStr) -> PathBuf {
        self.base
            .join("originals")
            .join(name.to_str().expect("static file name"))
    }
    fn native(&self) -> PathBuf {
        self.meta.root.join(".hack/hack.project.json")
    }
    fn files(&self) -> [OriginalFile<'_>; 2] {
        let src = &self.meta.sources;
        [
            (
                c"hack.config.json",
                c"legacy-config.original",
                &src.config,
                &self.config,
            ),
            (
                c"docker-compose.yml",
                c"legacy-compose.original",
                &src.compose,
                &self.compose,
            ),
        ]
        .map(|(active, archive, stamp, record)| OriginalFile {
            active,
            archive,
            stamp,
            data: record.contents(),
        })
    }
    pub fn originals(&self, held: bool, strict: bool) -> Option<()> {
        for file in self.files() {
            let (from, to) = file.paths(self);
            let (wanted, other) = if held { (to, from) } else { (from, to) };
            if !absent(&other) {
                return None;
            }
            file.verify(&wanted, strict)?;
        }
        self.check()
    }
    pub fn move_pair(&self, store: &Store, rollback: bool) -> Option<()> {
        for file in self.files() {
            self.check()?;
            store.check()?;
            let (active, archive) = file.paths(self);
            if rollback {
                if !absent(&archive) {
                    if absent(&active) {
                        file.verify(&archive, false)?;
                        self.original
                            .move_exclusive(file.archive, &store.project, file.active)
                            .ok()?;
                    } else {
                        // Recovery of the companion's interrupted link/unlink.
                        let pair = Record::pair(&active, &archive, LIMIT)?;
                        file.stamp.matches(&pair, false)?;
                        if pair.contents() != file.data
                            || !self.original.names(file.archive, pair.observed())
                        {
                            return None;
                        }
                        store.check()?;
                        self.original.unlink(file.archive);
                    }
                }
                file.verify(&active, false)?;
                if !absent(&archive) {
                    return None;
                }
            } else {
                if !absent(&active) {
                    file.verify(&active, true)?;
                    store
                        .project
                        .move_exclusive(file.active, &self.original, file.archive)
                        .ok()?;
                }
                file.verify(&archive, false)?;
                if !absent(&active) {
                    return None;
                }
            }
            self.original.sync().ok()?;
            store.project.sync().ok()?;
        }
        self.originals(!rollback, false)
    }

    fn pair(&self, active: &Path, expected: Option<&Artifact>) -> Option<Artifact> {
        let pair = Record::pair(active, &self.path(STAGED), LIMIT)?;
        if pair.observed().mode() & 0o777 != 0o600 || pair.contents() != self.candidate.contents() {
            return None;
        }
        let actual = Artifact::new(&pair)?;
        if expected.is_some_and(|saved| saved != &actual) {
            return None;
        }
        Some(actual)
    }
    pub fn installed(&self, expected: &Artifact) -> Option<()> {
        let file = Record::read(&self.native(), LIMIT)?;
        (file.contents() == self.candidate.contents()
            && expected.matches(&file)
            && absent(&self.path(STAGED)))
        .then_some(())
    }
    pub fn install(&self, store: &mut Store) -> Option<()> {
        let active = self.native();
        let staged = self.path(STAGED);
        let expected = store.current.publication.as_ref()?.native.clone();
        store.check()?;
        self.check()?;
        if absent(&staged) {
            if !absent(&active) {
                return self.installed(expected.as_ref()?);
            }
            if expected.is_some() {
                return None;
            }
            Record::create(&self.original, STAGED, self.candidate.contents(), LIMIT)?;
        }
        if absent(&active) {
            let src = Record::read(&staged, LIMIT)?;
            if src.contents() != self.candidate.contents()
                || expected.as_ref().is_some_and(|v| !v.matches(&src))
            {
                return None;
            }
            store.check()?;
            self.original
                .link_exclusive(STAGED, &store.project, ACTIVE, src.observed())
                .ok()?;
        }
        let artifact = self.pair(&active, expected.as_ref())?;
        store.project.sync().ok()?;
        self.original.sync().ok()?;
        if expected.is_none() {
            let mut next = store.current.clone();
            next.publication.as_mut()?.native = Some(artifact.clone());
            store.save(next, || {
                self.pair(&active, Some(&artifact))?;
                self.check()
            })?;
        }
        self.finish_pair(store, &active, &artifact)?;
        self.installed(&artifact)
    }
    fn finish_pair(&self, store: &Store, active: &Path, artifact: &Artifact) -> Option<()> {
        store.check()?;
        self.pair(active, Some(artifact))?;
        self.original.unlink(STAGED);
        self.original.sync().ok()?;
        store.project.sync().ok()?;
        absent(&self.path(STAGED)).then_some(())
    }

    /// Repin only an exact, private copy with the already admitted digest.
    /// Different bytes need their own durable edit entry before the move.
    pub fn classify(&self) -> Option<(Artifact, bool)> {
        let record = Record::registry(&self.native(), LIMIT)?;
        let changed = record.contents() != self.candidate.contents();
        if !changed && record.observed().mode() & 0o777 != 0o600 {
            return None;
        }
        Some((Artifact::new(&record)?, changed))
    }
    pub fn archive(&self, store: &mut Store) -> Option<()> {
        let active = self.native();
        if !absent(&active) && store.current.publication.as_ref()?.native.is_none() {
            self.install(store)?;
        }
        let public = store.current.publication.as_ref()?;
        let Some(native) = public.native.clone() else {
            return (absent(&active) && public.edited.is_none()).then_some(());
        };
        if !absent(&active) {
            if !absent(&self.path(ROLLED)) || !absent(&self.path(EDITED)) {
                return None;
            }
            let dest = if !absent(&self.path(STAGED)) {
                self.pair(&active, Some(&native))?;
                if public.edited.is_some() {
                    return None;
                }
                ROLLED
            } else {
                let file = Record::registry(&active, LIMIT)?;
                if let Some(edit) = Edited::read(&file, &native) {
                    if public.edited.as_ref() != Some(&edit) {
                        let mut next = store.current.clone();
                        next.publication.as_mut()?.edited = Some(edit);
                        store.save(next, || file.registry_unchanged())?;
                    }
                    file.registry_unchanged()?;
                    EDITED
                } else {
                    if public.edited.is_some() {
                        return None;
                    }
                    self.installed(&native)?;
                    ROLLED
                }
            };
            self.check()?;
            store.check()?;
            store
                .project
                .move_exclusive(ACTIVE, &self.original, dest)
                .ok()?;
            self.original.sync().ok()?;
            store.project.sync().ok()?;
        }
        if !absent(&self.path(STAGED)) {
            self.finish_pair(store, &self.path(ROLLED), &native)?;
        }
        self.archived(store.current.publication.as_ref()?)
    }
    pub fn archived(&self, p: &Publication) -> Option<()> {
        if !absent(&self.native()) {
            return None;
        }
        if let Some(ref expected) = p.edited {
            let read = Record::registry(&self.path(EDITED), LIMIT)?;
            if !absent(&self.path(ROLLED)) || Edited::read(&read, p.native.as_ref()?)?.ne(expected)
            {
                return None;
            }
        } else if let Some(ref native) = p.native {
            let record = Record::read(&self.path(ROLLED), LIMIT)?;
            if !absent(&self.path(EDITED))
                || !native.matches(&record)
                || record.contents() != self.candidate.contents()
            {
                return None;
            }
        }
        self.check()
    }
    pub fn archived_path(&self) -> PathBuf {
        self.path(EDITED)
    }
}

struct OriginalFile<'a> {
    active: &'static CStr,
    archive: &'static CStr,
    stamp: &'a Source,
    data: &'a [u8],
}
impl OriginalFile<'_> {
    fn paths(&self, saved: &Saved) -> (PathBuf, PathBuf) {
        (
            saved
                .meta
                .root
                .join(".hack")
                .join(self.active.to_str().expect("static file name")),
            saved.path(self.archive),
        )
    }
    fn verify(&self, path: &Path, strict: bool) -> Option<()> {
        let file = Record::registry(path, LIMIT)?;
        self.stamp.matches(&file, strict)?;
        (file.contents() == self.data).then_some(())
    }
}
