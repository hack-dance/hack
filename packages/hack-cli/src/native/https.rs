//! Select the local HTTPS frontend without executing Caddy or probing a
//! listener. Validation and status share the same whole-setting precedence.
mod active;
mod client;
mod frontend;
pub(crate) use client::{ACQUIRE, DirectRoutes, Publication, RouteLease};
mod graph;
mod owner;
pub(crate) use owner::run;
mod probe;
pub(crate) use probe::{RouteStatus, Trust};

pub(crate) fn valid_public_ca(pem: &[u8]) -> bool {
    probe::Trust::parse(pem).is_some()
}
mod socket;
mod storage;
mod wire;

use super::machine;
use serde_json::Value;
use std::{
    env, io,
    path::{Path, PathBuf},
};

/// A localhost name is optional. Only probe it on a resolver miss, after
/// startup has succeeded on the declared hosts. A failed probe, collision
/// or exhausted certificate budget leaves the original route intact.
pub(crate) fn serves_alias(
    alias: &str,
    run: &str,
    service: &str,
    port: u16,
    signal: &std::sync::atomic::AtomicUsize,
) -> Option<()> {
    use hack_runtime_core::provider::hostname_authority::owns_alias;
    use std::time::{Duration, Instant};
    let home = super::selected_home()?;
    let store = storage::Store::open(&home)?;
    let binding = &store.config.binding;
    if binding.https_port != port {
        return None;
    }
    let candidate = graph::candidate(binding)?;
    let until = Instant::now() + Duration::from_secs(5);
    let active = || crate::process::interrupted_exit(signal).is_none();
    let owned = || active() && owns_alias(&candidate, binding.pool.direct(), alias, service, run);
    let listener = active::Active::read(binding, until)?;
    owned().then_some(())?;
    let reply = listener.ask(binding, alias, until, active)?;
    store.check()?;
    (reply.serving() && owned()).then_some(())
}

/// A DNS observation can reuse an existing verified shared owner. This
/// path never launches an owner, creates a lease, or installs a runtime.
pub(crate) fn verified_relay(home: &Path, binary: &Path) -> Option<Option<u16>> {
    if crate::inputs::absent(&home.join("native-https/active-owner.json")) {
        return Some(None);
    }
    // Legacy, non-shared owners still use the compatibility reader.
    let store = storage::Store::open(home)?;
    let binding = &store.config.binding;
    if binding.runtime.binary.as_os_str() != binary.as_os_str() {
        return None;
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let verified = active::Active::read(binding, deadline);
    store.check()?;
    Some(verified.map(|_| binding.https_port))
}

/// Only report a trust observation if the same shared owner, listener
/// and root are verified on both sides of the keychain inspection.
pub(crate) fn inspect_root<T>(
    home: &Path,
    binary: &Path,
    inspect: impl FnOnce(&Path, &[u8]) -> T,
) -> Option<T> {
    let store = storage::Store::open(home)?;
    let binding = &store.config.binding;
    if binding.runtime.binary.as_os_str() != binary.as_os_str() {
        return None;
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let active = active::Active::read(binding, deadline)?;
    let result = active.inspect_root(binding, inspect)?;
    store.check()?;
    Some(result)
}

fn random_id() -> Option<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).ok()?;
    Some(format!("{:x}", hack_runtime_core::Hex(bytes)))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Https {
    Absent,
    Invalid,
    Port(u16),
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Pin {
    binary: PathBuf,
    digest: String,
    port: u16,
}
enum Setting {
    Absent,
    Invalid,
    Configured(Pin),
}

fn valid(binary: &str, digest: &str, port: u64) -> Option<u16> {
    let port = u16::try_from(port).ok()?;
    (Path::new(binary).is_absolute()
        && port != 0
        && digest.len() == 64
        && digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    .then_some(port)
}

fn explicit(binary: &str, digest: &str, port: &str) -> Option<u16> {
    let n = port.parse::<u64>().ok()?;
    if n.to_string() != port {
        return None;
    }
    valid(binary, digest, n)
}

fn machine_pin(doc: Option<&Value>) -> Option<Option<Pin>> {
    let Some(doc) = doc else {
        return Some(None);
    };
    let Some(https) = doc.get("https") else {
        return Some(None);
    };
    if https.as_object()?.len() != 3 {
        return None;
    }
    let binary = https.get("caddyBinary")?.as_str()?;
    let digest = https.get("caddySha256")?.as_str()?;
    let port = valid(binary, digest, https.get("port")?.as_u64()?)?;
    Some(Some(Pin {
        binary: binary.into(),
        digest: digest.into(),
        port,
    }))
}

/// A present but unreadable machine file must retain its full reader,
/// even when a port is set in the environment. A partial environment
/// setting never falls through to a machine port or an installed Caddy.
/// With no project name the source CLI considers only the environment.
pub(crate) fn select(
    root: &Path,
    name: Option<&str>,
    home: impl FnOnce() -> Option<PathBuf>,
) -> Option<Https> {
    Some(match setting(root, name, home)? {
        Setting::Absent => Https::Absent,
        Setting::Invalid => Https::Invalid,
        Setting::Configured(pin) => Https::Port(pin.port),
    })
}

fn environment() -> Option<Setting> {
    let keys = [
        "HACK_NATIVE_CADDY_BINARY",
        "HACK_NATIVE_CADDY_SHA256",
        "HACK_NATIVE_HTTPS_PORT",
    ];
    if keys.iter().any(|k| env::var_os(k).is_some()) {
        let selected = keys.map(env::var);
        let [Ok(binary), Ok(digest), Ok(port)] = selected else {
            return Some(Setting::Invalid);
        };
        return Some(
            explicit(&binary, &digest, &port).map_or(Setting::Invalid, |port| {
                Setting::Configured(Pin {
                    binary: binary.into(),
                    digest,
                    port,
                })
            }),
        );
    }
    None
}

// Validate both sources even when the environment overrides the machine
// record. A preflight never needs to start Caddy to check the settings.
pub(super) fn valid_settings(doc: &Value) -> bool {
    machine_pin(Some(doc)).is_some() && !matches!(environment(), Some(Setting::Invalid))
}

fn setting(
    root: &Path,
    name: Option<&str>,
    home: impl FnOnce() -> Option<PathBuf>,
) -> Option<Setting> {
    let machine = match name {
        Some(name) => machine_pin(machine::record(root, name)?.as_ref())?,
        None => None,
    };
    if let Some(selected) = environment() {
        return Some(selected);
    }
    if let Some(pin) = machine {
        return Some(Setting::Configured(pin));
    }
    if name.is_none() {
        return Some(Setting::Absent);
    }
    let pins: Value =
        serde_json::from_str(include_str!("../../../runtime-core/provider-pins.json")).ok()?;
    let version = pins["caddy"]["version"].as_str()?;
    let binary = home()?
        .join(".hack-local/providers")
        .join(format!("caddy-{version}"));
    match binary.symlink_metadata() {
        Ok(_) => Some(Setting::Configured(Pin {
            binary,
            digest: pins["caddy"]["binary_sha256"].as_str()?.into(),
            port: 18443,
        })),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Some(Setting::Absent),
        Err(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frontend_requires_a_complete_pin_and_a_canonical_public_port() {
        let digest = "b".repeat(64);
        for port in ["1", "443", "8443", "65535"] {
            assert_eq!(explicit("/caddy", &digest, port), port.parse().ok());
        }
        for port in ["0", "65536", "443.0", "00443", " 443", "+443", "44e1", ""] {
            assert_eq!(explicit("/caddy", &digest, port), None);
        }
        assert_eq!(explicit("caddy", &digest, "443"), None);
        assert_eq!(explicit("/caddy", &digest[..63], "443"), None);
        assert_eq!(explicit("/caddy", &digest.to_uppercase(), "443"), None);
    }
}
