//! A graph receipt identifies a run, but cannot authorize stopping it. Only
//! its live owner accepts a stop. Bind its private rendezvous to all three
//! pinned inputs and keep every descriptor open through the acknowledgment.
mod frontend;
mod owner;
pub use frontend::Frontend;
pub(crate) use owner::StopOwner;
pub(crate) use owner::executable as process_image;
#[cfg(test)]
mod tests;

use super::*;
use serde::Serialize;

const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

pub(super) fn hex(s: &str, size: usize) -> bool {
    s.len() == size
        && s.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

#[derive(Deserialize, Serialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
struct Pin {
    path: PathBuf,
    dev: u64,
    ino: u64,
    sha256: String,
}

impl Pin {
    fn matches(&self, record: &Record) -> bool {
        self.path.as_os_str() == record.path.as_os_str()
            && self.dev <= MAX_SAFE_INTEGER
            && (1..=MAX_SAFE_INTEGER).contains(&self.ino)
            && self.dev == record.before.dev()
            && self.ino == record.before.ino()
            && self.sha256 == format!("{:x}", Hex(Sha256::digest(&record.bytes)))
    }
}

// Version two includes a process identity for the recovery owner. Validate
// the complete wire value, but never address a pid or group using saved data.
#[derive(Deserialize, Serialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
struct Image {
    path: String,
    dev: String,
    ino: String,
}

impl Image {
    fn valid(&self) -> bool {
        let decimal = |s: &str| {
            (1..=32).contains(&s.len())
                && (s == "0" || !s.starts_with('0'))
                && s.bytes().all(|c| c.is_ascii_digit())
        };
        Path::new(&self.path).is_absolute()
            && self.path.encode_utf16().count() <= 4096
            && !self.path.contains(['\r', '\n', '\0'])
            && decimal(&self.dev)
            && decimal(&self.ino)
            && self.ino != "0"
    }
}

#[derive(Deserialize, Serialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
struct Original {
    platform: String,
    boot: String,
    birth: String,
    state: String,
    pid: u64,
    parent: u64,
    group: u64,
    session: String,
    uid: u64,
    executable: String,
    image: Image,
    selected: Image,
}

impl Original {
    fn valid(&self) -> bool {
        let mut uuid = self.boot.split('-');
        (self.platform == "darwin"
            || (cfg!(all(test, target_os = "linux")) && self.platform == "linux"))
            && [8, 4, 4, 4, 12]
                .into_iter()
                .all(|n| uuid.next().is_some_and(|part| hex(part, n)))
            && uuid.next().is_none()
            && self.boot.bytes().any(|c| c != b'0' && c != b'-')
            && valid_birth(&self.birth)
            && self.state == "live"
            && (1..=MAX_SAFE_INTEGER).contains(&self.pid)
            && (1..=MAX_SAFE_INTEGER).contains(&self.parent)
            && self.group == self.pid
            && self.session == self.pid.to_string()
            && self.uid <= MAX_SAFE_INTEGER
            && self.image.valid()
            && self.selected.valid()
            && self.image.path == self.executable
    }
}

pub(super) fn valid_birth(s: &str) -> bool {
    if s.len() > 32 {
        return false;
    }
    let mut fields = s.split(' ');
    let (Some(day), Some(month), Some(date), Some(time), Some(year), None) = (
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
    ) else {
        return false;
    };
    let digits = |s: &str| s.bytes().all(|c| c.is_ascii_digit());
    matches!(day, "Mon" | "Tue" | "Wed" | "Thu" | "Fri" | "Sat" | "Sun")
        && matches!(
            month,
            "Jan"
                | "Feb"
                | "Mar"
                | "Apr"
                | "May"
                | "Jun"
                | "Jul"
                | "Aug"
                | "Sep"
                | "Oct"
                | "Nov"
                | "Dec"
        )
        && (1..=2).contains(&date.len())
        && digits(date)
        && time.len() == 8
        && time.split(':').all(|f| f.len() == 2 && digits(f))
        && year.len() == 4
        && digits(year)
}

#[derive(Deserialize, Serialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
struct Control {
    version: u8,
    kind: String,
    mode: String,
    scope: String,
    run: String,
    ready: Pin,
    start: Pin,
    source: Pin,
    port: u16,
    token: String,
    original: Option<Original>,
}

pub struct Endpoint {
    pub frontend: Frontend,
    port: u16,
    request: Vec<u8>,
    retired: [PathBuf; 4],
}

impl Endpoint {
    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn request(&self) -> &[u8] {
        &self.request
    }
}

impl Selection {
    /// The validated Ready record supplies the namespace and run. Derive
    /// paths from those records alone. No filename in the control file is
    /// ever opened and hook owners remain with the hook lifecycle.
    pub fn live_stop(&mut self) -> Option<Endpoint> {
        let run = self.run.as_deref()?;
        if !hex(run, 32) || self.receipt.is_none() {
            return None;
        }
        let ready_path = self.prefix.with_extension("json");
        let start_path = self.prefix.with_extension("start.json");
        let live_path = self.prefix.with_extension("live-stop.json");
        let dir = self.prefix.parent()?;
        let source_path = dir.join(format!("{run}.source.json"));
        let ready = self.records.iter().find(|r| r.path == ready_path)?;
        let start = self.records.iter().find(|r| r.path == start_path)?;
        let live = Record::read(&live_path, RECORD_LIMIT)?;
        let source = Record::read(&source_path, 1024 * 1024)?;
        let endpoint = bind(run, ready, start, &source, &live)?;
        self.missing.extend([
            self.prefix.with_extension("hooks.json"),
            self.prefix.with_extension("live-stop.json.settled"),
            dir.join(format!("{run}.hook-stop.json")),
            dir.join(format!("{run}.takeover.json")),
        ]);
        self.records.extend([source, live]);
        self.check()?;
        Some(endpoint)
    }

    /// The owner removes its own records. Success needs both its affirmative
    /// reply and the absence of the exact selected paths in the same store.
    pub fn removed(&self, endpoint: &Endpoint) -> Option<()> {
        for dir in &self.dirs {
            dir.check()?;
        }
        for record in &self.records {
            if !endpoint.retired.contains(&record.path) {
                record.check()?;
            }
        }
        for path in self.missing.iter().chain(&endpoint.retired) {
            absent(path).then_some(())?;
        }
        for dir in &self.dirs {
            dir.check()?;
        }
        Some(())
    }
}

fn bind(
    run: &str,
    ready: &Record,
    start: &Record,
    source: &Record,
    live: &Record,
) -> Option<Endpoint> {
    #[derive(Deserialize)]
    struct Envelope {
        scope: Scope,
    }
    let scope = serde_json::from_slice::<Envelope>(&ready.bytes).ok()?.scope;
    let record = serde_json::from_slice::<Control>(&live.bytes).ok()?;
    // Only the current no-host format is handled here. Older records and
    // dead-owner recovery keep the full process census and takeover logic.
    if record.version != 2
        || !record.original.as_ref()?.valid()
        || record.kind != "native-authored-live-stop"
        || record.mode != "no-host"
        || record.scope != serde_json::to_string(&scope).ok()?
        || record.run != run
        || record.port == 0
        || !hex(&record.token, 64)
        || !record.ready.matches(ready)
        || !record.start.matches(start)
        || !record.source.matches(source)
    {
        return None;
    }
    #[derive(Serialize)]
    struct Request<'a> {
        kind: &'static str,
        run: &'a str,
        token: &'a str,
    }
    let mut request = serde_json::to_vec(&Request {
        kind: "native-authored-stop",
        run,
        token: &record.token,
    })
    .ok()?;
    request.push(b'\n');
    Some(Endpoint {
        frontend: Frontend::from(record.original?),
        port: record.port,
        request,
        retired: [
            ready.path.clone(),
            start.path.clone(),
            source.path.clone(),
            live.path.clone(),
        ],
    })
}
