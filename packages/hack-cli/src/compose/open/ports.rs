//! Construct a direct URL only from a TCP publication that targets the
//! route's own upstream, or the sole target when the upstream is unknown.
use crate::routes::loopback;
use std::net::IpAddr;
use url::Url;

#[derive(PartialEq)]
pub(crate) struct Upstream {
    protocol: &'static str,
    port: u16,
}

impl Upstream {
    pub(crate) fn http(port: u16) -> Self {
        Self {
            protocol: "http",
            port,
        }
    }
}

pub(super) const GRAFANA: Upstream = Upstream {
    protocol: "http",
    port: 3000,
};

fn port(value: &str) -> Option<u16> {
    let value = value.split('-').next()?;
    if !value.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    value.parse().ok().filter(|n| *n > 0)
}

fn publication(raw: &str) -> Option<(String, u16, u16)> {
    let (source, dest) = raw.trim().split_once("->")?;
    let (target, protocol) = dest.split_once('/')?;
    if !protocol.eq_ignore_ascii_case("tcp") {
        return None;
    }
    let (host, bound) = source.rsplit_once(':').unwrap_or(("", source));
    let host = host.trim_matches(['[', ']']);
    let host = match host {
        "" | "0.0.0.0" | "::" | "localhost" => "127.0.0.1".to_string(),
        h if loopback(h) => match h.parse::<IpAddr>().ok()? {
            IpAddr::V4(_) => h.to_owned(),
            IpAddr::V6(_) => format!("[{h}]"),
        },
        _ => return None,
    };
    Some((host, port(bound)?, port(target)?))
}

pub(crate) fn site(prefix: &str) -> bool {
    prefix == "caddy"
        || prefix
            .strip_prefix("caddy_")
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|n| n.is_ascii_digit()))
}

fn proxy(raw: &str, tls: bool) -> Option<Upstream> {
    let text = raw.trim().to_ascii_lowercase();
    let (protocol, n) = if let Some((_, tmp)) = text.split_once("{{") {
        let spec = tmp
            .split_once("}}")?
            .0
            .split_whitespace()
            .collect::<Vec<_>>();
        match spec.as_slice() {
            ["upstreams", port] => ("http", *port),
            ["upstreams", scheme, port] => (*scheme, *port),
            _ => return None,
        }
    } else {
        let url = text.split_whitespace().find(|s| s.contains(':'))?;
        let (scheme, address) = url.split_once("://").unwrap_or(("http", url));
        (scheme, address.split('/').next()?.rsplit_once(':')?.1)
    };
    if n.starts_with('0') || n.len() > 5 || n.contains('-') {
        return None;
    }
    let protocol = match protocol {
        "https" => "https",
        "h2c" => "h2c",
        "http" if tls => "https",
        "http" => "http",
        _ => return None,
    };
    Some(Upstream {
        protocol,
        port: port(n)?,
    })
}

pub(crate) fn upstream(labels: &[(&str, &str)], host: &str) -> Option<Upstream> {
    let mut found = None;
    let mut multiple = false;
    for (key, value) in labels {
        let Some(prefix) = key.strip_suffix(".reverse_proxy").filter(|s| site(s)) else {
            continue;
        };
        let tls = format!("{key}.transport.tls");
        let transport = labels.iter().any(|(key, _)| {
            key.strip_prefix(&tls)
                .is_some_and(|s| s.is_empty() || s.starts_with('_'))
        });
        let Some(entry) = proxy(value, transport) else {
            continue;
        };
        if labels
            .iter()
            .find(|(k, _)| *k == prefix)
            .is_some_and(|(_, sites)| {
                sites
                    .split(|ch: char| ch == ',' || ch.is_whitespace())
                    .any(|s| {
                        s.split_once("://")
                            .map_or(s, |(_, host)| host)
                            .split(['/', ':'])
                            .next()
                            .is_some_and(|h| h.eq_ignore_ascii_case(host))
                    })
            })
        {
            return Some(entry);
        }
        multiple |= found.as_ref().is_some_and(|old| old != &entry);
        found = Some(entry);
    }
    if multiple { None } else { found }
}

pub(crate) fn direct<'a>(
    url: &Url,
    ports: impl Iterator<Item = &'a str>,
    target: Option<&Upstream>,
) -> Option<String> {
    endpoint(
        url,
        ports.flat_map(|s| s.split(',')).filter_map(publication),
        target,
    )
}

pub(crate) fn endpoint(
    url: &Url,
    ports: impl Iterator<Item = (String, u16, u16)>,
    target: Option<&Upstream>,
) -> Option<String> {
    let mut first = None;
    let mut dest = target.map(|t| t.port);
    for (host, port, n) in ports {
        if n != *dest.get_or_insert(n) {
            target?;
            continue;
        }
        if first.is_none()
            || (host == "127.0.0.1"
                && first
                    .as_ref()
                    .is_some_and(|(h, _): &(String, u16)| h != "127.0.0.1"))
        {
            first = Some((host, port));
        }
    }
    let (host, port) = first?;
    let scheme = match target.map(|t| t.protocol) {
        Some("h2c") => return None,
        Some("https") => "https",
        _ => "http",
    };
    let path = &url[url::Position::BeforePath..];
    Some(format!(
        "{scheme}://{host}:{port}{}",
        if path == "/" { "" } else { path }
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn direct_url_needs_one_browser_target_and_preserves_the_path() {
        let url = Url::parse("https://api.example.test/a?b#top").unwrap();
        let ports = "127.0.0.1:81->81/tcp,0.0.0.0:1234->90/tcp,127.0.0.1:56->90/udp";
        assert_eq!(direct(&url, [ports].into_iter(), None), None);
        let tls = upstream(
            &[
                ("caddy.reverse_proxy", "{{upstreams 90}}"),
                ("caddy.reverse_proxy.transport.tls", ""),
            ],
            "api.example.test",
        );
        assert_eq!(
            direct(&url, [ports].into_iter(), tls.as_ref()).as_deref(),
            Some("https://127.0.0.1:1234/a?b#top")
        );
        let opaque = proxy("{{ upstreams h2c 90 }}", false);
        assert_eq!(direct(&url, [ports].into_iter(), opaque.as_ref()), None);
        assert_eq!(
            direct(&url, ["[::1]:12000->9000/tcp"].into_iter(), None).as_deref(),
            Some("http://[::1]:12000/a?b#top")
        );
        assert_eq!(
            direct(&url, ["192.0.2.1:8080->80/tcp"].into_iter(), None),
            None
        );
    }
}
