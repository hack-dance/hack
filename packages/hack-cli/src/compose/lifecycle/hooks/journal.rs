use super::*;
use std::{ffi::CString, fs::File, io::Write, os::unix::fs::MetadataExt};

struct Sink {
    directory: Directory,
    name: CString,
    file: File,
}

impl Sink {
    fn open(dir: &Path, project_name: &str) -> Option<Self> {
        let project = Directory::hold(dir, false)?;
        project.ensure_child(c".internal").ok()?;
        let parent = Directory::hold(&dir.join(".internal"), false)?;
        parent.ensure_child(c"lifecycle").ok()?;
        let root = dir.join(".internal/lifecycle");
        let directory = Directory::hold(&root, true)?;
        let name = CString::new(format!("{}.log", project_name.to_ascii_lowercase())).ok()?;
        let path = root.join(name.to_str().ok()?);
        if !inputs::absent(&path) && !path.symlink_metadata().ok()?.is_file() {
            return None;
        }
        let file = directory
            .file(&name, libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT)
            .ok()?;
        project.check()?;
        parent.check()?;
        Some(Self {
            directory,
            name,
            file,
        })
    }

    fn append(&mut self, line: &[u8]) -> Option<()> {
        let meta = self.file.metadata().ok()?;
        // SAFETY: getuid does not dereference a pointer.
        if !meta.is_file()
            || meta.uid() != unsafe { libc::getuid() }
            || meta.nlink() != 1
            || meta.mode() & 0o7777 != 0o600
        {
            return None;
        }
        self.directory.check()?;
        if !self.directory.names(&self.name, &meta) {
            return None;
        }
        self.file.write_all(line).ok()
    }
}

pub(in crate::compose::lifecycle) struct Journal {
    sink: Option<Sink>,
    service: String,
    warned: bool,
}

impl Journal {
    pub fn open(scope: &Scope, service: &str) -> Self {
        Self::for_project(&scope.selection.project.dir, scope.project, service)
    }
    pub fn for_project(dir: &Path, project: &str, service: &str) -> Self {
        let service = service
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(96)
            .collect();
        Self {
            sink: Sink::open(dir, project),
            service,
            warned: false,
        }
    }
    pub fn append(&mut self, stream: &str, message: &str) {
        if self.warned {
            return;
        }
        let text = message
            .replace("\r\n", " ")
            .replace('\n', " ")
            .replace('\t', "    ");
        let line = format!("{}\t{}\t{stream}\t{text}\n", output::now(), self.service);
        if self
            .sink
            .as_mut()
            .and_then(|s| s.append(line.as_bytes()))
            .is_none()
        {
            output::diagnostic(
                "WARN: Lifecycle output is no longer saved to the log for this hook: private log unavailable",
            );
            self.warned = true;
            self.sink = None;
        }
    }
}
