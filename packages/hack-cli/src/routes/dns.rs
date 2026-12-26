//! Query the host resolver in a bounded child so a slow DNS call cannot
//! keep a short-lived CLI or a dashboard command alive after cancellation.
use super::Backend;
use crate::process::{self, Task};
use std::{net::IpAddr, sync::atomic::AtomicUsize, time::Duration};

#[derive(Debug, PartialEq)]
pub(super) enum Lookup {
    Unknown,
    Missing,
    Found(Vec<String>),
}

fn parse(bytes: &[u8], mac: bool) -> Lookup {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Lookup::Unknown;
    };
    let mut addresses = Vec::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        if mac && !matches!(fields.next(), Some("ip_address:" | "ipv6_address:")) {
            continue;
        }
        if let Some(raw) = fields.next()
            && raw.parse::<IpAddr>().is_ok()
            && !addresses.iter().any(|a| a == raw)
        {
            addresses.push(raw.to_owned());
        }
    }
    if addresses.is_empty() {
        Lookup::Missing
    } else {
        Lookup::Found(addresses)
    }
}

/// A missing helper leaves the result unknown. As with Docker, an empty
/// PATH entry must not pick a program from the current project.
pub(crate) fn resolver(host: &str) -> Option<std::process::Command> {
    if cfg!(target_os = "macos") {
        let mut cmd = process::tool("/usr/bin/dscacheutil");
        cmd.args(["-q", "host", "-a", "name", host]);
        Some(cmd)
    } else {
        let mut cmd = process::tool(crate::host::Program::on_path("getent")?);
        cmd.args(["ahosts", host]);
        Some(cmd)
    }
}

pub(super) fn lookup(host: &str, signal: &AtomicUsize) -> Lookup {
    if host.parse::<IpAddr>().is_ok() {
        return Lookup::Found(vec![host.to_owned()]);
    }
    let mac = cfg!(target_os = "macos");
    let Some(mut cmd) = resolver(host) else {
        return Lookup::Unknown;
    };
    let Ok(output) = Task::capture_bounded(
        &mut cmd,
        &[],
        signal,
        Duration::from_millis(500),
        16384,
        16384,
    ) else {
        return Lookup::Unknown;
    };
    if output.status.success() {
        parse(&output.stdout, mac)
    } else if !mac && output.status.code() == Some(2) {
        Lookup::Missing
    } else {
        Lookup::Unknown
    }
}

/// An unavailable, missing or oversized answer supplies no address.
pub(crate) fn addresses(host: &str, signal: &AtomicUsize) -> Vec<String> {
    match lookup(host, signal) {
        Lookup::Found(all) if all.len() <= 16 => all,
        _ => Vec::new(),
    }
}

pub(crate) fn loopback(addr: &str) -> bool {
    match addr.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => ip.is_loopback(),
        Ok(IpAddr::V6(ip)) => {
            ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|ip| ip.is_loopback())
        }
        Err(_) => false,
    }
}

fn container(address: &str) -> bool {
    match address.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => ip.is_private() || matches!(ip.octets(), [198, 18 | 19, ..]),
        Ok(IpAddr::V6(ip)) => ip.is_unique_local(),
        Err(_) => false,
    }
}

impl Lookup {
    /// Only a definitive miss may select a second, already published
    /// origin. A timeout or an unexpected answer keeps its diagnostic.
    pub fn fallback(
        &self,
        backend: Backend<'_>,
        serving: Option<bool>,
        port: Option<u16>,
        verify: impl FnOnce(&str, &str, u16) -> bool,
    ) -> Option<String> {
        let Backend::Native(_, Some((alias, run))) = backend else {
            return None;
        };
        if !matches!(self, Self::Missing)
            || serving != Some(true)
            || !verify(alias, run, port.unwrap_or(443))
        {
            return None;
        }
        Some(match port {
            None | Some(443) => format!("https://{alias}"),
            Some(port) => format!("https://{alias}:{port}"),
        })
    }

    pub fn needs_proxy(&self) -> bool {
        matches!(self,Self::Found(v) if v.len()<=16 && v.iter().all(|addr|loopback(addr)))
    }
    pub fn classify(&self, host: &str, backend: Backend<'_>) -> (&'static str, Option<&[String]>) {
        if host == "localhost" || host.ends_with(".localhost") || host.parse::<IpAddr>().is_ok() {
            return ("resolves", None);
        }
        match self {
            Self::Unknown => ("unknown", None),
            Self::Missing => ("unconfigured", None),
            Self::Found(all)
                if all.iter().all(|addr| match backend {
                    Backend::Native(..) => addr == "127.0.0.1",
                    Backend::Compose(proxy) => {
                        loopback(addr) || proxy.map_or_else(|| container(addr), |ip| ip == addr)
                    }
                }) =>
            {
                ("resolves", None)
            }
            Self::Found(all) => ("wrong_address", Some(all)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_dns_uses_only_the_live_native_alias_and_listener_port() {
        let native = Backend::Native("shop.hack.local", Some(("web.shop.localhost", "current")));
        for (port, expected) in [
            (Some(18443), "https://web.shop.localhost:18443"),
            (Some(9443), "https://web.shop.localhost:9443"),
            (None, "https://web.shop.localhost"),
        ] {
            assert_eq!(
                Lookup::Missing
                    .fallback(native, Some(true), port, |host, run, p| host
                        == "web.shop.localhost"
                        && run == "current"
                        && p == port.unwrap_or(443))
                    .as_deref(),
                Some(expected)
            );
        }
        assert!(
            Lookup::Missing
                .fallback(native, Some(true), Some(18443), |_, _, _| false)
                .is_none()
        );
        for lookup in [
            Lookup::Unknown,
            Lookup::Found(vec!["127.0.0.1".into()]),
            Lookup::Found(vec!["192.0.2.1".into()]),
        ] {
            assert!(
                lookup
                    .fallback(native, Some(true), None, |_, _, _| panic!())
                    .is_none()
            );
        }
        for backend in [
            Backend::Native("shop.hack.local", None),
            Backend::Compose(None),
        ] {
            assert!(
                Lookup::Missing
                    .fallback(backend, Some(true), None, |_, _, _| panic!())
                    .is_none()
            );
        }
        for state in [None, Some(false)] {
            assert!(
                Lookup::Missing
                    .fallback(native, state, None, |_, _, _| panic!())
                    .is_none()
            );
        }
    }
    #[test]
    fn resolver_answers_preserve_order_and_reject_partial_agreement() {
        let response = parse(
            b"10.1.0.2 STREAM app\n10.1.0.2 DGRAM\nfd12::23 STREAM\n",
            false,
        );
        assert_eq!(
            response.classify("site.hack", Backend::Compose(None)).0,
            "resolves"
        );
        assert_eq!(
            response
                .classify("site.hack", Backend::Compose(Some("10.1.0.2")))
                .0,
            "wrong_address"
        );
        assert_eq!(
            response,
            Lookup::Found(vec!["10.1.0.2".into(), "fd12::23".into()])
        );
        let darwin = parse(
            b"name: site.hack\nip_address: 127.0.0.1\nipv6_address: ::1\n",
            true,
        );
        assert!(darwin.needs_proxy());
        assert!(loopback("::ffff:127.0.0.1"));
        assert!(!loopback("::ffff:198.51.100.4"));
        assert_eq!(parse(b"name: site.hack\n", true), Lookup::Missing);
        assert_eq!(
            Lookup::Unknown
                .classify("site.hack", Backend::Compose(None))
                .0,
            "unknown"
        );
    }
}
