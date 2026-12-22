//! The stop capability is scoped to one admitted child. A request supplies
//! no process identifier, path, arguments, or configuration. The frontend
//! alone signals its own still-pinned child and answers after retirement.
use super::*;
use crate::saved::lease;
use std::{
    io::{self, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    process::Child,
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

impl Pin {
    fn capture(record: &Record) -> Option<Self> {
        record.unchanged()?;
        let pin = Self {
            path: record.path.clone(),
            dev: record.before.dev(),
            ino: record.before.ino(),
            sha256: format!("{:x}", Hex(Sha256::digest(&record.bytes))),
        };
        pin.matches(record).then_some(pin)
    }
}

impl Image {
    fn capture(path: &Path) -> Option<Self> {
        let path = path.canonicalize().ok()?;
        let file = open(&path, 0)?;
        let info = file.metadata().ok()?;
        if !info.is_file()
            || info.mode() & 0o022 != 0
            || Id::from(&info) != Id::from(&path.symlink_metadata().ok()?)
        {
            return None;
        }
        Some(Self {
            path: path.to_str()?.to_owned(),
            dev: info.dev().to_string(),
            ino: info.ino().to_string(),
        })
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn executable(pid: i32) -> Option<PathBuf> {
    let mut buf = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is writable for the advertised length. Only the
    // executable path is read. It grants no authority over the process.
    let size = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if size <= 0 || size as usize >= buf.len() {
        return None;
    }
    Some(PathBuf::from(
        std::str::from_utf8(&buf[..size as usize])
            .ok()?
            .trim_end_matches('\0'),
    ))
}
#[cfg(not(target_os = "macos"))]
pub(crate) fn executable(pid: i32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/exe")).ok()
}

impl Original {
    fn capture(child: &mut Child, binary: &Path, signal: &AtomicUsize) -> Option<Self> {
        let pid = i32::try_from(child.id()).ok()?;
        if pid <= 0 || child.try_wait().ok()?.is_some() {
            return None;
        }
        let observe = || {
            let boot = lease::boot(signal)?;
            let row = lease::inspect(
                "/bin/ps",
                &["-p", &pid.to_string(), "-o", "ppid=,uid=,state=,lstart="],
                signal,
            )?;
            let mut parts = row.split_ascii_whitespace();
            let parent = parts.next()?.parse::<u32>().ok()?;
            let uid = parts.next()?.parse::<u32>().ok()?;
            let state = parts.next()?;
            let birth = parts.collect::<Vec<_>>().join(" ");
            if parent != std::process::id() || state.starts_with(['Z', '?']) || !valid_birth(&birth)
            {
                return None;
            }
            // SAFETY: read-only observations of the exact live child.
            if unsafe {
                libc::getuid() != uid || libc::getpgid(pid) != pid || libc::getsid(pid) != pid
            } {
                return None;
            }
            let image = Image::capture(&executable(pid)?)?;
            let selected = Image::capture(binary)?;
            if image != selected {
                return None;
            }
            let original = Self {
                platform: if cfg!(target_os = "macos") {
                    "darwin"
                } else {
                    "linux"
                }
                .into(),
                boot,
                birth,
                state: "live".into(),
                pid: pid as u64,
                parent: parent.into(),
                group: pid as u64,
                session: pid.to_string(),
                uid: uid.into(),
                executable: image.path.clone(),
                image,
                selected,
            };
            original.valid().then_some(original)
        };
        let original = observe()?;
        (observe()? == original && child.try_wait().ok()?.is_none()).then_some(original)
    }
}

pub(crate) struct StopOwner {
    listener: TcpListener,
    run: String,
    token: String,
    original: Original,
    pending: Vec<Reader>,
    clients: Vec<TcpStream>,
}
struct Reader {
    socket: TcpStream,
    bytes: Vec<u8>,
    end: Instant,
}
impl Reader {
    /// Keep partial requests independent. No slow or unauthenticated peer
    /// can pin the foreground thread while it supervises the graph.
    fn poll(&mut self) -> Option<bool> {
        if self.end <= Instant::now() {
            return None;
        }
        let mut bytes = [0; 513];
        match self.socket.read(&mut bytes) {
            Ok(0) => None,
            Ok(n) if n + self.bytes.len() <= 512 && bytes[..n].is_ascii() => {
                self.bytes.extend_from_slice(&bytes[..n]);
                Some(self.bytes.ends_with(b"\n"))
            }
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                Some(false)
            }
            _ => None,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    kind: String,
    run: String,
    token: String,
}
fn authorized(bytes: &[u8], run: &str, token: &str) -> bool {
    let Ok(request) = serde_json::from_slice::<Request>(bytes) else {
        return false;
    };
    if request.kind != "native-authored-stop" || request.run != run || !hex(&request.token, 64) {
        return false;
    }
    // Compare all bytes of a fixed-size random capability. Avoid string
    // equality, whose mismatch can stop at a chosen prefix.
    if token.len() != 64 {
        return false;
    }
    let difference = request
        .token
        .bytes()
        .zip(token.bytes())
        .fold(0u8, |a, (x, y)| a | (x ^ y));
    std::hint::black_box(difference) == 0
}

impl StopOwner {
    pub(crate) fn capture(
        child: &mut Child,
        binary: &Path,
        run: &str,
        signal: &AtomicUsize,
    ) -> Option<Self> {
        let original = Original::capture(child, binary, signal)?;
        if !hex(run, 32) {
            return None;
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
        listener.set_nonblocking(true).ok()?;
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).ok()?;
        Some(Self {
            listener,
            run: run.into(),
            token: format!("{:x}", Hex(bytes)),
            original,
            pending: Vec::new(),
            clients: Vec::new(),
        })
    }

    pub(in crate::saved) fn record(
        &self,
        scope: &Scope,
        ready: &Record,
        start: &Record,
        source: &Record,
    ) -> Option<Vec<u8>> {
        let control = Control {
            version: 2,
            kind: "native-authored-live-stop".into(),
            mode: "no-host".into(),
            scope: serde_json::to_string(scope).ok()?,
            run: self.run.clone(),
            ready: Pin::capture(ready)?,
            start: Pin::capture(start)?,
            source: Pin::capture(source)?,
            port: self.listener.local_addr().ok()?.port(),
            token: self.token.clone(),
            original: Some(self.original.clone()),
        };
        serde_json::to_vec(&control).ok()
    }

    pub(crate) fn requested(&mut self) -> Option<bool> {
        for _ in 0..32 {
            let socket = match self.listener.accept() {
                Ok((socket, addr)) if addr.ip().is_loopback() => socket,
                Ok(_) => continue,
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    break;
                }
                Err(_) => return None,
            };
            if self.pending.len() + self.clients.len() < 32 && socket.set_nonblocking(true).is_ok()
            {
                self.pending.push(Reader {
                    socket,
                    bytes: Vec::new(),
                    end: Instant::now() + Duration::from_secs(10),
                });
            }
        }
        let mut i = 0;
        while i < self.pending.len() {
            match self.pending[i].poll() {
                Some(false) => i += 1,
                done => {
                    let reader = self.pending.swap_remove(i);
                    if done == Some(true) && authorized(&reader.bytes, &self.run, &self.token) {
                        self.clients.push(reader.socket);
                    }
                }
            }
        }
        Some(!self.clients.is_empty())
    }
    pub(crate) fn finish(mut self, removed: bool) {
        self.reply(removed);
    }
    pub(crate) fn reply(&mut self, removed: bool) {
        let reply = format!(
            "{{\"version\":1,\"kind\":\"native-authored-stop-result\",\"run\":\"{}\",\"removed\":{removed}}}\n",
            self.run
        );
        for mut socket in self.clients.drain(..) {
            // A failed acknowledgement is unconfirmed to that client. The
            // decision is final and cannot trigger a second stop.
            let _ = socket.write_all(reply.as_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::process::CommandExt,
        process::{Command, Stdio},
        thread,
    };

    #[test]
    fn stop_requires_the_capability_and_multiple_waiters_receive_one_result() {
        let binary = Path::new("/bin/sleep");
        let mut cmd = Command::new(binary);
        cmd.env_clear()
            .arg("15")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: setsid is async signal safe and requires no inherited state.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        let mut child = cmd.spawn().unwrap();
        let run = "c".repeat(32);
        let captured = StopOwner::capture(&mut child, binary, &run, &AtomicUsize::new(0));
        let _ = child.kill();
        child.wait().unwrap();
        let mut owner = captured.unwrap();
        let address = owner.listener.local_addr().unwrap();
        let request = |token: &str| {
            format!(
                "{{\"kind\":\"native-authored-stop\",\"run\":\"{run}\",\"token\":\"{token}\"}}\n"
            )
        };
        let mut pending = TcpStream::connect(address).unwrap();
        pending.write_all(b"{").unwrap();
        let mut invalid = TcpStream::connect(address).unwrap();
        invalid
            .write_all(request(&"0".repeat(64)).as_bytes())
            .unwrap();
        assert_eq!(owner.requested(), Some(false));
        let mut clients = Vec::new();
        for _ in 0..2 {
            let mut socket = TcpStream::connect(address).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            socket.write_all(request(&owner.token).as_bytes()).unwrap();
            socket.shutdown(std::net::Shutdown::Write).unwrap();
            clients.push(socket);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while owner.clients.len() != 2 && Instant::now() < deadline {
            owner.requested().unwrap();
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(owner.clients.len(), 2);
        owner.finish(false);
        for mut socket in clients {
            let mut bytes = Vec::new();
            socket.read_to_end(&mut bytes).unwrap();
            let result: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(result["run"], run);
            assert_eq!(result["removed"], false);
        }
    }
}
