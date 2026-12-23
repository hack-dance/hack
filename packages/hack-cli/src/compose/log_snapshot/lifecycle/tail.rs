//! A private, read-only equivalent of tail -n N [-F] for the project log.
//! Seek by raw lines before applying filters. A live cursor follows the
//! selected filename even when the first writer has yet to create it.
use super::super::reader::Lines;
use crate::{inputs, project::Project, saved::Directory};
use std::{
    ffi::CString,
    fs::{File, Metadata},
    io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{FileExt, MetadataExt},
    },
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

const BLOCK: usize = 64 * 1024;
const INTERVAL: Duration = Duration::from_millis(125);

pub(super) fn directory(dir: &Path) -> Option<Option<Directory>> {
    let internal = dir.join(".internal");
    if inputs::absent(&internal) {
        return Some(None);
    }
    if !internal.symlink_metadata().ok()?.is_dir() || internal.canonicalize().ok()? != internal {
        return None;
    }
    let path = internal.join("lifecycle");
    if inputs::absent(&path) {
        return Some(None);
    }
    Directory::hold(&path, true).map(Some)
}

fn private(m: &Metadata) -> bool {
    // SAFETY: getuid has no preconditions.
    m.is_file()
        && m.nlink() == 1
        && m.uid() == unsafe { libc::getuid() }
        && m.mode() & 0o777 == 0o600
}

fn identity(m: &Metadata) -> (u64, u64) {
    (m.dev(), m.ino())
}

fn open_at(root: &Directory, name: &str) -> Option<File> {
    let component = CString::new(name).ok()?;
    let flags =
        libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC | libc::O_NOFOLLOW;
    // SAFETY: root is held and component is a NUL-terminated, single
    // filename built from the validated Compose label and ".log".
    let fd = unsafe { libc::openat(root.as_raw_fd(), component.as_ptr(), flags) };
    if fd < 0 {
        return None;
    }
    // SAFETY: successful openat returns a new owned descriptor.
    Some(unsafe { File::from_raw_fd(fd) })
}

fn offset(file: &File, end: u64, mut count: u64, signal: &AtomicUsize) -> Option<u64> {
    if count == 0 {
        return Some(end);
    }
    let mut block = vec![0; BLOCK];
    let mut at = end;
    while at > 0 {
        if signal.load(Ordering::Relaxed) != 0 {
            return None;
        }
        let n = at.min(BLOCK as u64) as usize;
        at -= n as u64;
        file.read_exact_at(&mut block[..n], at).ok()?;
        for i in (0..n).rev() {
            let next = at + i as u64 + 1;
            if block[i] == b'\n' && next < end {
                count -= 1;
                if count == 0 {
                    return Some(next);
                }
            }
        }
    }
    Some(0)
}

struct Cursor {
    file: File,
    id: (u64, u64),
    position: u64,
    end: u64,
    lines: Lines,
}

pub(crate) struct Tail {
    root: Option<Directory>,
    name: String,
    cursor: Option<Cursor>,
    next: Instant,
}

impl Tail {
    pub(super) fn open(
        project: &Project,
        label: &str,
        present: bool,
        count: u64,
        signal: &AtomicUsize,
    ) -> Option<Self> {
        if !crate::compose::target::valid(label) {
            return None;
        }
        let mut tail = Self {
            root: None,
            name: format!("{label}.log"),
            cursor: None,
            next: Instant::now(),
        };
        tail.refresh(project)?;
        if tail.cursor.is_some() != present {
            return None;
        }
        if let Some(cursor) = &mut tail.cursor {
            cursor.position = offset(&cursor.file, cursor.end, count, signal)?;
            if cursor.file.metadata().ok()?.len() < cursor.end {
                return None;
            }
        }
        Some(tail)
    }

    /// Revalidate the pinned file after the reverse scan and project
    /// recheck. An append is harmless, a different generation needs a
    /// fresh selection before either reader starts.
    pub fn check(&self, project: &Project) -> Option<()> {
        if let Some(root) = &self.root {
            root.check()?;
        }
        let path = project.dir.join(".internal/lifecycle").join(&self.name);
        match &self.cursor {
            Some(cursor) => {
                let named = path.symlink_metadata().ok()?;
                (private(&named) && identity(&named) == cursor.id && named.len() >= cursor.end)
                    .then_some(())
            }
            None => inputs::absent(&path).then_some(()),
        }
    }

    fn refresh(&mut self, project: &Project) -> Option<()> {
        self.next = Instant::now() + INTERVAL;
        if !project.unchanged() {
            return None;
        }
        if self.root.is_none() {
            self.root = directory(&project.dir)?;
        }
        let Some(root) = &self.root else {
            return Some(());
        };
        root.check()?;
        let path = project.dir.join(".internal/lifecycle").join(&self.name);
        let named = match path.symlink_metadata() {
            Ok(m) if private(&m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.cursor = None;
                return root.check();
            }
            _ => return None,
        };
        let id = identity(&named);
        if let Some(cursor) = self.cursor.as_mut().filter(|c| c.id == id) {
            if named.len() < cursor.end {
                cursor.position = 0;
                cursor.lines = Lines::default();
            }
            cursor.end = named.len();
        } else {
            let file = open_at(root, &self.name)?;
            let m = file.metadata().ok()?;
            let after = path.symlink_metadata().ok()?;
            if !private(&m) || !private(&after) || id != identity(&m) || id != identity(&after) {
                return None;
            }
            // A new generation starts at zero. Never join its first record
            // with an incomplete UTF-8 sequence or line from the old one.
            self.cursor = Some(Cursor {
                file,
                id,
                position: 0,
                end: m.len(),
                lines: Lines::default(),
            });
        }
        root.check()
    }

    /// Read one burst before yielding to Docker. A snapshot drains exactly
    /// the observed extent even when another process keeps appending.
    pub fn poll(
        &mut self,
        project: &Project,
        live: bool,
        mut line: impl FnMut(&str) -> io::Result<()>,
    ) -> io::Result<bool> {
        if live && Instant::now() >= self.next {
            self.refresh(project).ok_or(io::ErrorKind::InvalidData)?;
        }
        let Some(cursor) = &mut self.cursor else {
            return Ok(false);
        };
        if cursor.position < cursor.end {
            let mut block = [0; BLOCK];
            let n = (cursor.end - cursor.position).min(BLOCK as u64) as usize;
            let read = cursor.file.read_at(&mut block[..n], cursor.position)?;
            if read == 0 {
                if !live {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                self.next = Instant::now();
                return Ok(false);
            }
            cursor.position += read as u64;
            cursor.lines.feed(Some(&block[..read]), &mut line)?;
        }
        if cursor.position < cursor.end {
            return Ok(true);
        }
        if !live {
            cursor.lines.feed(None, line)?;
        }
        Ok(false)
    }
}
