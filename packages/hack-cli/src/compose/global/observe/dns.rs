//! The configured suffix affects both resolver checks. A bad setting
//! makes DNS unknown rather than silently testing a different suffix.
use super::*;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(any(test, target_os = "macos"))]
mod question;

pub(super) const PLATFORM: &str = if cfg!(target_os = "macos") {
    "darwin"
} else {
    std::env::consts::OS
};

pub(super) fn unknown() -> Value {
    match PLATFORM {
        "darwin" => {
            json!({"platform":PLATFORM,"state":UNKNOWN,"ok":UNKNOWN,"checks":[],"message":"The configured default domain could not be read"})
        }
        "linux" => {
            json!({"platform":PLATFORM,"state":UNKNOWN,"ok":UNKNOWN,"message":"The Linux DNS route could not be inspected"})
        }
        _ => {
            json!({"platform":PLATFORM,"state":UNKNOWN,"ok":UNKNOWN,"message":"Host DNS is not checked on this platform"})
        }
    }
}

#[cfg(target_os = "linux")]
pub(in crate::compose::global) use linux::supported as valid_interface;

fn built_in() -> Vec<String> {
    ["hack", "hack.local", "hack.gy"].map(String::from).into()
}

pub(in crate::compose::global) fn domains() -> Option<Vec<String>> {
    let mut domains = built_in();
    if let Some(domain) = inputs::global_domain(None)? {
        let domain = domain.trim().to_ascii_lowercase();
        if !crate::config::domain(&domain) {
            return None;
        }
        if !domains.contains(&domain) {
            domains.push(domain);
        }
    }
    Some(domains)
}

fn file(path: &Path) -> io::Result<String> {
    // /etc/resolv.conf normally links into /run. Never follow its
    // eventual target to a FIFO, device or unbounded file.
    let path = path.canonicalize()?;
    String::from_utf8(settings::read_regular(&path, 1024 * 1024)?)
        .map_err(|_| io::ErrorKind::InvalidData.into())
}

/// The caller established that no global config selects another domain.
pub(super) fn inspect_built_in(signal: &AtomicUsize) -> Value {
    route(built_in(), None, signal)
}

pub(super) fn inspect(client: Option<&Client<'_>>, signal: &AtomicUsize) -> Value {
    match domains() {
        Some(domains) => route(domains, client, signal),
        None => unknown(),
    }
}

pub(super) fn route(
    _domains: Vec<String>,
    _client: Option<&Client<'_>>,
    _signal: &AtomicUsize,
) -> Value {
    #[cfg(target_os = "macos")]
    {
        mac::inspect(&_domains, _client, _signal)
    }
    #[cfg(target_os = "linux")]
    {
        linux::inspect(&_domains, _signal)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        unknown()
    }
}
