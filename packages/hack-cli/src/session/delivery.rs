//! One invocation stages one private socket. The pane's shell receives an
//! executable and a socket path. The sender releases the environment only
//! after tmux accepts the command. Listen for at most the old input TTL.
use crate::{launcher, process, saved::Directory};
use std::{
    collections::BTreeMap,
    env,
    ffi::OsString,
    fs::{self, DirBuilder, File, Metadata},
    io::{self, Read, Write},
    net::Shutdown,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{
            fs::{DirBuilderExt, FileTypeExt, MetadataExt},
            net::{UnixListener, UnixStream},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

pub(crate) const SERVE: &str = "--internal-mux-serve";
pub(crate) const RECEIVE: &str = "--internal-mux-environment";
const ENTRY: &str = "deliver.sock";
const PREFIX: &str = "hack-mux-env-";
const LIMIT: u64 = 1024 * 1024;
const TTL: Duration = Duration::from_secs(600);
const IO: Duration = Duration::from_secs(10);
type Values = BTreeMap<String, String>;

fn invalid() -> io::Error {
    io::Error::other("Private workspace input unavailable.")
}

fn key(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .enumerate()
            .all(|(i, b)| b == b'_' || b.is_ascii_alphabetic() || i != 0 && b.is_ascii_digit())
}
fn valid(map: &Values) -> bool {
    map.iter().all(|(k, v)| key(k) && !v.contains('\0'))
}

fn named(root: &Path) -> bool {
    root.is_absolute()
        && root
            .file_name()
            .and_then(|v| v.to_str())
            .is_some_and(|s| s.starts_with(PREFIX))
}

fn timeouts(stream: &UnixStream) -> io::Result<()> {
    // Darwin can inherit O_NONBLOCK from the listener. Timeouts only
    // bound blocking I/O, including a full socket buffer on a slow pane.
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(IO))?;
    stream.set_write_timeout(Some(IO))
}

fn read_frame(mut stream: &UnixStream) -> io::Result<Zeroizing<Vec<u8>>> {
    let mut data = Zeroizing::new(Vec::new());
    let mut header = [0; 4];
    stream.read_exact(&mut header)?;
    let len = u32::from_be_bytes(header) as u64;
    if len == 0 || len > LIMIT {
        return Err(invalid());
    }
    data.resize(len as usize, 0);
    stream.read_exact(&mut data)?;
    if stream.read(&mut [0])? != 0 {
        return Err(invalid());
    }
    Ok(data)
}

fn write_frame(mut stream: &UnixStream, bytes: &[u8]) -> io::Result<()> {
    stream.write_all(&(bytes.len() as u32).to_be_bytes())?;
    stream.write_all(bytes)?;
    stream.shutdown(Shutdown::Write)
}

pub(super) fn send(
    values: &Values,
    command: &str,
    submit: impl FnOnce(&str) -> io::Result<bool>,
) -> io::Result<bool> {
    if values.is_empty() {
        return submit(command);
    }
    if !valid(values) {
        return Err(invalid());
    }
    let bytes = Zeroizing::new(serde_json::to_vec(values)?);
    if bytes.len() as u64 > LIMIT {
        return Err(invalid());
    }
    let exe = env::current_exe()?.canonicalize()?;
    let root = env::temp_dir()
        .canonicalize()?
        .join(format!("{PREFIX}{}", process::uuid()?));
    let address = root.join(ENTRY);
    let text = format!(
        "{} {RECEIVE} {} -- {command}",
        launcher::quote(exe.to_str().ok_or_else(invalid)?),
        launcher::quote(address.to_str().ok_or_else(invalid)?)
    );
    let (mut parent, child) = UnixStream::pair()?;
    timeouts(&parent)?;
    DirBuilder::new().mode(0o700).create(&root)?;
    let mut cmd = Command::new(&exe);
    cmd.env_clear()
        .arg(SERVE)
        .current_dir(&root)
        .stdin(Stdio::from(OwnedFd::from(child)))
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    process::session(&mut cmd);
    let worker = cmd.spawn();
    drop(cmd);
    let mut worker = worker.inspect_err(|_| {
        let _ = fs::remove_dir(&root);
    })?;
    let result = (|| {
        if parent.read(&mut [0])? != 1 {
            return Err(invalid());
        }
        if !submit(&text)? {
            return Ok(false);
        }
        write_frame(&parent, &bytes)?;
        if parent.read(&mut [0])? != 1 {
            return Err(invalid());
        }
        Ok(true)
    })();
    drop(parent);
    if !matches!(result, Ok(true)) {
        // On rejection EOF on the private channel releases the listener.
        let deadline = Instant::now() + Duration::from_secs(1);
        while matches!(worker.try_wait(), Ok(None)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    result
}

fn socket(path: &Path) -> Option<Metadata> {
    let m = path.symlink_metadata().ok()?;
    (m.file_type().is_socket() && m.uid() == unsafe { libc::getuid() } && m.nlink() == 1)
        .then_some(m)
}

struct Endpoint {
    root: PathBuf,
    dir: Directory,
    original: Metadata,
}
impl Endpoint {
    fn remove(&self) -> Option<()> {
        self.dir.check()?;
        if !self.dir.names(c"deliver.sock", &self.original) {
            return None;
        }
        self.dir.unlink(c"deliver.sock");
        self.dir.check()?;
        fs::remove_dir(&self.root).ok()
    }
}
impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = self.remove();
    }
}

pub(crate) fn serve() -> Option<()> {
    let root = env::current_dir().ok()?;
    named(&root).then_some(())?;
    let dir = Directory::hold(&root, true)?;
    use std::os::fd::AsFd;
    let mut control = UnixStream::from(io::stdin().as_fd().try_clone_to_owned().ok()?);
    process::unix::own_peer(&control).then_some(())?;
    control.set_read_timeout(Some(TTL)).ok()?;
    let listener = UnixListener::bind(ENTRY).ok()?;
    let endpoint = Endpoint {
        root,
        dir,
        original: socket(Path::new(ENTRY))?,
    };
    let start = Instant::now();
    control.write_all(&[1]).ok()?;
    let bytes = read_frame(&control).ok()?;
    control.write_all(&[1]).ok()?;
    drop(control);
    listener.set_nonblocking(true).ok()?;
    let mut event = libc::pollfd {
        fd: listener.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let timeout = TTL.checked_sub(start.elapsed())?.as_millis() as i32;
    if unsafe { libc::poll(&mut event, 1, timeout) } != 1 || start.elapsed() >= TTL {
        return None;
    }
    let (client, _) = listener.accept().ok()?;
    drop(listener);
    process::unix::own_peer(&client).then_some(())?;
    endpoint.remove()?;
    timeouts(&client).ok()?;
    write_frame(&client, &bytes).ok()
}

// Only the single-threaded pane entrypoint changes directory. Both ends
// use relative socket names for deeply nested and macOS temporary paths.
fn receive(path: &Path) -> Option<Values> {
    let root = path.parent()?;
    (named(root) && path.file_name()? == ENTRY).then_some(())?;
    let dir = Directory::hold(root, true)?;
    let original = socket(path)?;
    let cwd = File::open(".").ok()?;
    env::set_current_dir(root).ok()?;
    let stream = fs::metadata(".")
        .ok()
        .filter(|here| dir.same_location(here) && dir.names(c"deliver.sock", &original))
        .and_then(|_| connect(Path::new(ENTRY)));
    if unsafe { libc::fchdir(cwd.as_raw_fd()) } != 0 {
        return None;
    }
    delivered(&stream?)
}

fn connect(path: &Path) -> Option<UnixStream> {
    use socket2::{Domain, SockAddr, Socket, Type};

    // A fast sender can close immediately after connect. Darwin then
    // rejects SO_RCVTIMEO even when the complete frame is still queued.
    let socket = Socket::new(Domain::UNIX, Type::STREAM, None).ok()?;
    socket.set_read_timeout(Some(IO)).ok()?;
    socket.set_write_timeout(Some(IO)).ok()?;
    socket
        .connect_timeout(&SockAddr::unix(path).ok()?, IO)
        .ok()?;
    Some(socket.into())
}

fn delivered(stream: &UnixStream) -> Option<Values> {
    process::unix::own_peer(stream).then_some(())?;
    let bytes = read_frame(stream).ok()?;
    let values = serde_json::from_slice(&bytes).ok()?;
    valid(&values).then_some(values)
}

// An already queued command can refer to a TypeScript-created input. Claim
// it once in the same directory, then remove it before starting the child.
// New commands never create this representation.
fn queued(path: &Path) -> Option<Values> {
    use crate::saved::Record;
    use std::ffi::CString;
    let root = path.parent()?;
    (named(root) && path.file_name()? == "env.json").then_some(())?;
    let dir = Directory::hold(root, true)?;
    let original = Record::read(path, LIMIT as usize)?;
    let expired = original
        .observed()
        .modified()
        .ok()?
        .elapsed()
        .unwrap_or_default()
        >= TTL;
    let values = if expired {
        None
    } else {
        let map = serde_json::from_slice(original.contents()).ok()?;
        valid(&map).then_some(())?;
        Some(map)
    };
    let private = format!(".{}.consuming", process::uuid().ok()?);
    let target = CString::new(private.as_str()).ok()?;
    original.unchanged()?;
    dir.move_exclusive(c"env.json", &dir, &target).ok()?;
    let current = root.join(private);
    if !dir.names(&target, original.observed())
        || !Record::read(&current, LIMIT as usize).is_some_and(|record| {
            record.contents() == original.contents()
                && record.observed().modified().ok() == original.observed().modified().ok()
                && record.unchanged().is_some()
        })
    {
        let _ = dir.move_exclusive(&target, &dir, c"env.json");
        return None;
    }
    dir.unlink(&target);
    dir.check()?;
    fs::remove_dir(root).ok()?;
    values
}

pub(crate) fn run(args: &[OsString]) -> Option<ExitCode> {
    let [path, separator, remaining @ ..] = args else {
        return Some(ExitCode::from(2));
    };
    let mut words = remaining;
    if separator != "--" {
        return Some(ExitCode::from(2));
    }
    let path = Path::new(path);
    let mut values = if path.file_name()? == "env.json" {
        queued(path)?
    } else {
        receive(path)?
    };
    while let Some((name, value)) = words.first()?.to_str()?.split_once('=') {
        if !key(name) {
            break;
        }
        values.insert(name.into(), value.into());
        words = &words[1..];
    }
    let mut cmd = Command::new(words.first()?);
    cmd.args(&words[1..]).envs(values);
    for k in process::KEY_MATERIAL {
        cmd.env_remove(k);
    }
    let error = cmd.exec();
    Some(ExitCode::from(if error.kind() == io::ErrorKind::NotFound {
        127
    } else {
        126
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_sender_leaves_one_complete_frame_for_the_pane() {
        // Keep the path below the system socket limit even for a long TMPDIR.
        let root = Path::new("/tmp").join(process::uuid().unwrap());
        DirBuilder::new().mode(0o700).create(&root).unwrap();
        let path = root.join(ENTRY);
        let listener = UnixListener::bind(&path).unwrap();
        let reader = connect(&path).unwrap();
        let writer = listener.accept().unwrap().0;
        drop(listener);
        fs::remove_file(path).unwrap();
        fs::remove_dir(root).unwrap();
        assert_eq!(reader.read_timeout().unwrap(), Some(IO));
        assert_eq!(reader.write_timeout().unwrap(), Some(IO));
        write_frame(&writer, br#"{"ITEM":"marker"}"#).unwrap();
        drop(writer);
        assert_eq!(
            delivered(&reader).unwrap().get("ITEM").map(String::as_str),
            Some("marker")
        );
        assert!(delivered(&reader).is_none());
    }

    #[test]
    fn closed_sender_cannot_deliver_a_short_or_trailing_frame() {
        for frame in [b"\0\0\0\x03{}".as_slice(), b"\0\0\0\x02{}!"] {
            let (reader, mut writer) = UnixStream::pair().unwrap();
            timeouts(&reader).unwrap();
            writer.write_all(frame).unwrap();
            drop(writer);
            assert!(delivered(&reader).is_none());
        }
    }

    #[test]
    fn slow_reader_receives_one_complete_frame_after_a_nonblocking_accept() {
        let (writer, reader) = UnixStream::pair().unwrap();
        writer.set_nonblocking(true).unwrap();
        let size: libc::c_int = 8192;
        // SAFETY: the open stream owns the descriptor and size is a live int.
        let result = unsafe {
            libc::setsockopt(
                writer.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_SNDBUF,
                std::ptr::from_ref(&size).cast(),
                std::mem::size_of_val(&size) as libc::socklen_t,
            )
        };
        assert_eq!(result, 0);
        timeouts(&writer).unwrap();
        timeouts(&reader).unwrap();
        let send = std::thread::spawn(move || write_frame(&writer, &vec![b'x'; LIMIT as usize]));
        std::thread::sleep(Duration::from_millis(25));
        let frame = read_frame(&reader).unwrap();
        send.join().unwrap().unwrap();
        assert_eq!(frame.len() as u64, LIMIT);
        assert!(frame.iter().all(|c| *c == b'x'));
    }
}
