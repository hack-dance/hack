//! A single owner starts both direct children and retains both handles.
//! The runtime watches the pipe for EOF and stops Caddy if this owner dies.
use super::{
    active::{self, Active, Authority},
    graph,
    socket::Challenge,
    storage::{self, Store},
    wire,
};
use crate::{
    native::RuntimeFile,
    process::{exit_ready, interrupted_exit, terminate},
    saved::{Directory, Record},
};
use hack_runtime_core::{
    Candidate,
    provider::{
        hostname_authority::ownership,
        shared_https::{Binding, Pool},
    },
};
use std::{
    fs,
    io::Write,
    net::{Ipv4Addr, TcpListener},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::AtomicUsize,
    thread,
    time::{Duration, Instant},
};

pub(super) fn scratch(label: &str) -> Option<Directory> {
    let parent = if cfg!(target_os = "macos") {
        "/private/tmp"
    } else {
        "/tmp"
    };
    let path = Path::new(parent).join(format!("{label}{}", &super::random_id()?[..16]));
    fs::DirBuilder::new().mode(0o700).create(&path).ok()?;
    Directory::hold(&path, true)
}

fn caddyfile(admin: &Path, authority: &Path, port: u16, permission: u16) -> Option<String> {
    // Both paths come from system-selected private directories. A placeholder
    // must never be expanded a second time by the Caddyfile adapter.
    let socket = |path: &Path, suffix: &str| {
        let s = path.to_str()?;
        if !path.is_absolute()
            || !s
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"/-_.".contains(&c))
        {
            return None;
        }
        Some(format!("\"unix/{s}{suffix}\""))
    };
    if port == 0 || permission == 0 || port == permission {
        return None;
    }
    Some(
        include_str!("Caddyfile")
            .replace("@ADMIN@", &socket(admin, "|0600")?)
            .replace("@AUTHORITY@", &socket(authority, "")?)
            .replace("@PERMISSION@", &permission.to_string())
            .replace("@HTTPS@", &port.to_string()),
    )
}

fn admin_ready(admin: &Path) -> Option<()> {
    let id = storage::socket(admin)?;
    let deadline = Instant::now() + Duration::from_millis(500);
    let mut conn = wire::connect(admin, deadline)?;
    conn.set_write_timeout(Some(deadline.checked_duration_since(Instant::now())?))
        .ok()?;
    conn.write_all(b"GET /config/ HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .ok()?;
    let mut header = [0u8; 8192];
    let mut n = 0;
    while n < header.len() {
        let count = wire::read(&conn, &mut header[n..], deadline, || true).ok()?;
        if count == 0 {
            return None;
        }
        n += count;
        if header[..n].windows(4).any(|h| h == b"\r\n\r\n") {
            return (header.starts_with(b"HTTP/1.1 200 ") && storage::socket(admin)? == id)
                .then_some(());
        }
    }
    None
}

fn child(binary: &Path, home: &Path) -> Command {
    let mut cmd = Command::new(binary);
    cmd.current_dir(home)
        .env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

fn caddy_command(binary: &Path, session: &Path, data: &Path, filename: &Path) -> Command {
    let mut cmd = child(binary, session);
    cmd.args(["run", "--config"])
        .arg(filename)
        .args(["--adapter", "caddyfile"])
        .env("XDG_DATA_HOME", data)
        .env("XDG_CONFIG_HOME", session.join("config"))
        .env("XDG_CACHE_HOME", session.join("cache"));
    cmd
}

fn wait(child: &mut Child, timeout: Duration) -> Option<()> {
    let until = Instant::now() + timeout;
    loop {
        if child.try_wait().ok()?.is_some() {
            return Some(());
        }
        if Instant::now() >= until {
            return None;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn settle(child: Option<&mut Child>) -> Option<()> {
    let Some(child) = child else {
        return Some(());
    };
    if wait(child, Duration::from_secs(3)).is_none() {
        if !exit_ready(child).ok()? {
            let _ = child.kill();
        }
        wait(child, Duration::from_secs(2))?;
    }
    Some(())
}

fn retire_authority(candidate: &Candidate, pool: &Pool, owned: Option<&Authority>) -> Option<()> {
    let value = graph::authority(candidate, pool)?;
    let state = &value["authority"];
    if state["present"] == false {
        return Some(());
    }
    let owned = owned?;
    if value["socket"] != owned.socket.to_str()?
        || state["sha256"] != owned.sha256
        || state["process_present"] != false
    {
        return None;
    }
    ownership::recover(candidate, &owned.socket, &owned.sha256).ok()?;
    (graph::authority(candidate, pool)?["authority"]["present"] == false).then_some(())
}

pub(super) struct Binaries {
    cli: RuntimeFile,
    runtime: RuntimeFile,
    caddy: RuntimeFile,
}
impl Binaries {
    pub fn pin(binding: &Binding, exe: &Path) -> Option<Self> {
        if !binding.valid() || binding.frontend.binary.as_os_str() != exe.as_os_str() {
            return None;
        }
        let (cli, cli_hash) = RuntimeFile::executable(exe, false)?;
        let (runtime, runtime_hash) = RuntimeFile::executable(&binding.runtime.binary, false)?;
        let (caddy, caddy_hash) = RuntimeFile::executable(&binding.caddy_binary, true)?;
        if cli_hash != binding.frontend.sha256
            || runtime_hash != binding.runtime_sha256
            || caddy_hash != binding.caddy_sha256
        {
            return None;
        }
        let pins = Self {
            cli,
            runtime,
            caddy,
        };
        pins.check(binding)?;
        Some(pins)
    }
    pub fn check(&self, binding: &Binding) -> Option<()> {
        self.cli.check(&binding.frontend.binary)?;
        self.runtime.check(&binding.runtime.binary)?;
        self.caddy.check(&binding.caddy_binary)
    }
}

pub(super) struct Frontend {
    candidate: Candidate,
    pool: Pool,
    storage: Directory,
    data: Directory,
    lock: Directory,
    session: Option<Directory>,
    challenge: Option<Challenge>,
    authority: Option<Child>,
    owned: Option<Authority>,
    caddy: Option<Child>,
    receipt: Option<Record>,
    closed: bool,
}
impl Frontend {
    pub fn start(
        store: &Store,
        binaries: &Binaries,
        signal: &AtomicUsize,
        stage: &mut &'static str,
        uncertain: &mut bool,
    ) -> Option<Self> {
        let binding = &store.config.binding;
        let candidate = graph::candidate(binding)?;
        drop(TcpListener::bind((Ipv4Addr::LOCALHOST, binding.https_port)).ok()?);
        let storage = Directory::hold(store.storage.path(), true)?;
        let data = storage.private_child("data")?;
        let lock = storage.claim_child("owner.lock")??;
        let mut frontend = Self {
            candidate,
            pool: binding.pool.clone(),
            storage,
            data,
            lock,
            session: None,
            challenge: None,
            authority: None,
            owned: None,
            caddy: None,
            receipt: None,
            closed: false,
        };
        if frontend.launch(store, binaries, signal, stage).is_none() {
            *uncertain = frontend.close().is_none();
            return None;
        }
        Some(frontend)
    }
    fn launch(
        &mut self,
        store: &Store,
        pins: &Binaries,
        signal: &AtomicUsize,
        stage: &mut &'static str,
    ) -> Option<()> {
        let binding = &store.config.binding;
        let home = &binding.runtime.home;
        *stage = "owner-challenge";
        self.challenge = Some(Challenge::start(&self.storage)?);
        *stage = "authority-observation";
        let before = graph::authority(&self.candidate, &self.pool)?;
        (before["authority"]["present"] == false).then_some(())?;
        let expected = PathBuf::from(before["socket"].as_str()?);
        self.session = Some(scratch("hk-https-")?);
        let session = self.session.as_ref()?;
        let admin = session.path().join("admin.sock");
        *stage = "authority-start";
        pins.check(binding)?;
        store.check()?;
        if interrupted_exit(signal).is_some() {
            return None;
        }
        self.authority = Some(
            child(&binding.runtime.binary, home)
                .arg("--candidate-root")
                .arg(home)
                .args(if self.pool.direct() {
                    &["direct-vmm", "https", "serve"][..]
                } else {
                    &["runtime", "serve-managed-hostnames"][..]
                })
                .args([
                    "--certificate-name-limit",
                    &binding.certificate_name_limit.to_string(),
                    "--caddy-admin-socket",
                ])
                .arg(&admin)
                .stdin(Stdio::piped())
                .spawn()
                .ok()?,
        );
        let authority = self.authority.as_ref()?;
        *stage = "authority-ready";
        let deadline = Instant::now() + Duration::from_secs(40);
        let starting = || Instant::now() < deadline && interrupted_exit(signal).is_none();
        self.owned = Some(loop {
            if !starting() || exit_ready(authority).ok()? {
                return None;
            }
            if let Some(identity) = Authority::read(&self.candidate, &self.pool, authority.id()) {
                break identity;
            }
            thread::sleep(Duration::from_millis(25));
        });
        let owned = self.owned.as_ref()?;
        *stage = "authority-identity";
        if owned.socket != expected {
            return None;
        }
        *stage = "permission-port";
        let permission = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .ok()?
            .local_addr()
            .ok()?
            .port();
        *stage = "caddy-configuration";
        let config = caddyfile(&admin, &owned.socket, binding.https_port, permission)?;
        let filename = session.path().join("Caddyfile");
        let file = Record::create(session, c"Caddyfile", config.as_bytes(), 8192)?;
        *stage = "caddy-start";
        pins.check(binding)?;
        session.check()?;
        store.check()?;
        file.unchanged()?;
        if !starting() || exit_ready(authority).ok()? {
            return None;
        }
        self.caddy = Some(
            caddy_command(
                &binding.caddy_binary,
                session.path(),
                self.data.path(),
                &filename,
            )
            .spawn()
            .ok()?,
        );
        *stage = "caddy-ready";
        let trust = loop {
            if !starting() {
                return None;
            }
            self.running_children()?;
            if admin_ready(&admin).is_some()
                && let Some((trust, _)) = active::trust(&self.data)
            {
                break trust;
            }
            thread::sleep(Duration::from_millis(25));
        };
        *stage = "owner-publication";
        pins.check(binding)?;
        file.unchanged()?;
        self.receipt = Some(active::publish(
            binding,
            &self.storage,
            &self.lock,
            self.challenge.as_ref()?,
            owned,
            self.caddy.as_ref()?.id(),
            trust,
        )?);
        *stage = "owner-verification";
        Active::read(binding, Instant::now() + Duration::from_secs(5))?;
        self.check()
    }
    fn running_children(&self) -> Option<()> {
        if exit_ready(self.authority.as_ref()?).ok()? || exit_ready(self.caddy.as_ref()?).ok()? {
            return None;
        }
        self.challenge.as_ref()?.check()
    }
    pub fn check(&self) -> Option<()> {
        self.running_children()?;
        self.lock.check()?;
        self.storage.check()?;
        self.session.as_ref()?.check()?;
        self.receipt.as_ref()?.unchanged()
    }
    pub fn close(&mut self) -> Option<()> {
        if self.closed {
            return None;
        }
        self.closed = true;
        let challenge = match &mut self.challenge {
            Some(challenge) => challenge.close(),
            None => crate::inputs::absent(&self.storage.path().join("owner.sock")).then_some(()),
        };
        if let Some(caddy) = &self.caddy {
            terminate(caddy);
        }
        if let Some(owned) = &self.owned {
            let _ = ownership::stop(&self.candidate, &owned.socket, &owned.sha256);
        }
        if let Some(child) = &mut self.authority {
            drop(child.stdin.take());
        }
        let caddy = settle(self.caddy.as_mut());
        let authority = settle(self.authority.as_mut());
        challenge?;
        caddy?;
        authority?;
        if self.authority.is_some() {
            retire_authority(&self.candidate, &self.pool, self.owned.as_ref())?;
        }
        if let Some(receipt) = &self.receipt {
            receipt.retire(&self.storage)?;
        }
        if let Some(session) = &self.session {
            session.check()?;
            fs::remove_dir_all(session.path()).ok()?;
        }
        self.storage.retire_child(&self.lock)
    }
}
impl Drop for Frontend {
    fn drop(&mut self) {
        if !self.closed {
            let _ = self.close();
        }
    }
}

#[cfg(test)]
mod tests;
