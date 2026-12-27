//! PATH and user MCP inventory. A project cannot supply config or an
//! executable to this audit. Cache by resolved file and effective PATH.
mod mcp;
use super::*;
use crate::{cli::VERSION, host::Program, process::Task};
use semver::Version;
use std::{
    collections::{HashMap, HashSet},
    env,
    os::unix::fs::MetadataExt,
    path::PathBuf,
    process::Command,
    sync::{LazyLock, atomic::AtomicUsize},
    time::Duration,
};

pub(super) fn safe_text(s: &str) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for c in s.chars() {
        if c.is_control() || matches!(c,'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}') {
            write!(out, "\\u{{{:x}}}", c as u32).expect("write to string")
        } else {
            out.push(c)
        }
    }
    out
}

fn older(version: Option<&str>) -> bool {
    version
        .and_then(|v| Version::parse(v).ok())
        .zip(Version::parse(VERSION).ok())
        .is_some_and(|(v, current)| v.cmp_precedence(&current).is_lt())
}

fn parsed(output: &[u8]) -> Option<String> {
    use regex_automata::meta::Regex;
    static VERSION_LINE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?-u:\bv?[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?\b)")
            .expect("version pattern")
    });
    std::str::from_utf8(output).ok()?.lines().find_map(|line| {
        let word = line[VERSION_LINE.find(line)?.range()].trim_start_matches('v');
        Version::parse(word).ok().map(|_| word.to_owned())
    })
}

fn paths(path: &str) -> impl Iterator<Item = PathBuf> + '_ {
    env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .filter_map(|dir| settings::absolute(&dir.join("hack")))
}

fn version_probe(
    path: &Path,
    target: &Path,
    search: &str,
    user: &Path,
    signal: &AtomicUsize,
    until: Instant,
) -> Option<String> {
    let file = target.metadata().ok()?;
    if !file.is_file() || file.mode() & 0o111 == 0 || file.mode() & 0o002 != 0 {
        return None;
    }
    for parent in [path.parent()?, target.parent()?] {
        let m = parent.metadata().ok()?;
        if !m.is_dir() || m.mode() & 0o1002 == 0o002 {
            return None;
        }
    }
    let mut cmd = Command::new(path);
    cmd.arg("--version")
        .current_dir(user)
        .env_clear()
        .env("HOME", user)
        .env("PATH", search)
        .env("HACK_DAEMON_AUTOSTART_DISABLE", "1")
        .env("NO_COLOR", "1")
        .env("LC_ALL", "C");
    let mut program = Program::isolated(&cmd)?;
    let selected = path.canonicalize().ok()?;
    if selected != target {
        return None;
    }
    let timeout = until
        .checked_duration_since(Instant::now())?
        .min(Duration::from_millis(2500));
    let result = Task::capture_bounded(&mut program, &[], signal, timeout, 32 * 1024, 8192).ok()?;
    if !result.status.success() || path.canonicalize().ok()? != target {
        return None;
    }
    let after = target.metadata().ok()?;
    if (file.dev(), file.ino(), file.ctime(), file.ctime_nsec())
        != (after.dev(), after.ino(), after.ctime(), after.ctime_nsec())
    {
        return None;
    }
    parsed(&result.stdout)
}

#[derive(serde::Serialize)]
struct Binary {
    path: String,
    realpath: String,
    version: Option<String>,
    older: bool,
    current: bool,
}
impl Binary {
    fn summary(&self) -> String {
        format!(
            "{} ({})",
            self.path,
            self.version.as_deref().unwrap_or("version unknown")
        )
    }
}

struct Inventory<'a> {
    user: &'a Path,
    canonical: Option<PathBuf>,
    current: PathBuf,
    search: String,
    cache: HashMap<(PathBuf, String), Option<String>>,
    signal: &'a AtomicUsize,
    until: Instant,
    binaries: Vec<Binary>,
    mismatch: bool,
    /// Whether to ask a program that an MCP client names for its version.
    probe_clients: bool,
}
fn cellar_version(target: &Path) -> Option<String> {
    let word = target
        .to_str()?
        .split_once("/Cellar/hack/")?
        .1
        .split('/')
        .next()?;
    Version::parse(word).ok().map(|_| word.to_owned())
}

impl Inventory<'_> {
    // A checkout can name arbitrary executables. Never run a version probe
    // on behalf of project configuration, even under a custom PATH.
    fn project_version(&self, target: &Path, search: Option<&str>) -> Option<String> {
        if search.is_none_or(|p| p == self.search)
            && let Some(cached) = self.cache.get(&(target.to_owned(), self.search.clone()))
        {
            return cached.clone();
        }
        cellar_version(target)
    }
    fn show(&self, path: &Path) -> String {
        for base in [Some(self.user), self.canonical.as_deref()]
            .into_iter()
            .flatten()
        {
            if base != Path::new("/")
                && let Ok(suffix) = path.strip_prefix(base)
            {
                return safe_text(
                    Path::new("~")
                        .join(suffix)
                        .to_string_lossy()
                        .trim_end_matches('/'),
                );
            }
        }
        safe_text(&path.to_string_lossy())
    }

    fn version(&mut self, path: &Path, target: &Path, search: Option<&str>) -> Option<String> {
        let search = search.unwrap_or(&self.search);
        if target == self.current && search == self.search {
            return Some(VERSION.into());
        }
        let key = (target.to_owned(), search.to_owned());
        if let Some(cached) = self.cache.get(&key) {
            return cached.clone();
        }
        let v = version_probe(path, target, search, self.user, self.signal, self.until)
            .or_else(|| cellar_version(target));
        self.cache.insert(key, v.clone());
        v
    }

    fn home_bin(&mut self, home: &Path) -> Option<Value> {
        let path = home.join("bin/hack");
        path.symlink_metadata().ok()?;
        let display = self.show(&path);
        let Ok(target) = path.canonicalize() else {
            return Some(json!({"path":display,"target":null,"version":null,"dangling":true}));
        };
        let version = if target
            .metadata()
            .is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0)
        {
            if target == self.current {
                return None;
            }
            self.version(&path, &target, None)
        } else {
            None
        };
        Some(json!({"path":display,"target":self.show(&target),"version":version,"dangling":false}))
    }

    fn inspect(&mut self, home: &Path) -> Option<Observation> {
        let mut seen = HashSet::new();
        let search = self.search.clone();
        for path in paths(&search) {
            if Instant::now() >= self.until || interrupted_exit(self.signal).is_some() {
                return None;
            }
            if !path
                .metadata()
                .is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0)
            {
                continue;
            }
            let Ok(target) = path.canonicalize() else {
                continue;
            };
            if !seen.insert(target.clone()) {
                continue;
            }
            let version = self.version(&path, &target, None);
            self.binaries.push(Binary {
                path: self.show(&path),
                realpath: self.show(&target),
                older: older(version.as_deref()),
                current: target == self.current,
                version,
            });
        }
        let older = self.older();
        let mut warnings = Vec::new();
        if !older.is_empty() {
            let kind = if older.len() == 1 {
                "binary"
            } else {
                "binaries"
            };
            warnings.push(format!("Older hack {kind} on PATH: {} (current is {VERSION}). Remove or unlink older installs so shells and MCP clients cannot run them.",older.join(", ")));
        } else if let Some(first) = self.binaries.first()
            && !first.current
            && first.version.as_deref().is_some_and(|v| v != VERSION)
        {
            warnings.push(format!(
                "First hack on PATH is {}, which differs from running Hack {VERSION}.",
                first.summary()
            ));
        }
        let mut report =
            json!({"currentVersion":VERSION,"pathBinaries":self.binaries,"olderCount":older.len()});
        if let Some(info) = self.home_bin(home) {
            self.mismatch = true;
            let file = info["path"].as_str()?;
            let text = if let Some(target) = info["target"].as_str() {
                let version = info["version"]
                    .as_str()
                    .map(|v| format!(" ({v})"))
                    .unwrap_or_default();
                format!(
                    "{file} points to {target}{version} instead of the running Hack {VERSION} install."
                )
            } else {
                format!(
                    "{file} is a dangling symlink (does not point to the running Hack {VERSION} install)."
                )
            };
            warnings.push(text);
            report["hackHomeBinMismatch"] = info;
        }
        if Instant::now() >= self.until {
            return None;
        }
        let list = if self.binaries.is_empty() {
            "none".into()
        } else {
            self.binaries
                .iter()
                .map(Binary::summary)
                .collect::<Vec<_>>()
                .join(", ")
        };
        let (level, detail) = if warnings.is_empty() {
            ("ok", format!("Hack {VERSION}; PATH: {list}."))
        } else {
            ("warn", format!("{} PATH: {list}.", warnings.join(" ")))
        };
        Some(Observation {
            level,
            detail,
            field: "hackBinaries",
            report,
        })
    }

    fn older(&self) -> Vec<String> {
        self.binaries
            .iter()
            .filter(|b| b.older)
            .map(Binary::summary)
            .collect()
    }
}

pub(super) fn observe(
    audit: &mut Audit,
    exe: &Path,
    user: &Path,
    home: &Path,
    signal: &AtomicUsize,
    project: Option<&Path>,
) {
    inventory(audit, exe, user, home, signal, project, true);
}

/// A client's command can be any program, such as Docker. Report what the
/// configuration names, with a version only when PATH discovery found it.
pub(super) fn observe_installs(
    audit: &mut Audit,
    exe: &Path,
    user: &Path,
    home: &Path,
    signal: &AtomicUsize,
    project: &Path,
) {
    inventory(audit, exe, user, home, signal, Some(project), false);
}

fn inventory(
    audit: &mut Audit,
    exe: &Path,
    user: &Path,
    home: &Path,
    signal: &AtomicUsize,
    project: Option<&Path>,
    probe_clients: bool,
) {
    let start = Instant::now();
    let mut inventory = Inventory {
        user,
        canonical: user.canonicalize().ok(),
        current: exe.canonicalize().unwrap_or_else(|_| exe.to_owned()),
        search: env::var("PATH").unwrap_or_default(),
        cache: HashMap::new(),
        signal,
        until: start + Duration::from_secs(15),
        binaries: Vec::new(),
        mismatch: false,
        probe_clients,
    };
    let Some(check) = inventory.inspect(home) else {
        audit.record(
            "hack binaries",
            start,
            "warn",
            "Hack binary discovery did not finish within 15 seconds.",
        );
        audit.record(
            "mcp config",
            Instant::now(),
            "warn",
            "Skipped because the hack binaries check did not complete.",
        );
        return;
    };
    check.record(audit, "hack binaries", start);
    let start = Instant::now();
    inventory.until = start + Duration::from_secs(10);
    if let Some(report) = mcp::inspect(&mut inventory, project) {
        report.record(audit, "mcp config", start)
    } else {
        audit.record(
            "mcp config",
            start,
            "warn",
            "MCP config discovery did not finish within 10 seconds.",
        );
    }
}
