//! Environment edits from the configuration editor use the same key,
//! value context and document writer as the environment commands.
use super::*;
use keys::{Key, Request};
use yaml::{Cell, Document};
use zeroize::Zeroizing;

pub(in crate::config) struct Change {
    pub scope: String,
    pub key: String,
    pub value: Option<Zeroizing<String>>,
    pub secret: bool,
}
impl Change {
    pub fn encrypts(&self) -> bool {
        self.secret && self.value.is_some()
    }
}

pub(in crate::config) struct Batch<'a> {
    pub overlay: Option<&'a str>,
    pub local: bool,
    pub inherits: bool,
    pub before: Option<&'a str>,
    pub changes: &'a [Change],
}

impl Batch<'_> {
    fn document(&self) -> Option<Document> {
        let layer = self.overlay.unwrap_or("default");
        Document::read(layer, self.before).or_else(|| {
            // A scope-only file has an implicit empty global scope. Accept
            // it only if that is the sole difference from the normal writer.
            let text = Zeroizing::new(format!("{}  global: {}\n", self.before?, "{}"));
            Document::read(layer, Some(&text))
        })
    }

    /// Check only retained ciphertext. A replacement is allowed to repair
    /// an unreadable entry, but must not strand any other value.
    pub fn opens(&self, key: &Writer) -> Option<()> {
        if !self.changes.iter().any(Change::encrypts) {
            return Some(());
        }
        let mut doc = self.document()?;
        for change in self.changes {
            doc.change(&change.scope, &change.key, None, false);
        }
        doc.opens(
            key.reader.as_ref().map(Key::text),
            &doc.label(self.local),
            None,
        )
        .then_some(())
    }

    pub fn render(&self, owner: Option<&Writer>) -> Option<Option<Zeroizing<String>>> {
        let mut doc = self.document()?;
        let sample = if owner.is_none() && self.changes.iter().any(Change::encrypts) {
            Some(envelope::generate_key()?)
        } else {
            None
        };
        let mut write = false;
        let label = doc.label(self.local);
        for change in self.changes {
            let key = &change.key;
            let scope = &change.scope;
            let value = match &change.value {
                Some(raw) if change.secret => {
                    let reader = owner
                        .and_then(|o| o.reader.as_ref())
                        .map(Key::text)
                        .or_else(|| sample.as_deref().map(String::as_str))?;
                    Some(doc.encrypted(reader, &label, scope, key, raw)?)
                }
                Some(raw) => Some(Cell::Plain(raw.to_string())),
                None => None,
            };
            let inherited = self.local && self.inherits;
            write |= value.is_some() || inherited || doc.previous(scope, key).is_some();
            doc.change(scope, key, value, inherited);
        }
        if !write {
            return Some(self.before.map(|s| Zeroizing::new(s.to_owned())));
        }
        let text = Zeroizing::new(doc.encode());
        doc.matches(&text).then_some(Some(text))
    }
}

/// This is a read-only plan until activate is called inside the layer locks.
pub(in crate::config) struct Writer {
    reader: Option<Key>,
    install: Option<Box<keys::Install>>,
}
impl Writer {
    pub fn planned(root: &Path, text: &str) -> Option<Self> {
        Some(Self {
            reader: Some(Key::planned(root, text)?),
            install: None,
        })
    }
    pub fn prepare(root: &Path, signal: &AtomicUsize) -> Option<Self> {
        let reader = Request::default().resolve(root, signal)?;
        let install = if authority::install_required(root, reader.as_ref(), signal)? {
            Some(Box::new(
                keys::Install::prepare(root, Request::default().resolve(root, signal)?, signal)?
                    .ok()?,
            ))
        } else {
            authority::eligible(reader.as_ref()?, root, signal)?.ok()?;
            None
        };
        Some(Self { reader, install })
    }
    // Installing the first key inventories all existing layers. A completed
    // migration created the initially empty layers after preflight. Refresh
    // their census under the journal lock, without adopting a different key.
    pub fn migrated(&mut self, root: &Path, signal: &AtomicUsize) -> Option<()> {
        if self.reader.is_none() && self.install.is_some() {
            if Request::default().resolve(root, signal)?.is_some() {
                return None;
            }
            self.install = Some(Box::new(keys::Install::prepare(root, None, signal)?.ok()?));
        }
        Some(())
    }
    pub fn activate(
        &mut self,
        root: &Path,
        signal: &AtomicUsize,
        check: impl Fn() -> Option<()>,
    ) -> Option<()> {
        if Request::default().resolve(root, signal)? != self.reader {
            return None;
        }
        if let Some(job) = self.install.take() {
            let (key, _) = job.apply(signal, check).ok()?;
            if self
                .reader
                .as_ref()
                .is_some_and(|previous| previous.text() != key.text())
            {
                return None;
            }
            self.reader = Some(key);
        }
        self.check(root, signal)
    }
    pub fn check(&self, root: &Path, signal: &AtomicUsize) -> Option<()> {
        if Request::default().resolve(root, signal)? != self.reader {
            return None;
        }
        authority::eligible(self.reader.as_ref()?, root, signal)?.ok()
    }
}

pub(in crate::config) fn ignore(text: Option<&str>) -> Option<String> {
    write::merged(text)
}

pub(in crate::config) fn modern(dir: &Path, primary: Option<&Path>) -> Option<bool> {
    let mut found = false;
    for (dir, inherited) in
        std::iter::once((dir.to_owned(), false)).chain(primary.map(|p| (p.join(".hack"), true)))
    {
        for item in fs::read_dir(dir).ok()? {
            let entry = item.ok()?;
            let name = entry.file_name();
            let file = name.to_str()?;
            if file.starts_with("hack.env.")
                && file.ends_with(".yaml")
                && (!inherited || file.ends_with(".local.yaml"))
            {
                if !entry.file_type().ok()?.is_file() {
                    return None;
                }
                found = true;
            }
        }
    }
    Some(found)
}
