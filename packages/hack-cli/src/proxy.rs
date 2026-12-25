//! Observe the global proxy by fixed engine labels. A project Compose
//! file or an exported certificate alone cannot establish its identity.
mod listeners;
use crate::{
    compose::global::archive,
    native::https::{RouteStatus, Trust},
    process::{self, Task},
};
pub(crate) use listeners::listener_listing;
use serde_json::Value;
use std::{
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream},
    path::Path,
    sync::atomic::AtomicUsize,
    thread,
    time::{Duration, Instant},
};
const META: &str = r#"{"id":{{json .Id}},"running":{{json .State.Running}},"project":{{json (index .Config.Labels "com.docker.compose.project")}},"service":{{json (index .Config.Labels "com.docker.compose.service")}},"ports":{{json .NetworkSettings.Ports}},"requestedPorts":{{json .HostConfig.PortBindings}}}"#;
const BUDGET: Duration = Duration::from_secs(1);

/// Why the running proxy's root could not serve as evidence.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Unverified {
    Unavailable,
    Copy,
    Invalid,
}

impl Unverified {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::Unavailable => "Current running Caddy CA identity could not be verified",
            Self::Copy => {
                "Running Caddy root certificate copy is not a single regular file within the 64 KiB limit"
            }
            Self::Invalid => {
                "Running Caddy root certificate is not a single valid CA at the current time"
            }
        }
    }
}

struct Docker<'a> {
    file: &'a Path,
    signal: &'a AtomicUsize,
    budget: Duration,
}

impl Docker<'_> {
    fn output(&self, args: &[&str], limit: usize) -> io::Result<Vec<u8>> {
        let reply = Task::capture_bounded(
            process::tool(self.file).args(args),
            &[],
            self.signal,
            self.budget,
            limit,
            65536,
        )?;
        if !reply.status.success() {
            return Err(io::Error::other("Docker request failed"));
        }
        Ok(reply.stdout)
    }

    fn select(&self) -> Option<String> {
        let bytes = self
            .output(
                &[
                    "ps",
                    "--quiet",
                    "--no-trunc",
                    "--filter",
                    "label=com.docker.compose.project=hack-dev-proxy",
                    "--filter",
                    "label=com.docker.compose.service=caddy",
                ],
                512,
            )
            .ok()?;
        let id = std::str::from_utf8(&bytes).ok()?.trim();
        ((12..=64).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
        .then(|| id.to_owned())
    }

    fn inspect(&self, id: &str) -> Option<(String, Value)> {
        let meta: Value = serde_json::from_slice(
            &self
                .output(
                    &["inspect", "--type", "container", "--format", META, id],
                    65536,
                )
                .ok()?,
        )
        .ok()?;
        let full = meta["id"].as_str()?;
        if full.len() != 64
            || !full.starts_with(id)
            || !full
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            || meta["running"] != true
            || meta["project"] != "hack-dev-proxy"
            || meta["service"] != "caddy"
        {
            return None;
        }
        let full = full.to_owned();
        Some((full, meta))
    }
}

/// Each Docker read has its own budget. The container must still be the
/// selected one after its public root has been copied.
pub(crate) fn identity(
    file: &Path,
    signal: &AtomicUsize,
    budget: Duration,
) -> Result<(Trust, Value), Unverified> {
    let docker = Docker {
        file,
        signal,
        budget,
    };
    let id = docker.select().ok_or(Unverified::Unavailable)?;
    let (full, meta) = docker.inspect(&id).ok_or(Unverified::Unavailable)?;
    let tar = docker
        .output(
            &[
                "cp",
                &format!("{full}:/data/caddy/pki/authorities/local/root.crt"),
                "-",
            ],
            65536 + 32768,
        )
        .map_err(|e| {
            if e.kind() == io::ErrorKind::InvalidData {
                Unverified::Copy
            } else {
                Unverified::Unavailable
            }
        })?;
    let root = archive::root(&tar).ok_or(Unverified::Copy)?;
    let trust = Trust::parse(root).ok_or(Unverified::Invalid)?;
    if docker.select().as_ref() != Some(&id) {
        return Err(Unverified::Unavailable);
    }
    Ok((trust, meta))
}

pub(crate) fn witness(file: &Path, signal: &AtomicUsize) -> Option<(Trust, Value)> {
    identity(file, signal, BUDGET).ok()
}

/// The running proxy's address on the ingress network. It differs from the
/// reserved one when that network was created without Hack's subnet.
pub(crate) fn address(file: &Path, signal: &AtomicUsize, until: Instant) -> Option<IpAddr> {
    let docker = || {
        Some(Docker {
            file,
            signal,
            budget: until.checked_duration_since(Instant::now())?,
        })
    };
    let id = docker()?.select()?;
    let raw = docker()?
        .output(
            &[
                "inspect",
                "--format",
                "{{json .NetworkSettings.Networks}}",
                &id,
            ],
            65536,
        )
        .ok()?;
    let networks: Value = serde_json::from_slice(&raw).ok()?;
    networks["hack-dev"]["IPAddress"].as_str()?.parse().ok()
}

/// A wildcard publication covers any resolved loopback address of its
/// family. For the machine report use just the family's conventional address.
fn covers(binding: IpAddr, ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    ip.is_loopback()
        && (ip == binding || (binding.is_unspecified() && ip.is_ipv4() == binding.is_ipv4()))
}

pub(crate) fn endpoints(
    meta: &Value,
    selected: Option<(u16, &[String])>,
) -> Option<Vec<SocketAddr>> {
    let map = if meta["ports"].is_null() {
        &meta["requestedPorts"]
    } else {
        &meta["ports"]
    }
    .as_object()?;
    let mut targets = vec![];
    for port in [80, 443] {
        let Some(list) = map.get(&format!("{port}/tcp")).filter(|v| !v.is_null()) else {
            continue;
        };
        let bindings = list.as_array()?;
        if bindings.len() > 32 {
            return None;
        }
        let mut hosts = Vec::new();
        for entry in bindings {
            let ip = entry["HostIp"].as_str()?;
            if entry["HostPort"].as_str()? != port.to_string() {
                continue;
            }
            if ip.is_empty() {
                hosts.push(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
                hosts.push(IpAddr::V6(Ipv6Addr::UNSPECIFIED));
            } else {
                let address = ip.parse::<IpAddr>().ok()?;
                if address.is_unspecified() || address.is_loopback() {
                    hosts.push(address);
                }
            }
        }
        let mut add = |ip| {
            let target = SocketAddr::new(ip, port);
            if !targets.contains(&target) {
                targets.push(target);
            }
        };
        if let Some((requested, names)) = selected {
            if port == requested {
                for name in names {
                    let address = name.parse::<IpAddr>().ok()?;
                    if hosts.iter().any(|&binding| covers(binding, address)) {
                        add(address);
                    }
                }
            }
        } else {
            for binding in hosts {
                add(match binding {
                    IpAddr::V4(ip) if ip.is_unspecified() => Ipv4Addr::LOCALHOST.into(),
                    IpAddr::V6(ip) if ip.is_unspecified() => Ipv6Addr::LOCALHOST.into(),
                    ip => ip,
                });
            }
        }
    }
    Some(targets)
}

fn connect(
    addr: SocketAddr,
    name: &str,
    trust: &Trust,
    signal: &AtomicUsize,
) -> Option<&'static str> {
    let until = Instant::now() + BUDGET;
    let active = || process::interrupted_exit(signal).is_none();
    if !active() {
        return Some("timeout");
    }
    let io = match TcpStream::connect_timeout(&addr, BUDGET) {
        Ok(io) => io,
        Err(e) if e.kind() == io::ErrorKind::TimedOut => return Some("timeout"),
        Err(_) => return Some("unreachable"),
    };
    if addr.port() == 80 {
        return None;
    }
    match trust.handshake(io, name, until, active) {
        RouteStatus::Answered => None,
        RouteStatus::Timeout => Some("timeout"),
        _ => Some("certificate or TLS verification failed"),
    }
}

pub(crate) type Failure = (SocketAddr, &'static str);
pub(crate) const LEGACY_NAME: &str = "schemas.hack";
pub(crate) fn failures(
    targets: &[SocketAddr],
    name: &str,
    trust: &Trust,
    signal: &AtomicUsize,
) -> Vec<Failure> {
    let mut failed = vec![];
    for group in targets.chunks(8) {
        thread::scope(|s| {
            let anchor = trust;
            let probes = group
                .iter()
                .map(|&addr| (addr, s.spawn(move || connect(addr, name, anchor, signal))))
                .collect::<Vec<_>>();
            for (addr, probe) in probes {
                if let Some(error) = probe.join().unwrap_or(Some("timeout")) {
                    failed.push((addr, error))
                }
            }
        });
    }

    failed
}

pub(crate) fn message(failed: &[Failure], listeners: &[String]) -> String {
    let mut notes = vec![];
    for port in [80, 443] {
        if failed.iter().any(|(addr, _)| addr.port() == port) {
            notes.push(format!(
                "port {port} on loopback is not reaching the Hack proxy"
            ))
        }
    }
    notes.extend(
        failed
            .iter()
            .map(|(addr, error)| format!("{addr}: {error}")),
    );

    if !listeners.is_empty() {
        notes.push(format!("Visible listeners: {}.", listeners.join(", ")));
    }
    notes.push("Affected hostnames: those resolving to these loopback addresses; names resolving directly to the proxy container address use a different path.".into());
    notes.push("Check another listener, a VPN client's serve feature, or the container runtime's own HTTPS setting. Review proxy.bind_address and local DNS overrides. No automatic fix is applied.".into());
    notes.join("; ")
}

/// An unverifiable proxy cannot prove that an address is unreachable.
/// Only diagnose a failure when no matching published endpoint answered.
pub(crate) fn warning(port: u16, addresses: &[String], signal: &AtomicUsize) -> Option<String> {
    let docker = crate::host::Program::on_path("docker")?;
    let (trust, meta) = witness(&docker, signal)?;
    let targets = endpoints(&meta, Some((port, addresses)))?;
    if targets.is_empty() {
        return None;
    }
    let failed = failures(&targets, LEGACY_NAME, &trust, signal);
    if failed.len() != targets.len() || process::interrupted_exit(signal).is_some() {
        return None;
    }
    let listeners = listeners::visible(&failed, signal).unwrap_or_default();
    Some(message(&failed, &listeners))
}

pub(crate) const UNVERIFIED: &str = "Cannot verify loopback forwarding: the running Hack proxy's internal CA is unavailable. Check global proxy status and the caddy local ca diagnostic.";
pub(crate) const UNPUBLISHED: &str = "Cannot verify loopback forwarding: the running proxy's published port bindings are unavailable.";
pub(crate) const SKIPPED: &str = "Loopback check skipped: the proxy does not publish the selected ports on these loopback addresses. Review proxy.bind_address and local DNS overrides if loopback access is needed.";
pub(crate) fn reachable(targets: &[SocketAddr]) -> String {
    let text = targets
        .iter()
        .map(SocketAddr::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "Loopback ports reachable ({text}); HTTPS verifies against the running Hack proxy's internal CA."
    )
}

/// Diagnose the loopback path of the name the proxy serves. A name that
/// resolves only to other addresses does not use the published ports.
pub(crate) fn diagnose(file: Option<&Path>, name: &str, signal: &AtomicUsize) -> (bool, String) {
    let Some((trust, meta)) = file.and_then(|file| witness(file, signal)) else {
        return (false, UNVERIFIED.into());
    };
    let Some(published) = endpoints(&meta, None) else {
        return (false, UNPUBLISHED.into());
    };
    let resolved = crate::routes::addresses(name, signal);
    let local: Vec<_> = resolved
        .iter()
        .filter(|ip| crate::routes::loopback(ip))
        .cloned()
        .collect();
    if local.is_empty() && !resolved.is_empty() {
        return (
            true,
            format!(
                "Loopback check skipped: {name} resolves to {} on this machine, not to loopback, so the proxy's loopback ports are not on its path.",
                resolved.join(", ")
            ),
        );
    }
    let targets = if local.is_empty() {
        published
    } else {
        [80, 443]
            .into_iter()
            .filter_map(|port| endpoints(&meta, Some((port, &local))))
            .flatten()
            .collect()
    };
    if targets.is_empty() {
        return (true, SKIPPED.into());
    }
    let failed = failures(&targets, name, &trust, signal);
    if failed.is_empty() {
        return (true, reachable(&targets));
    }
    let listeners = listeners::visible(&failed, signal).unwrap_or_default();
    (false, message(&failed, &listeners))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn use_only_published_loopback_ports_and_never_guess_from_bad_data() {
        let meta = json!({"ports":{"80/tcp":[{"HostIp":"","HostPort":"80"},{"HostIp":"127.0.0.1","HostPort":"80"}],
        "443/tcp":[{"HostIp":"127.0.0.5","HostPort":"443"},{"HostIp":"::","HostPort":"8443"},{"HostIp":"192.0.2.5","HostPort":"443"}]}});
        let actual = endpoints(&meta, None)
            .unwrap()
            .iter()
            .map(SocketAddr::to_string)
            .collect::<Vec<_>>();
        assert_eq!(actual, ["127.0.0.1:80", "[::1]:80", "127.0.0.5:443"]);
        assert!(
            endpoints(
                &json!({"ports":{"443/tcp":[{"HostIp":"bad","HostPort":"443"}]}}),
                None
            )
            .is_none()
        );
        assert!(
            endpoints(&json!({"ports":null,"requestedPorts":{}}), None)
                .unwrap()
                .is_empty()
        );
        assert!(endpoints(&Value::Null, None).is_none());
    }

    #[test]
    fn only_match_resolved_loopback_addresses_covered_by_the_selected_port() {
        let meta = json!({"ports":{"443/tcp":[{"HostIp":"0.0.0.0","HostPort":"443"}],
            "80/tcp":[{"HostIp":"::","HostPort":"80"}]}});
        let ips = [
            "127.0.0.3",
            "::1",
            "::ffff:127.0.0.2",
            "192.0.2.1",
            "127.0.0.3",
        ]
        .map(String::from);
        let selected = |port| {
            endpoints(&meta, Some((port, &ips)))
                .unwrap()
                .iter()
                .map(SocketAddr::to_string)
                .collect::<Vec<_>>()
        };
        assert_eq!(selected(443), ["127.0.0.3:443", "[::ffff:127.0.0.2]:443"]);
        assert_eq!(selected(80), ["[::1]:80"]);
        assert!(selected(8443).is_empty());
    }
}
