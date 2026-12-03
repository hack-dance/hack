//! One open config file: what is on disk, what the form loaded (Base) and the
//! user's edits (Draft). Form and Source are two views of the same Draft.
//!
//! The state machine is modelled in `tests/models/tla/config-draft/` and drawn
//! in `apps/desktop/diagrams/config-draft.mmd`. Its safety rules:
//! - A save writes only when the file on disk is the one the user last saw
//!   (Base, or the version they chose to replace with Keep mine).
//! - A draft with edits is never replaced without the user's choice.
//! - A save with nothing to change writes nothing.

use std::{
    fs::{self, Permissions},
    io,
    path::{Path, PathBuf},
};

use super::{
    diff,
    disk::{self, DiskState, Faults, Hash, NoFaults},
    json::{self, JsonPath, Node, SyntaxError},
    patch::{self, Op, PatchError},
};

/// Where the buffer is in its life. Validity is separate: see
/// [`Buffer::syntax_error`] and `validate`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Draft is Base and Base is on disk.
    Clean,
    /// Draft differs from Base, or Keep mine is waiting for a save.
    Dirty,
    /// The file changed on disk while the draft had edits. Nothing is saved
    /// until the user picks Reload, Keep mine or Merge.
    ChangedOutside,
    /// The file is gone from disk.
    Deleted,
}

/// What a disk check found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskCheck {
    Unchanged,
    /// The file changed and there were no edits, so the buffer took it.
    Reloaded,
    /// The file changed under unsaved edits.
    Conflict,
    Deleted,
}

#[derive(Debug)]
pub enum OpenError {
    Missing,
    /// Not UTF-8 text, so the app can't show or patch it.
    NotText,
    /// Not a plain file the app opens: a symbolic link, a FIFO or device,
    /// or too large. The reason is a short phrase ("is a symbolic link").
    Refused(&'static str),
    Io(io::Error),
}

#[derive(Debug)]
pub enum SaveError {
    ReadOnly,
    /// The config file or its folder fails the checkout trust rule (a
    /// symbolic link, or not this user's alone). Never saved.
    Untrusted(String),
    /// The draft doesn't parse. Save stays off until it does.
    Invalid(SyntaxError),
    /// The file changed on disk. The buffer is now in
    /// [`Phase::ChangedOutside`].
    Conflict,
    Deleted,
    /// The path now resolves to a different file than the one that was
    /// opened (a symlink was re-pointed). Hack won't write through it.
    Moved,
    /// The draft is larger than Config reads ([`disk::MAX_BYTES`]); saving
    /// it would leave a file Config can't open again. Never written.
    TooLarge,
    /// The write failed. The original file is unchanged.
    Write(io::Error),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Saved {
    /// The draft already matched the file. Nothing was written.
    Unchanged,
    Written {
        /// False when the file on disk wasn't the draft right after the
        /// rename (another writer raced the save). The buffer is then in
        /// [`Phase::ChangedOutside`].
        verified: bool,
    },
}

/// Why Merge is off.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeBlock {
    NoConflict,
    /// The draft was edited in Source, so its edits can't be replayed.
    SourceEdits,
    /// The file on disk doesn't parse.
    TheirsInvalid,
    /// The user and the other writer both changed this value.
    Conflicts(JsonPath),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// Strict JSON with patching (`hack.config.json`).
    Json,
    /// Plain text: Source only, no form patches.
    Text,
}

#[derive(Clone, Debug, PartialEq)]
struct Snapshot {
    draft: String,
    ops: Vec<Op>,
    created: Vec<JsonPath>,
    untracked: bool,
}

/// What Keep mine or Recreate armed: the disk state the next save may
/// replace, and the bytes it would replace.
#[derive(Clone, Debug)]
struct Overwrite {
    expected: Option<Hash>,
    replaced: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Outside {
    pub theirs: String,
    hash: Hash,
    permissions: Permissions,
    /// False when the new bytes aren't UTF-8: `theirs` is then only a
    /// lossy preview, so Reload and Merge are off.
    pub text: bool,
}

impl Outside {
    fn read(bytes: Vec<u8>, hash: Hash, permissions: Permissions) -> Self {
        match String::from_utf8(bytes) {
            Ok(theirs) => Self {
                theirs,
                hash,
                permissions,
                text: true,
            },
            Err(error) => Self {
                theirs: String::from_utf8_lossy(error.as_bytes()).into_owned(),
                hash,
                permissions,
                text: false,
            },
        }
    }
}

#[derive(Clone, Debug)]
pub struct Buffer {
    path: PathBuf,
    target: PathBuf,
    /// The opened path was itself a symlink.
    linked: bool,
    untrusted: Option<String>,
    format: Format,
    base: String,
    base_hash: Option<Hash>,
    permissions: Option<Permissions>,
    draft: String,
    ops: Vec<Op>,
    created: Vec<JsonPath>,
    untracked: bool,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    outside: Option<Outside>,
    overwrite: Option<Overwrite>,
    previous: Option<String>,
    deleted: bool,
    /// Read-only by the caller's choice (`set_read_only`).
    forced_read_only: bool,
    /// The file or its folder isn't writable on disk, as last checked.
    fs_read_only: bool,
}

const HISTORY: usize = 200;
/// Undo keeps whole drafts, so it is bounded by bytes as well as steps:
/// a large file edited keystroke by keystroke keeps fewer steps. The most
/// recent step is always kept.
const HISTORY_BYTES: usize = 32 * 1024 * 1024;

impl Buffer {
    pub fn open(path: &Path, format: Format) -> Result<Self, OpenError> {
        let state = disk::read(path).map_err(|error| match disk::refusal(&error) {
            Some(why) => OpenError::Refused(why),
            None => OpenError::Io(error),
        })?;
        let DiskState::Present {
            bytes,
            hash,
            permissions,
        } = state
        else {
            return Err(OpenError::Missing);
        };
        let text = String::from_utf8(bytes).map_err(|_| OpenError::NotText)?;
        let target = fs::canonicalize(path).map_err(OpenError::Io)?;
        let linked = fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink());
        Ok(Self {
            path: path.to_owned(),
            target,
            linked,
            untrusted: None,
            format,
            base: text.clone(),
            base_hash: Some(hash),
            permissions: Some(permissions),
            draft: text,
            ops: Vec::new(),
            created: Vec::new(),
            untracked: false,
            undo: Vec::new(),
            redo: Vec::new(),
            outside: None,
            overwrite: None,
            previous: None,
            deleted: false,
            forced_read_only: false,
            fs_read_only: false,
        }
        .with_read_only())
    }

    fn with_read_only(mut self) -> Self {
        self.recheck_access();
        self
    }

    /// A buffer for text the app already holds, never read from disk. Used by
    /// the screenshot fixtures and tests; a save creates the file.
    pub fn from_text(path: &Path, format: Format, text: &str) -> Self {
        Self {
            path: path.to_owned(),
            target: path.to_owned(),
            linked: false,
            untrusted: None,
            format,
            base: text.to_owned(),
            base_hash: Some(disk::hash(text.as_bytes())),
            permissions: None,
            draft: text.to_owned(),
            ops: Vec::new(),
            created: Vec::new(),
            untracked: false,
            undo: Vec::new(),
            redo: Vec::new(),
            outside: None,
            overwrite: None,
            previous: None,
            deleted: false,
            forced_read_only: false,
            fs_read_only: false,
        }
    }

    /// The path now leads to a different existing file than the one opened
    /// (a re-pointed link). Saving refuses; the app reopens the new file.
    pub fn moved(&self) -> bool {
        fs::canonicalize(&self.path).is_ok_and(|target| target != self.target)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn format(&self) -> Format {
        self.format
    }

    pub fn draft(&self) -> &str {
        &self.draft
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    pub fn outside(&self) -> Option<&Outside> {
        self.outside.as_ref()
    }

    /// Check the trust rule and the file's writability again (on reopen and
    /// before every save). A file that was untrusted or read-only on disk and
    /// is fine now becomes savable; a caller's `set_read_only` stays.
    /// Returns why the file is untrusted, if it is.
    pub fn recheck_access(&mut self) -> Option<String> {
        self.untrusted = disk::untrusted(&self.path);
        self.fs_read_only = !disk::writable(&self.target);
        self.untrusted.clone()
    }

    /// Why this file opened read-only for trust reasons, if it did.
    pub fn untrusted(&self) -> Option<&str> {
        self.untrusted.as_deref()
    }

    pub fn read_only(&self) -> bool {
        self.forced_read_only || self.fs_read_only || self.untrusted.is_some()
    }

    pub fn set_read_only(&mut self, read_only: bool) {
        self.forced_read_only = read_only;
    }

    pub fn is_dirty(&self) -> bool {
        self.draft != self.base || self.overwrite.is_some()
    }

    /// The open JSON file's disk copy doesn't mark a native project: it no
    /// longer parses, or its top-level object has no `schema_version`. If
    /// that file was the checkout's only marker, the CLI can't recognize the
    /// project until the draft (which may restore it) is saved.
    pub fn base_unmarked(&self) -> bool {
        self.format == Format::Json
            && json::parse(&self.base).map_or(true, |root| {
                root.get(&JsonPath::parse("/schema_version")).is_none()
            })
    }

    /// The file was deleted, or Recreate is armed for it.
    pub fn recreating(&self) -> bool {
        self.deleted
            || self
                .overwrite
                .as_ref()
                .is_some_and(|overwrite| overwrite.expected.is_none())
    }

    /// Keep mine (or Recreate) is armed: the next save replaces what is on
    /// disk now.
    pub fn overwrite_armed(&self) -> bool {
        self.overwrite.is_some()
    }

    pub fn can_restore_previous(&self) -> bool {
        self.previous.is_some()
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn phase(&self) -> Phase {
        if self.deleted && self.overwrite.is_none() {
            Phase::Deleted
        } else if self.outside.is_some() {
            Phase::ChangedOutside
        } else if self.is_dirty() {
            Phase::Dirty
        } else {
            Phase::Clean
        }
    }

    /// The parsed draft, for the form. `None` for a plain-text buffer.
    pub fn tree(&self) -> Option<Result<Node, SyntaxError>> {
        (self.format == Format::Json).then(|| json::parse(&self.draft))
    }

    pub fn syntax_error(&self) -> Option<SyntaxError> {
        self.tree().and_then(Result::err)
    }

    /// A number of edits for the dock: lines that differ from Base.
    pub fn changed_lines(&self) -> usize {
        diff::changed_lines(&self.base, &self.draft)
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            draft: self.draft.clone(),
            ops: self.ops.clone(),
            created: self.created.clone(),
            untracked: self.untracked,
        }
    }

    fn restore(&mut self, snapshot: Snapshot) {
        self.draft = snapshot.draft;
        self.ops = snapshot.ops;
        self.created = snapshot.created;
        self.untracked = snapshot.untracked;
    }

    fn remember(&mut self) {
        self.undo.push(self.snapshot());
        self.trim_history();
        self.redo.clear();
    }

    /// Drop the oldest undo steps beyond the step and byte budgets.
    fn trim_history(&mut self) {
        let mut bytes: usize = self.undo.iter().map(|step| step.draft.len()).sum();
        let mut drop = 0;
        while self.undo.len() - drop > 1
            && (self.undo.len() - drop > HISTORY || bytes > HISTORY_BYTES)
        {
            bytes -= self.undo[drop].draft.len();
            drop += 1;
        }
        self.undo.drain(..drop);
    }

    /// Apply a form edit as a text patch.
    pub fn edit(&mut self, op: Op) -> Result<(), PatchError> {
        if self.format != Format::Json {
            return Err(PatchError::Missing(op.anchor()));
        }
        let patched = patch::apply(&self.draft, &op)?;
        if patched.text == self.draft {
            return Ok(());
        }
        self.remember();
        self.draft = patched.text;
        self.created.extend(patched.created);
        self.ops.push(op);
        Ok(())
    }

    /// Apply several form edits as one: one undo step, and nothing changes
    /// unless every edit applies (moving a step is a remove and an add).
    pub fn edit_all(&mut self, ops: Vec<Op>) -> Result<(), PatchError> {
        if self.format != Format::Json {
            return Err(PatchError::Missing(
                ops.first().map(Op::anchor).unwrap_or_else(JsonPath::root),
            ));
        }
        let mut text = self.draft.clone();
        let mut created = Vec::new();
        for op in &ops {
            let patched = patch::apply(&text, op)?;
            text = patched.text;
            created.extend(patched.created);
        }
        if text == self.draft {
            return Ok(());
        }
        self.remember();
        self.draft = text;
        self.created.extend(created);
        self.ops.extend(ops);
        Ok(())
    }

    /// Remove a value, then any object the app created for it that is now
    /// empty. Objects the user wrote stay, even when empty.
    pub fn remove(&mut self, path: &JsonPath) -> Result<(), PatchError> {
        self.edit(Op::Remove { path: path.clone() })?;
        let mut current = path.clone();
        while let Some((parent, _)) = current.parent() {
            let created = self.created.iter().position(|created| created == &parent);
            let empty = json::parse(&self.draft).ok().and_then(|root| {
                root.get(&parent).map(|node| {
                    node.members().is_empty() && matches!(node.kind, json::Kind::Object(_))
                })
            });
            match (created, empty) {
                (Some(index), Some(true)) => {
                    // Fold the cleanup into the same undo step.
                    let undo = self.undo.pop();
                    self.edit(Op::Remove {
                        path: parent.clone(),
                    })?;
                    self.undo.pop();
                    if let Some(undo) = undo {
                        self.undo.push(undo);
                    }
                    self.created.remove(index);
                    self.created.retain(|created| !created.starts_with(&parent));
                    current = parent;
                }
                _ => break,
            }
        }
        Ok(())
    }

    /// A Source edit replaces the draft text. Merge can't replay it, so it is
    /// marked untracked until the next save, revert or reload.
    pub fn set_text(&mut self, text: &str) {
        if text == self.draft {
            return;
        }
        self.remember();
        self.draft = text.to_owned();
        self.untracked = self.draft != self.base;
        if !self.untracked {
            self.ops.clear();
            self.created.clear();
        }
    }

    pub fn undo(&mut self) -> bool {
        let Some(snapshot) = self.undo.pop() else {
            return false;
        };
        self.redo.push(self.snapshot());
        self.restore(snapshot);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(snapshot) = self.redo.pop() else {
            return false;
        };
        self.undo.push(self.snapshot());
        self.trim_history();
        self.restore(snapshot);
        true
    }

    /// Drop the edits. Undo brings them back.
    pub fn revert(&mut self) {
        if self.draft == self.base && self.overwrite.is_none() {
            return;
        }
        self.remember();
        self.draft = self.base.clone();
        self.ops.clear();
        self.created.clear();
        self.untracked = false;
        self.overwrite = None;
    }

    /// The edits as a unified diff against Base, for the clipboard before a
    /// Reload drops them.
    pub fn edits_as_patch(&self) -> String {
        let name = self
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("hack.config.json");
        diff::unified(name, &self.base, &self.draft)
    }

    /// Compare the file on disk with Base. Run it on file events, on window
    /// focus and before every save.
    pub fn check_disk(&mut self) -> io::Result<DiskCheck> {
        let state = disk::read(&self.target)?;
        Ok(self.observe(state))
    }

    /// Apply a disk read made elsewhere (the app reads on a background
    /// thread). Same rules as [`Self::check_disk`].
    pub fn observe(&mut self, state: DiskState) -> DiskCheck {
        let DiskState::Present {
            bytes,
            hash,
            permissions,
        } = state
        else {
            self.deleted = true;
            // Nothing on disk to conflict with or to replace. The draft
            // stays; only a Recreate armed for the missing file survives.
            self.outside = None;
            if self
                .overwrite
                .as_ref()
                .is_some_and(|overwrite| overwrite.expected.is_some())
            {
                self.overwrite = None;
            }
            return DiskCheck::Deleted;
        };
        self.deleted = false;
        if Some(hash) == self.base_hash {
            // Back to the version the draft started from: nothing is left to
            // replace, so Keep mine or Recreate no longer applies.
            self.outside = None;
            self.overwrite = None;
            return DiskCheck::Unchanged;
        }
        let armed = self.overwrite.as_ref().map(|overwrite| overwrite.expected);
        if armed == Some(Some(hash)) {
            self.outside = None;
            return DiskCheck::Unchanged;
        }
        if self
            .outside
            .as_ref()
            .is_some_and(|outside| outside.hash == hash)
        {
            return DiskCheck::Conflict;
        }
        let outside = Outside::read(bytes, hash, permissions);
        if !self.is_dirty() && outside.text {
            self.base.clone_from(&outside.theirs);
            self.draft = outside.theirs;
            self.base_hash = Some(hash);
            self.permissions = Some(outside.permissions);
            self.ops.clear();
            self.created.clear();
            self.untracked = false;
            self.undo.clear();
            self.redo.clear();
            self.outside = None;
            return DiskCheck::Reloaded;
        }
        // A newer outside change voids an earlier Keep mine. A file that
        // isn't text never reloads quietly: the user decides.
        self.overwrite = None;
        self.outside = Some(outside);
        DiskCheck::Conflict
    }

    /// Reload: take the file on disk and drop the edits. Returns the edits as
    /// a patch, which the app copies to the clipboard first.
    pub fn reload(&mut self) -> Option<String> {
        if !self.outside.as_ref().is_some_and(|outside| outside.text) {
            return None;
        }
        let outside = self.outside.take()?;
        let patch = self.edits_as_patch();
        self.base.clone_from(&outside.theirs);
        self.draft = outside.theirs;
        self.base_hash = Some(outside.hash);
        self.permissions = Some(outside.permissions);
        self.ops.clear();
        self.created.clear();
        self.untracked = false;
        self.undo.clear();
        self.redo.clear();
        self.overwrite = None;
        Some(patch)
    }

    /// Keep mine: keep the draft. The next save replaces the version on disk
    /// the user just saw, and only that version.
    pub fn keep_mine(&mut self) -> bool {
        let Some(outside) = self.outside.take() else {
            return false;
        };
        self.permissions = Some(outside.permissions);
        self.overwrite = Some(Overwrite {
            expected: Some(outside.hash),
            // A file that isn't text can't come back as a draft.
            replaced: outside.text.then_some(outside.theirs),
        });
        true
    }

    /// Recreate a deleted file from the draft on the next save.
    pub fn recreate(&mut self) -> bool {
        if !self.deleted {
            return false;
        }
        self.overwrite = Some(Overwrite {
            expected: None,
            replaced: None,
        });
        true
    }

    /// Whether Merge can run, and if not, why.
    pub fn merge_check(&self) -> Result<String, MergeBlock> {
        let outside = self.outside.as_ref().ok_or(MergeBlock::NoConflict)?;
        if !outside.text {
            return Err(MergeBlock::TheirsInvalid);
        }
        if self.untracked {
            return Err(MergeBlock::SourceEdits);
        }
        let base = json::parse(&self.base).map_err(|_| MergeBlock::SourceEdits)?;
        let theirs = json::parse(&outside.theirs).map_err(|_| MergeBlock::TheirsInvalid)?;
        for op in &self.ops {
            let anchor = op.anchor();
            let mine = base.get(&anchor).map(Node::to_value);
            let other = theirs.get(&anchor).map(Node::to_value);
            if mine != other {
                return Err(MergeBlock::Conflicts(anchor));
            }
        }
        let mut text = outside.theirs.clone();
        for op in &self.ops {
            text = patch::apply(&text, op)
                .map_err(|_| MergeBlock::Conflicts(op.anchor()))?
                .text;
        }
        Ok(text)
    }

    /// Merge: replay the edits onto the file on disk. The result is the new
    /// draft, still unsaved.
    pub fn merge(&mut self) -> Result<(), MergeBlock> {
        let merged = self.merge_check()?;
        let outside = self.outside.take().ok_or(MergeBlock::NoConflict)?;
        let mut created = Vec::new();
        let mut text = outside.theirs.clone();
        for op in &self.ops {
            if let Ok(patched) = patch::apply(&text, op) {
                text = patched.text;
                created.extend(patched.created);
            }
        }
        debug_assert_eq!(text, merged);
        self.base = outside.theirs;
        self.base_hash = Some(outside.hash);
        self.permissions = Some(outside.permissions);
        self.draft = merged;
        self.created = created;
        self.undo.clear();
        self.redo.clear();
        Ok(())
    }

    /// Offer the bytes the last save replaced as the new draft.
    pub fn restore_previous(&mut self) -> bool {
        let Some(previous) = self.previous.clone() else {
            return false;
        };
        self.set_text(&previous);
        true
    }

    /// The disk state the next save may replace.
    fn expected_hash(&self) -> Option<Hash> {
        self.overwrite
            .as_ref()
            .map_or(self.base_hash, |overwrite| overwrite.expected)
    }

    pub fn save(&mut self) -> Result<Saved, SaveError> {
        self.save_with(&NoFaults)
    }

    pub fn save_with(&mut self, faults: &dyn Faults) -> Result<Saved, SaveError> {
        // Checked again at save: the folder may have changed since open.
        if let Some(why) = self.recheck_access() {
            return Err(SaveError::Untrusted(why));
        }
        if self.read_only() {
            return Err(SaveError::ReadOnly);
        }
        if self.outside.is_some() {
            return Err(SaveError::Conflict);
        }
        if let Some(error) = self.syntax_error() {
            return Err(SaveError::Invalid(error));
        }
        if self.draft.len() as u64 > disk::MAX_BYTES {
            return Err(SaveError::TooLarge);
        }
        // The path must still lead to the file that was opened. A link that
        // now dangles, or a link that was removed, is not that file; only a
        // plain file that was deleted may be recreated in place.
        match fs::canonicalize(&self.path) {
            Ok(target) if target != self.target => return Err(SaveError::Moved),
            Ok(_) => {}
            Err(error)
                if error.kind() == io::ErrorKind::NotFound
                    && !self.linked
                    && fs::symlink_metadata(&self.path).is_err()
                    && self
                        .path
                        .parent()
                        .and_then(|dir| fs::canonicalize(dir).ok())
                        .as_deref()
                        == self.target.parent() => {}
            Err(_) => return Err(SaveError::Moved),
        }
        // Re-read the file right before writing, so a change made since the
        // last check is never overwritten.
        let state = disk::read(&self.target).map_err(SaveError::Write)?;
        // Keep the mode the file has now, not the one seen at open: a mode
        // the user tightened since must not be loosened again by the save.
        if let DiskState::Present { permissions, .. } = &state {
            self.permissions = Some(permissions.clone());
        }
        if state.hash() != self.expected_hash() {
            match self.observe(state.clone()) {
                // Observing can disarm Keep mine when the file went back to
                // Base; the save then goes ahead against Base.
                DiskCheck::Unchanged if state.hash() == self.expected_hash() => {}
                DiskCheck::Deleted => return Err(SaveError::Deleted),
                // A silent reload can only happen with no edits.
                DiskCheck::Reloaded => return Ok(Saved::Unchanged),
                DiskCheck::Unchanged | DiskCheck::Conflict => return Err(SaveError::Conflict),
            }
        }
        if !self.is_dirty() {
            return Ok(Saved::Unchanged);
        }
        disk::write_atomic(
            &self.target,
            self.draft.as_bytes(),
            self.permissions.clone(),
            faults,
        )
        .map_err(SaveError::Write)?;
        let written = disk::hash(self.draft.as_bytes());
        // Verify before committing: another writer can win the tiny window
        // between the compare and the rename. Then the saved text stays a
        // dirty draft against the old Base, so the user's edits are still
        // theirs to Reload, Keep or Merge.
        let verified = match disk::read(&self.target) {
            Ok(DiskState::Present {
                hash,
                bytes,
                permissions,
            }) if hash != written => {
                self.overwrite = None;
                self.outside = Some(Outside::read(bytes, hash, permissions));
                return Ok(Saved::Written { verified: false });
            }
            Ok(DiskState::Missing) => {
                self.overwrite = None;
                self.deleted = true;
                return Ok(Saved::Written { verified: false });
            }
            Ok(DiskState::Present { .. }) => true,
            // The rename succeeded but the file couldn't be read back.
            Err(_) => false,
        };
        self.previous = match self.overwrite.take() {
            Some(overwrite) => overwrite.replaced,
            None => Some(self.base.clone()),
        };
        self.base.clone_from(&self.draft);
        self.base_hash = Some(written);
        self.deleted = false;
        self.ops.clear();
        self.created.clear();
        self.untracked = false;
        if self.permissions.is_none() {
            self.permissions = fs::metadata(&self.target)
                .ok()
                .map(|meta| meta.permissions());
        }
        Ok(Saved::Written { verified })
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, io};

    use serde_json::json;

    use super::*;
    use crate::config_edit::disk::SaveStep;

    /// Comments are illegal in hack.config.json, so "odd formatting" here is
    /// everything JSON does allow: tabs, blank lines, inline objects, CRLF-free
    /// mixed spacing, a key order nobody would choose and no final newline.
    const ODD: &str = "{\n\t\"worktree\" :{\"auto_branch\":true},\n\n\n\t\"name\": \"acme-web\" ,\n\t\"lifecycle\": {\n\t\t\"up\": {\"before\": [\n\t\t\t{\"name\": \"migrate\",   \"command\": \"bun run db:migrate\"}\n\t\t]}\n\t},\n\t\"dev_host\":\"acme-web.example.test\"\n}";

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "hack-config-edit-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(dir.join(".hack")).unwrap();
            // Private regardless of the shell's umask; only the shared-folder
            // test opens it up.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                fs::set_permissions(&dir, Permissions::from_mode(0o755)).unwrap();
                fs::set_permissions(dir.join(".hack"), Permissions::from_mode(0o755)).unwrap();
            }
            Self(dir)
        }

        fn file(&self, text: &str) -> PathBuf {
            let path = self.0.join(".hack/hack.config.json");
            fs::write(&path, text).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
            }
            path
        }

        fn entries(&self) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(self.0.join(".hack"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn set(buffer: &mut Buffer, path: &str, value: serde_json::Value) {
        buffer
            .edit(Op::Set {
                path: JsonPath::parse(path),
                value,
            })
            .unwrap();
    }

    #[test]
    fn a_no_op_open_and_save_writes_nothing() {
        let dir = Dir::new();
        let path = dir.file(ODD);
        let before = fs::metadata(&path).unwrap().modified().unwrap();
        let mut buffer = Buffer::open(&path, Format::Json).unwrap();
        assert_eq!(buffer.phase(), Phase::Clean);
        assert_eq!(buffer.save().unwrap(), Saved::Unchanged);
        // Setting a value to what it already is isn't an edit either.
        set(&mut buffer, "/name", json!("acme-web"));
        assert!(!buffer.is_dirty());
        assert_eq!(buffer.save().unwrap(), Saved::Unchanged);
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), before);
        assert_eq!(fs::read_to_string(&path).unwrap(), ODD);
        assert_eq!(dir.entries(), vec!["hack.config.json"]);
    }

    #[test]
    fn one_field_round_trips_as_a_one_line_diff_through_odd_formatting() {
        let dir = Dir::new();
        let path = dir.file(ODD);
        let mut buffer = Buffer::open(&path, Format::Json).unwrap();
        set(&mut buffer, "/dev_host", json!("shop.example.test"));
        assert_eq!(buffer.phase(), Phase::Dirty);
        assert_eq!(buffer.changed_lines(), 1);
        assert_eq!(buffer.save().unwrap(), Saved::Written { verified: true });
        let after = fs::read_to_string(&path).unwrap();
        assert_eq!(
            after,
            ODD.replace("\"acme-web.example.test\"", "\"shop.example.test\"")
        );
        assert_eq!(diff::changed_lines(ODD, &after), 1);
        assert_eq!(buffer.phase(), Phase::Clean);
        assert!(buffer.can_restore_previous());
        assert_eq!(dir.entries(), vec!["hack.config.json"]);

        // A step edit deep inside an inline object keeps the odd spacing
        // around it.
        set(
            &mut buffer,
            "/lifecycle/up/before/0/command",
            json!("bun run migrate"),
        );
        buffer.save().unwrap();
        let after = fs::read_to_string(&path).unwrap();
        assert!(after.contains("{\"name\": \"migrate\",   \"command\": \"bun run migrate\"}"));
        assert!(after.contains("\"worktree\" :{\"auto_branch\":true},\n\n\n"));
    }

    #[cfg(unix)]
    #[test]
    fn a_save_keeps_the_files_mode() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = Dir::new();
        let path = dir.file(ODD);
        fs::set_permissions(&path, Permissions::from_mode(0o640)).unwrap();
        let mut buffer = Buffer::open(&path, Format::Json).unwrap();
        set(&mut buffer, "/name", json!("shop"));
        buffer.save().unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o640
        );
    }

    #[test]
    fn a_hash_mismatch_refuses_the_save_and_keeps_both_versions() {
        let dir = Dir::new();
        let path = dir.file(ODD);
        let mut buffer = Buffer::open(&path, Format::Json).unwrap();
        set(&mut buffer, "/dev_host", json!("shop.example.test"));
        let theirs = ODD.replace("acme-web\" ,", "acme-shop\" ,");
        fs::write(&path, &theirs).unwrap();
        assert!(matches!(buffer.save(), Err(SaveError::Conflict)));
        assert_eq!(buffer.phase(), Phase::ChangedOutside);
        assert_eq!(fs::read_to_string(&path).unwrap(), theirs);
        assert!(buffer.draft().contains("shop.example.test"));
        // A save stays refused until the user picks.
        assert!(matches!(buffer.save(), Err(SaveError::Conflict)));
    }

    #[test]
    fn an_outside_edit_with_no_draft_reloads_quietly() {
        let dir = Dir::new();
        let path = dir.file(ODD);
        let mut buffer = Buffer::open(&path, Format::Json).unwrap();
        let theirs = ODD.replace("acme-web\" ,", "acme-shop\" ,");
        fs::write(&path, &theirs).unwrap();
        assert_eq!(buffer.check_disk().unwrap(), DiskCheck::Reloaded);
        assert_eq!(buffer.draft(), theirs);
        assert_eq!(buffer.phase(), Phase::Clean);
    }

    #[test]
    fn reload_drops_the_edits_only_after_handing_them_back_as_a_patch() {
        let dir = Dir::new();
        let path = dir.file(ODD);
        let mut buffer = Buffer::open(&path, Format::Json).unwrap();
        set(&mut buffer, "/dev_host", json!("shop.example.test"));
        let theirs = ODD.replace("acme-web\" ,", "acme-shop\" ,");
        fs::write(&path, &theirs).unwrap();
        assert_eq!(buffer.check_disk().unwrap(), DiskCheck::Conflict);
        let patch = buffer.reload().unwrap();
        assert!(patch.contains("-\t\"dev_host\":\"acme-web.example.test\""));
        assert!(patch.contains("+\t\"dev_host\":\"shop.example.test\""));
        assert_eq!(buffer.draft(), theirs);
        assert_eq!(buffer.phase(), Phase::Clean);
    }

    #[test]
    fn keep_mine_replaces_only_the_version_the_user_saw() {
        let dir = Dir::new();
        let path = dir.file(ODD);
        let mut buffer = Buffer::open(&path, Format::Json).unwrap();
        set(&mut buffer, "/dev_host", json!("shop.example.test"));
        let theirs = ODD.replace("acme-web\" ,", "acme-shop\" ,");
        fs::write(&path, &theirs).unwrap();
        buffer.check_disk().unwrap();
        assert!(buffer.keep_mine());
        assert_eq!(buffer.phase(), Phase::Dirty);
        assert!(buffer.overwrite_armed());

        // A third version lands before the save: Keep mine no longer covers it.
        let third = ODD.replace("acme-web\" ,", "acme-third\" ,");
        fs::write(&path, &third).unwrap();
        assert!(matches!(buffer.save(), Err(SaveError::Conflict)));
        assert_eq!(fs::read_to_string(&path).unwrap(), third);
        assert!(!buffer.overwrite_armed());

        assert!(buffer.keep_mine());
        assert_eq!(buffer.save().unwrap(), Saved::Written { verified: true });
        assert_eq!(fs::read_to_string(&path).unwrap(), buffer.draft());
        // What it replaced is what Restore previous version offers.
        assert!(buffer.restore_previous());
        assert_eq!(buffer.draft(), third);
    }

    #[test]
    fn merge_replays_edits_that_touch_other_keys() {
        let dir = Dir::new();
        let path = dir.file(ODD);
        let mut buffer = Buffer::open(&path, Format::Json).unwrap();
        set(&mut buffer, "/dev_host", json!("shop.example.test"));
        set(&mut buffer, "/sessions/mux", json!("tmux"));
        let theirs = ODD.replace("\"migrate\",", "\"migrate-db\",");
        fs::write(&path, &theirs).unwrap();
        buffer.check_disk().unwrap();
        buffer.merge().unwrap();
        assert_eq!(buffer.phase(), Phase::Dirty);
        let merged = json::parse(buffer.draft()).unwrap().to_value();
        assert_eq!(merged["lifecycle"]["up"]["before"][0]["name"], "migrate-db");
        assert_eq!(merged["dev_host"], "shop.example.test");
        assert_eq!(merged["sessions"]["mux"], "tmux");
        buffer.save().unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), buffer.draft());
    }

    #[test]
    fn merge_is_off_when_both_sides_touched_a_key_or_source_was_edited() {
        let dir = Dir::new();
        let path = dir.file(ODD);
        let mut buffer = Buffer::open(&path, Format::Json).unwrap();
        set(&mut buffer, "/dev_host", json!("shop.example.test"));
        fs::write(
            &path,
            ODD.replace("acme-web.example.test", "other.example.test"),
        )
        .unwrap();
        buffer.check_disk().unwrap();
        assert_eq!(
            buffer.merge_check(),
            Err(MergeBlock::Conflicts(JsonPath::parse("/dev_host")))
        );
        assert!(buffer.merge().is_err());
        assert_eq!(buffer.phase(), Phase::ChangedOutside);

        // A reordered array is a conflict for any edit inside it.
        let mut buffer = Buffer::open(&dir.file(ODD), Format::Json).unwrap();
        buffer
            .edit(Op::Insert {
                array: JsonPath::parse("/lifecycle/up/before"),
                index: 1,
                value: json!({ "name": "seed", "command": "bun run seed" }),
            })
            .unwrap();
        fs::write(
            &path,
            ODD.replace(
                "db:migrate\"}",
                "db:migrate\"}, {\"name\": \"lint\", \"command\": \"x\"}",
            ),
        )
        .unwrap();
        buffer.check_disk().unwrap();
        assert_eq!(
            buffer.merge_check(),
            Err(MergeBlock::Conflicts(JsonPath::parse(
                "/lifecycle/up/before"
            )))
        );

        let mut buffer = Buffer::open(&dir.file(ODD), Format::Json).unwrap();
        let text = buffer.draft().replace("acme-web\"", "acme-x\"");
        buffer.set_text(&text);
        fs::write(
            &path,
            ODD.replace("auto_branch\":true", "auto_branch\":false"),
        )
        .unwrap();
        buffer.check_disk().unwrap();
        assert_eq!(buffer.merge_check(), Err(MergeBlock::SourceEdits));
    }

    struct FailAt(SaveStep);

    impl Faults for FailAt {
        fn at(&self, step: SaveStep, _target: &Path) -> io::Result<()> {
            if step == self.0 {
                Err(io::Error::other("injected"))
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn a_failed_write_leaves_the_file_intact_and_the_draft_dirty() {
        for step in [
            SaveStep::CreateTemp,
            SaveStep::Write,
            SaveStep::Sync,
            SaveStep::Rename,
        ] {
            let dir = Dir::new();
            let path = dir.file(ODD);
            let mut buffer = Buffer::open(&path, Format::Json).unwrap();
            set(&mut buffer, "/dev_host", json!("shop.example.test"));
            assert!(
                matches!(buffer.save_with(&FailAt(step)), Err(SaveError::Write(_))),
                "{step:?}"
            );
            assert_eq!(fs::read_to_string(&path).unwrap(), ODD, "{step:?}");
            assert_eq!(dir.entries(), vec!["hack.config.json"], "{step:?}");
            assert_eq!(buffer.phase(), Phase::Dirty);
            // Retrying without the fault saves.
            buffer.save().unwrap();
            assert!(
                fs::read_to_string(&path)
                    .unwrap()
                    .contains("shop.example.test")
            );
        }
    }

    struct RaceAfterRename(Cell<bool>);

    impl Faults for RaceAfterRename {
        fn at(&self, step: SaveStep, target: &Path) -> io::Result<()> {
            if step == SaveStep::AfterRename && !self.0.replace(true) {
                fs::write(target, "{\"name\": \"racer\"}")?;
            }
            Ok(())
        }
    }

    #[test]
    fn a_writer_that_races_the_rename_is_caught_by_the_verify_read() {
        let dir = Dir::new();
        let path = dir.file(ODD);
        let mut buffer = Buffer::open(&path, Format::Json).unwrap();
        set(&mut buffer, "/dev_host", json!("shop.example.test"));
        assert_eq!(
            buffer
                .save_with(&RaceAfterRename(Cell::new(false)))
                .unwrap(),
            Saved::Written { verified: false }
        );
        assert_eq!(buffer.phase(), Phase::ChangedOutside);
        assert_eq!(buffer.outside().unwrap().theirs, "{\"name\": \"racer\"}");
        // The saved text is still the draft and still dirty.
        assert!(buffer.draft().contains("shop.example.test"));
        assert!(
            buffer
                .edits_as_patch()
                .contains("+\t\"dev_host\":\"shop.example.test\"")
        );
        // The racer's file has no dev_host, which the user also edited, so
        // Merge is off and names the key.
        assert_eq!(
            buffer.merge_check(),
            Err(MergeBlock::Conflicts(JsonPath::parse("/dev_host")))
        );
    }

    #[test]
    fn a_delete_after_a_conflict_or_keep_mine_can_still_be_recreated() {
        let dir = Dir::new();
        let path = dir.file(ODD);
        let mut buffer = Buffer::open(&path, Format::Json).unwrap();
        set(&mut buffer, "/name", json!("shop"));
        fs::write(&path, ODD.replace("acme-web\" ,", "other\" ,")).unwrap();
        assert_eq!(buffer.check_disk().unwrap(), DiskCheck::Conflict);
        fs::remove_file(&path).unwrap();
        assert_eq!(buffer.check_disk().unwrap(), DiskCheck::Deleted);
        assert_eq!(buffer.phase(), Phase::Deleted);
        assert!(buffer.recreate());
        assert_eq!(buffer.phase(), Phase::Dirty);
        buffer.save().unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), buffer.draft());

        let mut buffer = Buffer::open(&path, Format::Json).unwrap();
        set(&mut buffer, "/name", json!("shop-2"));
        fs::write(&path, ODD).unwrap();
        buffer.check_disk().unwrap();
        assert!(buffer.keep_mine());
        fs::remove_file(&path).unwrap();
        assert_eq!(buffer.check_disk().unwrap(), DiskCheck::Deleted);
        assert_eq!(buffer.phase(), Phase::Deleted);
    }

    #[test]
    fn keep_mine_disarms_when_the_file_returns_to_base() {
        let dir = Dir::new();
        let path = dir.file(ODD);
        let mut buffer = Buffer::open(&path, Format::Json).unwrap();
        set(&mut buffer, "/name", json!("shop"));
        fs::write(&path, ODD.replace("acme-web\" ,", "other\" ,")).unwrap();
        buffer.check_disk().unwrap();
        assert!(buffer.keep_mine());
        fs::write(&path, ODD).unwrap();
        assert_eq!(buffer.save().unwrap(), Saved::Written { verified: true });
        assert!(fs::read_to_string(&path).unwrap().contains("\"shop\""));
    }

    #[test]
    fn a_non_text_outside_change_never_loads_quietly() {
        let dir = Dir::new();
        let path = dir.file(ODD);
        let mut buffer = Buffer::open(&path, Format::Json).unwrap();
        fs::write(&path, b"{\"name\": \"\xff\"}").unwrap();
        assert_eq!(buffer.check_disk().unwrap(), DiskCheck::Conflict);
        assert_eq!(buffer.draft(), ODD);
        assert_eq!(buffer.reload(), None);
        assert_eq!(buffer.merge_check(), Err(MergeBlock::TheirsInvalid));
        assert!(buffer.keep_mine());
        buffer.save().unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), ODD);
        // The bytes it replaced weren't text, so there's nothing to restore.
        assert!(!buffer.can_restore_previous());
    }

    #[test]
    fn merge_is_off_when_the_other_writer_changed_an_array_the_edit_indexes_into() {
        let dir = Dir::new();
        let path = dir.file(ODD);
        let mut buffer = Buffer::open(&path, Format::Json).unwrap();
        set(&mut buffer, "/lifecycle/up/before/0/command", json!("mine"));
        // Theirs inserts a new first step with the same command as Base's.
        fs::write(
            &path,
            ODD.replace(
                "[\n\t\t\t{\"name\": \"migrate\"",
                "[\n\t\t\t{\"name\": \"lint\", \"command\": \"bun run db:migrate\"},\n\t\t\t{\"name\": \"migrate\"",
            ),
        )
        .unwrap();
        buffer.check_disk().unwrap();
        assert_eq!(
            buffer.merge_check(),
            Err(MergeBlock::Conflicts(JsonPath::parse(
                "/lifecycle/up/before"
            )))
        );
    }

    #[test]
    fn a_deleted_file_is_recreated_only_on_request() {
        let dir = Dir::new();
        let path = dir.file(ODD);
        let mut buffer = Buffer::open(&path, Format::Json).unwrap();
        set(&mut buffer, "/name", json!("shop"));
        fs::remove_file(&path).unwrap();
        assert_eq!(buffer.check_disk().unwrap(), DiskCheck::Deleted);
        assert_eq!(buffer.phase(), Phase::Deleted);
        assert!(matches!(buffer.save(), Err(SaveError::Deleted)));
        assert!(!path.exists());
        assert!(buffer.recreate());
        buffer.save().unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), buffer.draft());
    }

    #[test]
    fn an_unparseable_draft_never_saves() {
        let dir = Dir::new();
        let path = dir.file(ODD);
        let mut buffer = Buffer::open(&path, Format::Json).unwrap();
        buffer.set_text("{\n  // a comment\n}");
        let Err(SaveError::Invalid(error)) = buffer.save() else {
            panic!("expected a syntax refusal");
        };
        assert_eq!(error.line, 2);
        assert_eq!(fs::read_to_string(&path).unwrap(), ODD);
        assert!(matches!(
            buffer.edit(Op::Remove {
                path: JsonPath::parse("/name")
            }),
            Err(PatchError::Syntax(_))
        ));
    }

    #[test]
    fn form_and_source_share_one_history() {
        let dir = Dir::new();
        let mut buffer = Buffer::open(&dir.file(ODD), Format::Json).unwrap();
        set(&mut buffer, "/name", json!("shop"));
        let after_form = buffer.draft().to_owned();
        buffer.set_text(&after_form.replace("shop", "shop-2"));
        assert!(buffer.undo());
        assert_eq!(buffer.draft(), after_form);
        assert!(buffer.undo());
        assert_eq!(buffer.draft(), ODD);
        assert!(buffer.redo());
        assert_eq!(buffer.draft(), after_form);
        buffer.revert();
        assert_eq!(buffer.draft(), ODD);
        assert!(buffer.undo());
        assert_eq!(buffer.draft(), after_form);
    }

    #[test]
    fn several_edits_are_one_undo_step_and_all_or_nothing() {
        let dir = Dir::new();
        let mut buffer = Buffer::open(&dir.file(ODD), Format::Json).unwrap();
        buffer
            .edit_all(vec![
                Op::Set {
                    path: JsonPath::parse("/name"),
                    value: json!("shop"),
                },
                Op::Remove {
                    path: JsonPath::parse("/dev_host"),
                },
            ])
            .unwrap();
        assert!(buffer.draft().contains("\"shop\"") && !buffer.draft().contains("dev_host"));
        assert!(buffer.undo());
        assert_eq!(buffer.draft(), ODD);
        // A failing edit leaves the draft untouched.
        assert!(
            buffer
                .edit_all(vec![
                    Op::Set {
                        path: JsonPath::parse("/name"),
                        value: json!("x"),
                    },
                    Op::Remove {
                        path: JsonPath::parse("/nope"),
                    },
                ])
                .is_err()
        );
        assert_eq!(buffer.draft(), ODD);
    }

    #[test]
    fn removing_a_created_key_removes_the_object_the_app_made_for_it() {
        let dir = Dir::new();
        let mut buffer = Buffer::open(&dir.file(ODD), Format::Json).unwrap();
        set(&mut buffer, "/sessions/mux", json!("tmux"));
        buffer.remove(&JsonPath::parse("/sessions/mux")).unwrap();
        assert_eq!(buffer.draft(), ODD);
        // An object the user wrote stays, even when it ends up empty.
        buffer
            .remove(&JsonPath::parse("/worktree/auto_branch"))
            .unwrap();
        assert!(buffer.draft().contains("\"worktree\" :{}"));
    }

    #[cfg(unix)]
    #[test]
    fn a_file_made_writable_after_open_becomes_savable() {
        use std::os::unix::fs::PermissionsExt as _;
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            return; // root can write a 0444 file, so there's nothing to test
        }
        let dir = Dir::new();
        let path = dir.file(ODD);
        fs::set_permissions(&path, Permissions::from_mode(0o444)).unwrap();
        let mut buffer = Buffer::open(&path, Format::Json).unwrap();
        assert!(buffer.read_only());
        assert_eq!(buffer.untrusted(), None);
        fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
        assert_eq!(buffer.recheck_access(), None);
        assert!(!buffer.read_only());
        set(&mut buffer, "/name", json!("shop"));
        assert_eq!(buffer.save().unwrap(), Saved::Written { verified: true });
        // A caller's own read-only choice survives the recheck.
        buffer.set_read_only(true);
        buffer.recheck_access();
        assert!(buffer.read_only());
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_checkout_never_saves() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = Dir::new();
        let path = dir.file(ODD);
        fs::set_permissions(&path, Permissions::from_mode(0o444)).unwrap();
        let mut buffer = Buffer::open(&path, Format::Json).unwrap();
        // Root can write anything; the flag is what the UI reads either way.
        if !buffer.read_only() {
            buffer.set_read_only(true);
        }
        set(&mut buffer, "/name", json!("shop"));
        assert!(matches!(buffer.save(), Err(SaveError::ReadOnly)));
        assert_eq!(fs::read_to_string(&path).unwrap(), ODD);
    }

    #[cfg(unix)]
    #[test]
    fn a_deleted_file_under_a_linked_ancestor_can_be_recreated() {
        // As on macOS, where /var and /tmp are links to /private: a link
        // above the project is fine.
        let dir = Dir::new();
        let real = dir.0.join("real");
        fs::create_dir_all(real.join(".hack")).unwrap();
        let via = dir.0.join("via");
        std::os::unix::fs::symlink(&real, &via).unwrap();
        let path = via.join(".hack/hack.config.json");
        fs::write(&path, ODD).unwrap();
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(real.join(".hack"), Permissions::from_mode(0o755)).unwrap();
            fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
        }
        let mut buffer = Buffer::open(&path, Format::Json).unwrap();
        assert_eq!(buffer.untrusted(), None);
        set(&mut buffer, "/name", json!("shop"));
        fs::remove_file(&path).unwrap();
        assert_eq!(buffer.check_disk().unwrap(), DiskCheck::Deleted);
        assert!(buffer.recreate());
        buffer.save().unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), buffer.draft());
    }

    #[cfg(unix)]
    #[test]
    fn a_draft_larger_than_config_reads_is_never_saved() {
        let dir = Dir::new();
        let path = dir.file(ODD);
        let mut buffer = Buffer::open(&path, Format::Json).unwrap();
        let pad = "x".repeat(usize::try_from(disk::MAX_BYTES).unwrap());
        buffer.set_text(&format!("{{\"pad\": \"{pad}\"}}"));
        assert!(matches!(buffer.save(), Err(SaveError::TooLarge)));
        assert_eq!(fs::read_to_string(&path).unwrap(), ODD);
        assert!(buffer.is_dirty());
    }

    #[test]
    fn undo_history_is_bounded_by_bytes() {
        // A 4 MiB draft edited keystroke by keystroke keeps a few whole
        // copies, not 200; the latest step still undoes.
        let dir = Dir::new();
        let pad = "x".repeat(4 * 1024 * 1024 - 64);
        let mut buffer =
            Buffer::open(&dir.file(&format!("{{\"pad\": \"{pad}\"}}")), Format::Json).unwrap();
        for n in 0..40 {
            buffer.set_text(&format!("{{\"pad\": \"{pad}\", \"n\": {n}}}"));
        }
        let kept: usize = buffer.undo.iter().map(|step| step.draft.len()).sum();
        assert!(kept <= HISTORY_BYTES, "{kept}");
        assert!(buffer.undo.len() < 40);
        assert!(buffer.undo());
        assert!(buffer.draft().ends_with("\"n\": 38}"));
    }

    #[test]
    fn a_disk_copy_without_its_native_marker_marks_the_buffer_as_a_repair() {
        let dir = Dir::new();
        let native = Buffer::open(&dir.file("{\"schema_version\": 1}"), Format::Json).unwrap();
        assert!(!native.base_unmarked());
        // Broken on disk, or saved without schema_version: either way the
        // draft may be what restores the marker.
        let broken = Buffer::open(&dir.file("{\"schema_version\": 1,"), Format::Json).unwrap();
        assert!(broken.base_unmarked());
        let unmarked = Buffer::open(&dir.file("{\"name\": \"shop\"}"), Format::Json).unwrap();
        assert!(unmarked.base_unmarked());
        // Nested schema_version isn't the marker.
        let nested =
            Buffer::open(&dir.file("{\"x\": {\"schema_version\": 1}}"), Format::Json).unwrap();
        assert!(nested.base_unmarked());
    }

    #[test]
    fn a_config_that_is_a_link_is_never_read_or_written() {
        let dir = Dir::new();
        let real = dir.0.join("real.json");
        let other = dir.0.join("other.json");
        fs::write(&real, ODD).unwrap();
        fs::write(&other, ODD).unwrap();
        let link = dir.0.join(".hack/hack.config.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(matches!(
            Buffer::open(&link, Format::Json),
            Err(OpenError::Refused("is a symbolic link"))
        ));
        // A plain file replaced by a link after open: never written through.
        fs::remove_file(&link).unwrap();
        let path = dir.file(ODD);
        let mut buffer = Buffer::open(&path, Format::Json).unwrap();
        set(&mut buffer, "/name", json!("shop"));
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&other, &path).unwrap();
        assert!(matches!(buffer.save(), Err(SaveError::Untrusted(_))));
        assert!(buffer.check_disk().is_err());
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(dir.0.join("not-yet.json"), &path).unwrap();
        assert!(buffer.save().is_err());
        assert_eq!(fs::read_to_string(&real).unwrap(), ODD);
        assert_eq!(fs::read_to_string(&other).unwrap(), ODD);
        assert!(!dir.0.join("not-yet.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn only_a_bounded_regular_file_is_read() {
        let dir = Dir::new();
        let fifo = dir.0.join(".hack/hack.config.json");
        let name = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: a valid path; mkfifo only creates the node.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert!(matches!(
            Buffer::open(&fifo, Format::Json),
            Err(OpenError::Refused("is not a regular file"))
        ));
        fs::remove_file(&fifo).unwrap();
        let big = format!("{{\"name\": \"{}\"}}", "x".repeat(disk::MAX_BYTES as usize));
        let path = dir.file(&big);
        assert!(matches!(
            Buffer::open(&path, Format::Json),
            Err(OpenError::Refused("is too large to be a Hack config"))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_save_keeps_a_mode_tightened_after_open() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = Dir::new();
        let path = dir.file(ODD);
        fs::set_permissions(&path, Permissions::from_mode(0o666)).unwrap();
        let mut buffer = Buffer::open(&path, Format::Json).unwrap();
        assert!(buffer.untrusted().is_some());
        fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
        set(&mut buffer, "/name", json!("shop"));
        assert_eq!(buffer.save().unwrap(), Saved::Written { verified: true });
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o644
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_shared_config_folder_is_never_saved_into() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = Dir::new();
        let path = dir.file(ODD);
        fs::set_permissions(dir.0.join(".hack"), Permissions::from_mode(0o777)).unwrap();
        let mut buffer = Buffer::open(&path, Format::Json).unwrap();
        assert!(buffer.untrusted().unwrap().contains("not yours alone"));
        set(&mut buffer, "/name", json!("shop"));
        assert!(matches!(buffer.save(), Err(SaveError::Untrusted(_))));
        assert_eq!(fs::read_to_string(&path).unwrap(), ODD);
        // The folder became shared after open: the save checks again.
        fs::set_permissions(dir.0.join(".hack"), Permissions::from_mode(0o755)).unwrap();
        let mut buffer = Buffer::open(&path, Format::Json).unwrap();
        set(&mut buffer, "/name", json!("shop"));
        fs::set_permissions(dir.0.join(".hack"), Permissions::from_mode(0o777)).unwrap();
        assert!(matches!(buffer.save(), Err(SaveError::Untrusted(_))));
        assert_eq!(fs::read_to_string(&path).unwrap(), ODD);
        // Private again: the same draft saves.
        fs::set_permissions(dir.0.join(".hack"), Permissions::from_mode(0o755)).unwrap();
        assert_eq!(buffer.save().unwrap(), Saved::Written { verified: true });
        assert_eq!(buffer.untrusted(), None);
        assert!(fs::read_to_string(&path).unwrap().contains("\"shop\""));
    }
}
