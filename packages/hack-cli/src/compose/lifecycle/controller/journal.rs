//! Publish under the per-project state lock, preserving every other instance.
use super::*;
use std::os::unix::fs::MetadataExt;

const LIMIT: usize = 1024 * 1024;

fn ensure_file(folder: &Directory, name: &std::ffi::CStr) -> Option<()> {
    let file = folder
        .file(name, libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT)
        .ok()?;
    let meta = file.metadata().ok()?;
    (meta.mode() & 0o7777 == 0o600 && folder.names(name, &meta)).then_some(())?;
    folder.check()
}

pub(super) fn prepare(scope: &ProcessContext) -> Option<()> {
    let dir = &scope.checkout.dir;
    let project = Directory::hold(dir, false)?;
    project.ensure_child(c".internal").ok()?;
    let parent = Directory::hold(&dir.join(".internal"), false)?;
    parent.ensure_child(c"lifecycle").ok()?;
    let path = dir.join(".internal/lifecycle");
    let folder = Directory::hold(&path, true)?;
    let log = CString::new(format!("{}.log", scope.project.to_ascii_lowercase())).ok()?;
    ensure_file(&folder, &log)?;
    if inputs::absent(&path.join("state.json")) {
        let lock = wait::acquire(
            &folder,
            c"state.lock",
            scope.signal,
            Duration::from_secs(10),
        )
        .ok()?;
        if inputs::absent(&path.join("state.json")) {
            if !inputs::absent(&path.join("supervisor-state")) {
                return None;
            }
            lock.owns()?;
            folder.publish_json("state.json", &json!({"entries":[]}), LIMIT)?;
        }
    }
    project.check()?;
    parent.check()?;
    folder.check()
}

impl Lease<'_> {
    pub(super) fn save(&self, mut next: Option<Value>) -> Result<(), Error> {
        let lock = wait::acquire(
            self.folder,
            c"state.lock",
            self.signal,
            Duration::from_secs(10),
        )
        .map_err(|_| conflict())?;
        let record = Record::read(&self.dir.join(".internal/lifecycle/state.json"), LIMIT)
            .ok_or_else(conflict)?;
        let mut doc =
            hack_config_compiler::read_document(record.contents()).map_err(|_| conflict())?;
        let entries = doc["entries"].as_array_mut().ok_or_else(conflict)?;
        if let Some(row) = self.owner.entry.borrow().as_ref() {
            let index = entries
                .iter()
                .position(|item| item == row)
                .ok_or_else(conflict)?;
            entries.remove(index);
        }
        if let Some(row) = &mut next {
            row["updatedAt"] = json!(output::now());
            entries.push(row.clone());
            entries.sort_by(|a, b| {
                a["composeProject"]
                    .as_str()
                    .cmp(&b["composeProject"].as_str())
            });
        }
        let mut bytes = serde_json::to_vec_pretty(&doc).map_err(|_| conflict())?;
        bytes.push(b'\n');
        if bytes.len() > LIMIT {
            return Err(conflict());
        }
        self.check_owner()?;
        self.folder
            .replace(c"state.json", &bytes, || {
                lock.owns().ok_or_else(changed)?;
                self.claim.owns().ok_or_else(changed)?;
                record.unchanged().ok_or_else(changed)?;
                interrupted_exit(self.signal)
                    .is_none()
                    .then_some(())
                    .ok_or_else(changed)
            })
            .map_err(|_| conflict())?;
        let marker = next
            .as_ref()
            .is_some_and(|row| row["backend"] == "supervisor");
        self.owner.entry.replace(next);
        if marker {
            ensure_file(self.folder, c"supervisor-state").ok_or_else(conflict)?;
        }
        self.check_owner()
    }
}
