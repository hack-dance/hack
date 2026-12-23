//! Resolve a literal executable in the child's environment and checkout.
//! execvp can run /bin/sh when a file has no executable format. The host
//! command contract permits a shell only when the caller requested one.
use std::{
    collections::BTreeMap,
    env,
    ffi::{CString, OsStr, OsString},
    io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command},
};

fn executable(path: &Path) -> bool {
    // Darwin may allow X_OK for a privileged caller even when the file
    // has no execute bits. Keep searching PATH in that case.
    if !path
        .metadata()
        .is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0)
    {
        return false;
    }
    let Ok(name) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: name is live and NUL-terminated. execve checks again at launch.
    unsafe { libc::access(name.as_ptr(), libc::X_OK) == 0 }
}

fn resolve(root: &Path, name: &OsStr, paths: Option<&OsString>) -> Option<PathBuf> {
    if name.as_bytes().contains(&b'/') {
        let path = root.join(name);
        return executable(&path).then_some(path);
    }
    if name.is_empty() {
        return None;
    }
    // Bun skips empty PATH entries. Only an explicit "." selects the
    // current directory. Relative entries are based at the project root.
    env::split_paths(paths?)
        .filter(|part| !part.as_os_str().is_empty())
        .map(|part| root.join(part).join(name))
        .find(|path| executable(path))
}

// Each pointer refers into an owned, immutable CString allocation. Moving
// this value cannot move a string's bytes. Prepare both vectors before fork.
struct Strings {
    _values: Vec<CString>,
    pointers: Vec<*const libc::c_char>,
}
// SAFETY: the pointers never leave this owner and are only read by execve.
unsafe impl Send for Strings {}
// SAFETY: sharing only exposes the same immutable, lifetime-bound storage.
unsafe impl Sync for Strings {}

impl Strings {
    fn new(values: impl Iterator<Item = OsString>) -> Option<Self> {
        let values = values
            .map(|v| CString::new(v.as_bytes()))
            .collect::<Result<Vec<_>, _>>()
            .ok()?;
        let mut pointers = values.iter().map(|s| s.as_ptr()).collect::<Vec<_>>();
        pointers.push(std::ptr::null());
        Some(Self {
            _values: values,
            pointers,
        })
    }
    fn as_ptr(&self) -> *const *const libc::c_char {
        self.pointers.as_ptr()
    }
}

pub(crate) struct Program {
    root: PathBuf,
    path: CString,
    argv: Strings,
    env: Strings,
}

impl Program {
    pub(crate) fn canonical(input: &Path) -> Option<PathBuf> {
        let path = input.canonicalize().ok()?;
        executable(&path).then_some(path)
    }
    pub(crate) fn on_path(name: &str) -> Option<PathBuf> {
        let cwd = env::current_dir().ok()?;
        resolve(&cwd, OsStr::new(name), env::var_os("PATH").as_ref())
    }
    pub fn prepare(command: &Command) -> Option<Self> {
        Self::resolve(command, env::vars_os().collect())
    }

    /// For transport helpers, the caller supplies the complete environment.
    /// Resolve the executable from that PATH and never add inherited values.
    pub fn isolated(command: &Command) -> Option<Command> {
        Some(Self::resolve(command, BTreeMap::new())?.into_command())
    }

    fn resolve(command: &Command, mut env: BTreeMap<OsString, OsString>) -> Option<Self> {
        let root = command.get_current_dir()?.to_owned();
        for (key, value) in command.get_envs() {
            if let Some(value) = value {
                env.insert(key.to_owned(), value.to_owned());
            } else {
                env.remove(key);
            }
        }
        let name = command.get_program();
        let path = resolve(&root, name, env.get(OsStr::new("PATH")))?;
        let argv = std::iter::once(name)
            .chain(command.get_args())
            .map(OsStr::to_owned);
        let entries = env.into_iter().map(|(mut key, value)| {
            key.push("=");
            key.push(value);
            key
        });
        Some(Self {
            root,
            path: CString::new(path.as_os_str().as_bytes()).ok()?,
            argv: Strings::new(argv)?,
            env: Strings::new(entries)?,
        })
    }

    pub fn spawn(self, group: Option<i32>) -> io::Result<Child> {
        self.command(group, group.is_none()).spawn()
    }

    /// Use literal execve for both foreground tools and captured probes.
    /// The caller can still configure stdio and the process group.
    pub fn into_command(self) -> Command {
        self.command(None, false)
    }

    /// The child reads inherited stdin but needs its own process group
    /// for cancellation. Establish it before the literal execve. A later
    /// pre_exec callback never runs after a successful execve.
    pub fn into_session(self) -> Command {
        self.command(None, true)
    }

    fn command(self, group: Option<i32>, new_session: bool) -> Command {
        let mut command = Command::new(OsStr::from_bytes(self.path.as_bytes()));
        command.current_dir(self.root).env_clear();
        if let Some(pid) = group {
            command.process_group(pid);
        }
        let (path, argv, env) = (self.path, self.argv, self.env);
        // SAFETY: after fork only async-signal-safe calls are made. setsid
        // isolates a non-terminal child. On successful execve the CLOEXEC
        // spawn pipe closes; otherwise return errno without retrying.
        unsafe {
            command.pre_exec(move || {
                if new_session {
                    // A session leader could claim inherited console input
                    // when a shell reopens it. Darwin then revokes the PTY on
                    // exit, before the parent can restore its original modes.
                    // Use a private group without becoming a session leader
                    // when the inherited tty has no controlling group.
                    let console = libc::isatty(0) == 1 && libc::tcgetpgrp(0) <= 0;
                    let rc = if console {
                        libc::setpgid(0, 0)
                    } else {
                        libc::setsid()
                    };
                    if rc < 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                libc::execve(path.as_ptr(), argv.as_ptr(), env.as_ptr());
                Err(io::Error::last_os_error())
            });
        }
        command
    }
}
