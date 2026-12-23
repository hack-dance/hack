use std::{
    env,
    fs::{self, DirBuilder},
    io,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};

// A concurrent fork can inherit the writer to a fixture executable until
// exec, making another test's spawn fail with ETXTBSY. Keep that boundary
// inside one fixture per test binary, including the PTY tests.
static FIXTURE: std::sync::Mutex<()> = std::sync::Mutex::new(());
static NEXT: AtomicUsize = AtomicUsize::new(0);
pub struct Fixture {
    pub path: PathBuf,
    pub binary: PathBuf,
    _lease: std::sync::MutexGuard<'static, ()>,
}

impl Fixture {
    pub fn new() -> Self {
        Self::under(&env::temp_dir())
    }
    pub fn under(parent: &std::path::Path) -> Self {
        let lease = FIXTURE.lock().unwrap_or_else(|e| e.into_inner());
        let path = loop {
            let suffix = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = parent.join(format!("hcli-{}-{suffix}", std::process::id()));
            match DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => break dir.canonicalize().unwrap(),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("fixture: {e}"),
            }
        };
        let binary = path.join("hack");
        fs::copy(env!("CARGO_BIN_EXE_hack"), &binary).unwrap();
        fs::create_dir(path.join(".hack")).unwrap();
        fs::write(
            path.join(".hack/hack.config.json"),
            br#"{"name":"dashboard"}"#,
        )
        .unwrap();
        Self {
            path,
            binary,
            _lease: lease,
        }
    }
    pub fn script(&self, name: &str, body: &str) {
        let file = self.path.join(name);
        fs::write(&file, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
    }

    pub fn cmd(&self) -> Command {
        self.command_at(&self.binary)
    }
    pub fn command_at(&self, binary: &std::path::Path) -> Command {
        let mut cmd = Command::new(binary);
        cmd.env_clear()
            .current_dir(&self.path)
            .env("PATH", format!("{}:/usr/bin:/bin", self.path.display()))
            .env("HOME", &self.path)
            .env("TMPDIR", &self.path)
            .env("HACK_DAEMON_AUTOSTART_DISABLE", "1")
            .env("HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK", "1")
            .env("HACK_HOST_PROBES_DISABLE", "1")
            .env("TERM", "xterm-256color")
            .env("NO_COLOR", "1");
        cmd
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}
