//! The login service has no interactive shell, project PATH, provider
//! credentials or inherited Docker selectors. Construct each command from
//! the same environment for discovery, readiness and launch.
use super::trust;
use crate::process::Task;
use std::{
    ffi::{CStr, OsStr, OsString},
    io,
    os::unix::ffi::OsStringExt,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::AtomicUsize,
    time::Duration,
};

pub(super) fn account() -> Option<(u32, OsString, PathBuf)> {
    let mut buffer = vec![0_u8; 64 * 1024];
    let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut found = std::ptr::null_mut();
    // SAFETY: entry and buffer remain valid during the call. On success
    // copy the account name and home directory before dropping the backing buffer.
    unsafe {
        let uid = libc::getuid();
        let rc = libc::getpwuid_r(
            uid,
            entry.as_mut_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut found,
        );
        if rc != 0
            || found != entry.as_mut_ptr()
            || (*found).pw_name.is_null()
            || (*found).pw_dir.is_null()
        {
            return None;
        }
        let name = CStr::from_ptr((*found).pw_name).to_bytes();
        let home = CStr::from_ptr((*found).pw_dir).to_bytes();
        (!name.is_empty()).then(|| {
            (
                uid,
                OsString::from_vec(name.to_vec()),
                PathBuf::from(OsString::from_vec(home.to_vec())),
            )
        })
    }
}

pub(super) struct Service<'a> {
    pub root: &'a Path,
    pub home: &'a Path,
    pub signal: &'a AtomicUsize,
    pub exe: PathBuf,
    pub login: bool,
    user: OsString,
    uid: u32,
    path: String,
}

impl<'a> Service<'a> {
    pub fn new(
        home: &'a Path,
        root: &'a Path,
        signal: &'a AtomicUsize,
        login: bool,
    ) -> Option<Self> {
        let (uid, user, _) = account()?;
        let path = trust::service_path(home)?;
        let exe = std::env::current_exe().ok()?;
        Some(Self {
            root,
            home,
            signal,
            exe,
            login,
            user,
            uid,
            path,
        })
    }
    pub fn command(&self, program: impl AsRef<OsStr>) -> Command {
        let mut c = Command::new(program);
        c.env_clear()
            .env("HOME", self.home)
            .env("HACK_HOME", self.root)
            .env("USER", &self.user)
            .env("LOGNAME", &self.user)
            .env("TMPDIR", "/tmp")
            .env("PATH", &self.path)
            .env("HACK_NO_INTERACTIVE", "1")
            .env("HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK", "1")
            .env("HACK_DAEMON_AUTOSTART_DISABLE", "1")
            .env("HACK_AUTOSTART_LOGIN", "1");
        if cfg!(target_os = "linux") {
            c.env("XDG_RUNTIME_DIR", format!("/run/user/{}", self.uid));
        }
        c
    }
    pub fn up(&self, project: &serde_json::Value) -> Option<Command> {
        let mut cmd = if self.login && cfg!(target_os = "linux") {
            let mut scope = self.command("systemd-run");
            scope
                .args(["--user", "--scope", "--quiet"])
                .arg(format!(
                    "--unit=hack-autostart-{}",
                    crate::process::uuid().ok()?
                ))
                .arg(&self.exe);
            scope
        } else {
            self.command(&self.exe)
        };
        cmd.args([
            "up",
            "-d",
            "--no-interactive",
            "--json",
            "--path",
            project["repoRoot"].as_str()?,
        ]);
        if let Some(branch) = project["autostart"]["branch"]
            .as_str()
            .filter(|s| !s.is_empty())
        {
            cmd.arg(format!("--branch={branch}"));
        }
        cmd.env("HACK_AUTOSTART_PROJECT_ID", project["id"].as_str()?);
        Some(cmd)
    }
    pub fn capture(&self, cmd: &mut Command, limit: Duration) -> io::Result<Output> {
        Task::capture_bounded(cmd, &[], self.signal, limit, 64 * 1024, 4 * 1024 * 1024)
    }
    pub fn ready(&self, remaining: Duration) -> bool {
        let mut cmd = self.command("docker");
        cmd.args(["info", "--format", "{{.ID}}"]);
        self.capture(&mut cmd, remaining.min(Duration::from_secs(2)))
            .is_ok_and(|out| out.status.success())
    }
    pub fn routing(&self) -> bool {
        if trust::refusal(self.home, self.signal).is_some() {
            return false;
        }
        let mut cmd = self.command(&self.exe);
        cmd.args(["global", "up", "--no-interactive"])
            .env("COMPOSE_ENV_FILES", "/dev/null");
        self.capture(&mut cmd, Duration::from_secs(60))
            .is_ok_and(|out| out.status.success())
    }
}
