use super::*;
use crate::native::https::{RouteStatus, Trust};
use std::{
    net::{Ipv4Addr, Ipv6Addr},
    thread,
};

const META: &str = r#"{"id":{{json .Id}},"running":{{json .State.Running}},"project":{{json (index .Config.Labels "com.docker.compose.project")}},"service":{{json (index .Config.Labels "com.docker.compose.service")}},"ports":{{json .NetworkSettings.Ports}},"networks":{{json .NetworkSettings.Networks}}}"#;
const MISSING: &str =
    "the running proxy's CA could not be read, so HTTPS through the proxy was not checked";

#[derive(Default)]
pub(super) struct Runtime {
    pub(super) ips: Vec<IpAddr>,
    trust: Option<Trust>,
    published: Vec<IpAddr>,
    id: String,
    full: String,
}

fn addresses(raw: &str) -> Vec<IpAddr> {
    let mut result = vec![];
    for name in raw.lines().filter_map(|line| {
        let mut fields = line.split_whitespace();
        match fields.next()? {
            "ip_address:" | "ipv6_address:" => fields.next(),
            s => Some(s),
        }
    }) {
        if let Ok(ip) = name.parse::<IpAddr>()
            && !result.contains(&ip)
        {
            result.push(ip)
        }
        if result.len() > 16 {
            return vec![];
        }
    }
    result
}

fn published(metadata: &Value) -> Vec<IpAddr> {
    let mut ips = Vec::new();
    for binding in metadata
        .pointer("/ports/443~1tcp")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if binding["HostPort"] != "443" {
            continue;
        }
        let Some(ip) = binding["HostIp"]
            .as_str()
            .and_then(|s| s.parse::<IpAddr>().ok())
        else {
            continue;
        };
        let ip = match ip {
            IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
            ip if ip.is_loopback() => ip,
            _ => continue,
        };
        if !ips.contains(&ip) {
            ips.push(ip)
        }
    }
    ips
}

fn selection(r: &Runner<'_>) -> Option<String> {
    let raw = r.read(r.stack.command().args([
        "ps",
        "--quiet",
        "--no-trunc",
        "--filter",
        "label=com.docker.compose.project=hack-dev-proxy",
        "--filter",
        "label=com.docker.compose.service=caddy",
    ]))?;
    let id = std::str::from_utf8(&raw).ok()?.trim();
    ((12..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| id.to_owned())
}

fn root(r: &Runner<'_>, id: &str) -> Option<Trust> {
    let parent = Directory::hold(&r.stack.home.join("caddy"), false)?;
    let stage = parent.claim_child(&format!(".route-{}", process::uuid().ok()?))??;
    let path = stage.path().join("root.crt");
    let from = format!("{id}:/data/caddy/pki/authorities/local/root.crt");
    let result = r
        .read(r.stack.command().args(["cp", &from]).arg(&path))
        .and_then(|_| stage.check())
        .and_then(|()| settings::read_regular(&path, 65536).ok())
        .and_then(|pem| Trust::parse(&pem));
    stage.unlink(c"root.crt");
    parent.retire_child(&stage)?;
    result
}

impl Runtime {
    pub(super) fn container(&self) -> Option<&str> {
        (!self.full.is_empty()).then_some(&self.full)
    }
    pub(super) fn current(&self, r: &Runner<'_>) -> bool {
        self.id.is_empty() || selection(r).as_deref() == Some(self.id.as_str())
    }
    pub(super) fn read(r: &Runner<'_>) -> Self {
        Self::inspect(r).unwrap_or_default()
    }

    fn inspect(r: &Runner<'_>) -> Option<Self> {
        let id = selection(r)?;
        let raw = r.read(r.stack.command().args([
            "inspect",
            "--type",
            "container",
            "--format",
            META,
            &id,
        ]))?;
        let m: Value = serde_json::from_slice(&raw).ok()?;
        let full = m["id"].as_str()?;
        if full.len() != 64
            || !full.bytes().all(|b| b.is_ascii_hexdigit())
            || !full.starts_with(&id)
            || m["project"] != "hack-dev-proxy"
            || m["service"] != "caddy"
            || m["running"] != true
        {
            return None;
        }
        let ips = m["networks"]
            .as_object()
            .into_iter()
            .flat_map(|n| n.values())
            .flat_map(|network| {
                ["IPAddress", "GlobalIPv6Address"]
                    .into_iter()
                    .filter_map(move |k| network[k].as_str()?.parse().ok())
            })
            .collect();
        let trust = root(r, full);
        if selection(r)? != id {
            return None;
        }
        Some(Self {
            ips,
            trust,
            published: published(&m),
            id,
            full: full.to_owned(),
        })
    }

    pub(super) fn probe(&self, r: &Runner<'_>, name: &str) -> Look {
        let Some(trust) = &self.trust else {
            return Look::Unknown(MISSING.into());
        };
        let resolved = crate::routes::resolver(name)
            .and_then(|mut command| {
                Task::capture_bounded(
                    &mut command,
                    &[],
                    r.signal,
                    Duration::from_millis(500),
                    16 * 1024,
                    1024,
                )
                .ok()
            })
            .filter(|v| v.status.success())
            .map(|v| addresses(&String::from_utf8_lossy(&v.stdout)))
            .unwrap_or_default();
        let fallback = resolved.is_empty();
        let targets = if fallback { &self.published } else { &resolved };
        if targets.is_empty() {
            return Look::Unknown(format!(
                "{name} has no address on this machine yet (hack global install sets up Hack's domains, and hack doctor shows the DNS checks), and the proxy does not publish port 443 on a loopback address, so HTTPS through the proxy was not checked"
            ));
        }
        let until = Instant::now() + Duration::from_secs(1);
        let signal = r.signal;
        let looks = thread::scope(|s| {
            let mut tasks = Vec::new();
            for &ip in targets {
                tasks.push((
                    ip,
                    s.spawn(move || {
                        trust.route(name, ip, 443, until, || interrupted_exit(signal).is_none())
                    }),
                ));
            }
            tasks
                .into_iter()
                .map(|(ip, task)| (ip, task.join().unwrap_or(RouteStatus::Invalid)))
                .collect::<Vec<_>>()
        });
        let bridge_ips: &[IpAddr] = if cfg!(target_os = "macos") && !fallback {
            &self.ips
        } else {
            &[]
        };
        match classify(&looks, name, bridge_ips) {
            Look::Refused(why) if fallback => Look::Unknown(format!(
                "{name} has no address on this machine yet (hack global install sets up Hack's domains, and hack doctor shows the DNS checks); at the proxy's published loopback {why}, so HTTPS through the proxy was not checked"
            )),
            result => result,
        }
    }
}

fn classify(looks: &[(IpAddr, RouteStatus)], name: &str, bridge_ips: &[IpAddr]) -> Look {
    use RouteStatus::*;
    for expected in [Untrusted, Answered, Rejected, Unreachable] {
        if let Some((ip, _)) = looks.iter().find(|(_, v)| *v == expected) {
            return match expected {
                Untrusted => Look::Refused(format!(
                    "port 443 on {ip} answered with a certificate this home's proxy did not issue for {name} (another server is answering there, or the proxy does not serve that name)"
                )),
                Rejected => Look::Refused(format!(
                    "port 443 on {ip} refused TLS for {name}: the server there does not serve that name"
                )),
                Unreachable => Look::Refused(format!("port 443 on {ip} refused the connection")),
                _ => Look::Answer,
            };
        }
    }
    let ips = looks
        .iter()
        .map(|(ip, _)| ip.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let causes = looks
        .iter()
        .map(|(_, v)| {
            if *v == Timeout {
                "timeout"
            } else {
                "tls-error"
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let mut detail = format!(
        "HTTPS for {name} through port 443 on {ips} did not complete ({causes}), so it was not checked; hack doctor reports this path"
    );
    if let Some((ip, _)) = looks.iter().find(|(ip, state)| {
        *state == Timeout
            && matches!(ip, IpAddr::V4(v) if v.is_private())
            && bridge_ips.contains(ip)
    }) {
        detail.push_str(&format!(
            ". The Mac resolved this name to the proxy container address. Check the host route with /sbin/route -n get {ip} and confirm the selected Docker engine supports direct container access before changing DNS or trust."
        ));
    }
    Look::Unknown(detail)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn suggest_checking_the_bridge_only_for_the_selected_proxy_timeout() {
        let proxy = IpAddr::V4(Ipv4Addr::new(172, 30, 0, 2));
        let other = IpAddr::V4(Ipv4Addr::new(172, 31, 0, 2));
        let hint = |ip, status, observed: &[IpAddr]| {
            let Look::Unknown(detail) = classify(&[(ip, status)], "logs.hack", observed) else {
                panic!("the route is still unverified");
            };
            detail.contains("/sbin/route -n get 172.30.0.2")
        };
        assert!(hint(proxy, RouteStatus::Timeout, &[proxy]));
        assert!(!hint(proxy, RouteStatus::Timeout, &[]));
        assert!(!hint(proxy, RouteStatus::Timeout, &[other]));
        assert!(!hint(proxy, RouteStatus::Invalid, &[proxy]));
        assert!(!hint(other, RouteStatus::Timeout, &[proxy]));
    }

    #[test]
    fn an_untrusted_endpoint_dominates_a_working_sibling() {
        let ips = published(
            &json!({"ports":{"443/tcp":[{"HostIp":"0.0.0.0","HostPort":"443"},{"HostIp":"::","HostPort":"443"},{"HostIp":"192.0.2.5","HostPort":"443"}]}}),
        );
        assert_eq!(
            ips,
            addresses("127.0.0.1 STREAM\n127.0.0.1 DGRAM\n::1 STREAM")
        );
        let good = (ips[0], RouteStatus::Answered);
        assert_eq!(
            classify(
                &[good, (ips[1], RouteStatus::Timeout)],
                "schemas.example",
                &[]
            ),
            Look::Answer
        );
        assert!(matches!(
            classify(
                &[good, (ips[1], RouteStatus::Untrusted)],
                "schemas.example",
                &[]
            ),
            Look::Refused(_)
        ));
    }
}
