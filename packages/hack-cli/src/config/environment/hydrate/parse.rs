//! Decode every entry before changing the worktree. Diagnostics contain
//! only fixed text and an optional line number. Never echo a parser error.
use super::{input, layers, settings};
use serde::{
    Deserializer,
    de::{MapAccess, Visitor},
};
use serde_json::Value;
use std::{
    collections::HashSet,
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, IsTerminal},
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};

const LIMIT: usize = 1024 * 1024;
const READ: &str =
    "Could not read the hydration input. The path is not shown because it may contain a value.";
const KEY: &str = "keys must match ^[A-Z_][A-Z0-9_]*$.";
const DUPLICATE: &str = "the key repeats an earlier entry.";
const EMPTY: &str = "the value is empty.";
const JSON: &str = "Hydration input is not valid JSON.";
const ESCAPE: &str = r#"unsupported escape in a double-quoted value (use \n, \r, \t, \" or \\)."#;

pub(super) type Entries = Vec<(String, String)>;

pub(super) fn refusal(reason: &str) -> String {
    format!("{reason} Input is not shown because it may contain values. Nothing was written.")
}

pub(super) enum Source<'a> {
    Stdin,
    Regular(&'a str),
    Pipe { path: &'a str, dev: u64, ino: u64 },
}

impl<'a> Source<'a> {
    /// Only inspect the source until the layer owner has accepted the request.
    /// Opening a named pipe can wake a producer even before a byte is read.
    pub(super) fn select(path: Option<&'a str>) -> Option<Self> {
        let Some(path) = path else {
            return Some(Self::Stdin);
        };
        match fs::metadata(path) {
            Ok(meta) if meta.file_type().is_fifo() => {
                #[cfg(target_os = "macos")]
                let (dev, ino) = pipe_identity(path, &meta)?;
                #[cfg(not(target_os = "macos"))]
                let (dev, ino) = (meta.dev(), meta.ino());
                Some(Self::Pipe { path, dev, ino })
            }
            Ok(meta) if !meta.is_file() && !meta.is_dir() => None,
            _ => Some(Self::Regular(path)),
        }
    }
}

// On macOS stat of a /dev/fd entry describes the descriptor filesystem.
// Match the actual object behind the descriptor, including for /dev/stdin.
// This only inspects metadata, without opening the pipe or waking a writer.
#[cfg(target_os = "macos")]
fn pipe_identity(path: &str, meta: &fs::Metadata) -> Option<(u64, u64)> {
    let name = fs::canonicalize(path).ok()?;
    if name.parent() != Some(std::path::Path::new("/dev/fd")) {
        return Some((meta.dev(), meta.ino()));
    }
    let fd = name.file_name()?.to_str()?.parse::<libc::c_int>().ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: fstat initializes the entire result on success and rejects
    // invalid descriptors without touching the caller's descriptor table.
    let stat = unsafe {
        if libc::fstat(fd, stat.as_mut_ptr()) != 0 {
            return None;
        }
        stat.assume_init()
    };
    (stat.st_mode & libc::S_IFMT == libc::S_IFIFO).then_some((stat.st_dev as u64, stat.st_ino))
}

/// A blocking open waits for the first writer. A nonblocking open can see
/// an empty pipe before the producer has arrived. Only the caller reads or
/// writes anything. On cancellation the CLI can exit even during open.
fn open_pipe(path: &str, signal: &AtomicUsize) -> Option<File> {
    if signal.load(Ordering::Relaxed) != 0 {
        return None;
    }
    let path = path.to_owned();
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("hydrate-open".into())
        .spawn(move || {
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOCTTY)
                .open(path);
            let _ = tx.send(file);
        })
        .ok()?;
    while signal.load(Ordering::Relaxed) == 0 {
        match rx.recv_timeout(Duration::from_millis(40)) {
            Ok(file) => return file.ok(),
            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
        }
    }
    None
}

pub(super) fn read(
    source: &Source<'_>,
    json: bool,
    signal: &AtomicUsize,
) -> Result<Entries, String> {
    let bytes = match source {
        Source::Regular(path) => {
            let file = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY).open(path).map_err(|_| refusal(READ))?;
            if !file.metadata().is_ok_and(|meta| meta.is_file()) {
                return Err(refusal(READ));
            }
            input::bytes(&file, LIMIT, None, signal)
        }
        Source::Pipe { path, dev, ino } => {
            let file = open_pipe(path, signal).ok_or_else(|| refusal(READ))?;
            if !file.metadata().is_ok_and(|meta| meta.file_type().is_fifo() && (meta.dev(), meta.ino()) == (*dev, *ino)) {
                return Err(refusal(READ));
            }
            input::bytes(&file, LIMIT, None, signal)
        }
        Source::Stdin if io::stdin().is_terminal() => return Err(refusal("hack env hydrate reads entries from piped stdin or --file, but stdin is an interactive terminal. Pipe the entries in or pass --file.")),
        Source::Stdin => input::bytes(&io::stdin().lock(), LIMIT, None, signal),
    }.map_err(|err| refusal(match err {
        input::Error::TooLarge => "Hydration input exceeds the 1048576-byte limit.",
        _ => READ,
    }))?;
    let text =
        std::str::from_utf8(&bytes).map_err(|_| refusal("Hydration input is not valid UTF-8."))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if text.contains('\0') {
        return Err(refusal(
            "Hydration input contains a NUL byte, which env values cannot carry.",
        ));
    }
    let entries = if json {
        object(text).map_err(refusal)?
    } else {
        lines(text)?
    };
    if entries.is_empty() {
        return Err(refusal("Hydration input contains no entries."));
    }
    Ok(entries)
}

fn lines(text: &str) -> Result<Entries, String> {
    let mut seen = HashSet::new();
    let mut entries = vec![];
    for (n, line) in text.split('\n').enumerate() {
        let fail = |why: &str| refusal(&format!("Hydration input line {}: {why}", n + 1));
        let line = settings::trim(line);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line
            .strip_prefix("export ")
            .map(settings::trim)
            .unwrap_or(line);
        let Some((key, raw)) = line.split_once('=').filter(|(key, _)| !key.is_empty()) else {
            return Err(fail("expected KEY=value."));
        };
        let key = settings::trim(key);
        if !layers::variable(key) {
            return Err(fail(KEY));
        }
        if !seen.insert(key) {
            return Err(fail(DUPLICATE));
        }
        let value = decode(settings::trim(raw)).map_err(fail)?;
        if value.is_empty() {
            return Err(fail(EMPTY));
        }
        entries.push((key.to_owned(), value));
    }
    Ok(entries)
}

fn decode(text: &str) -> Result<String, &'static str> {
    let mut chars = text.chars();
    let Some(quote @ ('\'' | '"')) = chars.next() else {
        return Ok(text.to_owned());
    };
    let mut value = String::new();
    while let Some(ch) = chars.next() {
        if ch == quote {
            let rest = settings::trim(chars.as_str());
            if !rest.is_empty() && !rest.starts_with('#') {
                return Err("unexpected text after the closing quote.");
            }
            return Ok(value);
        }
        if ch == '\\' && quote == '"' {
            value.push(match chars.next() {
                Some('n') => '\n',
                Some('r') => '\r',
                Some('t') => '\t',
                Some(c @ ('"' | '\\')) => c,
                _ => return Err(ESCAPE),
            })
        } else {
            value.push(ch)
        }
    }
    Err("the quoted value does not close on this line.")
}

// A map would lose duplicate keys, including escaped spellings. Keep
// insertion order and finish syntax validation before reporting duplicates.
struct Pairs;
impl<'de> Visitor<'de> for Pairs {
    type Value = Vec<(String, Value)>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON object")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut pairs = vec![];
        while let Some(pair) = map.next_entry()? {
            pairs.push(pair)
        }
        Ok(pairs)
    }
}

fn object(text: &str) -> Result<Entries, &'static str> {
    if !text.trim_start().starts_with('{') {
        serde_json::from_str::<Value>(text).map_err(|_| JSON)?;
        return Err("JSON hydration input must be one object mapping keys to values.");
    }
    let mut decoder = serde_json::Deserializer::from_str(text);
    let pairs = decoder.deserialize_map(Pairs).map_err(|_| JSON)?;
    decoder.end().map_err(|_| JSON)?;
    let mut seen = HashSet::new();
    if pairs.iter().any(|(key, _)| !seen.insert(key)) {
        return Err(DUPLICATE);
    }
    pairs
        .into_iter()
        .map(|(key, v)| {
            if !layers::variable(&key) {
                return Err(KEY);
            }
            let Value::String(value) = v else {
                return Err("JSON hydration values must be strings.");
            };
            if value.is_empty() {
                return Err(EMPTY);
            }
            Ok((key, value))
        })
        .collect()
}

#[test]
fn changed_pipe_identity_refuses_before_a_single_byte_is_read() {
    use std::{
        io::{Read, Write},
        os::fd::AsRawFd,
    };

    let (mut rx, mut tx) = io::pipe().unwrap();
    tx.write_all(b"NAME=sample\n").unwrap();
    drop(tx);
    let path = format!("/dev/fd/{}", rx.as_raw_fd());
    let mut source = Source::select(Some(&path)).unwrap();
    let Source::Pipe { ino, .. } = &mut source else {
        panic!("expected a pipe")
    };
    // Model the name referring to a different inode after selection.
    *ino = ino.wrapping_add(1);
    let signal = AtomicUsize::new(0);
    assert_eq!(read(&source, false, &signal).unwrap_err(), refusal(READ));
    let mut kept = String::new();
    rx.read_to_string(&mut kept).unwrap();
    assert_eq!(kept, "NAME=sample\n");
}
