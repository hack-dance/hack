//! Linux DNS guidance depends on what Caddy actually publishes. A missing,
//! mixed or unrecognized binding never supplies a guessed connect address.
use crate::settings;
use serde_yaml_ng::Value;
use std::net::IpAddr;
use url::Url;

const REASON: &str = "hack doctor's \"linux dns route\" check says whether this host can use Hack's names: on Linux they need systemd-resolved, which most containers and cloud sandboxes do not run. Where it runs, hack global install sets them up (it asks for sudo once).";

fn address(entry: &Value) -> Option<&str> {
    if entry.is_number() {
        return Some("");
    }
    if let Some(spec) = entry.as_str() {
        let spec = spec.trim();
        if let Some(bracket) = spec.strip_prefix('[') {
            return bracket
                .split_once("]:")
                .map(|(host, _)| host)
                .filter(|s| !s.is_empty());
        }
        return match spec.matches(':').count() {
            0 | 1 => Some(""),
            2 => spec.split(':').next(),
            _ => None,
        };
    }
    let map = entry.as_mapping()?;
    map.get("host_ip").map_or(Some(""), Value::as_str)
}

fn binding(text: &str) -> Option<String> {
    let yaml: Value = serde_yaml_ng::from_str(text).ok()?;
    let ports = yaml
        .get("services")?
        .get("caddy")?
        .get("ports")?
        .as_sequence()?;
    let first = address(ports.first()?)?;
    if ports
        .iter()
        .skip(1)
        .any(|entry| address(entry) != Some(first))
    {
        return None;
    }
    let ip = first.trim();
    let ip = ip
        .strip_prefix('[')
        .and_then(|v| v.strip_suffix(']'))
        .unwrap_or(ip);
    match ip {
        "" | "0.0.0.0" => Some("127.0.0.1".into()),
        "::" => Some("[::1]".into()),
        _ => match ip.parse::<IpAddr>().ok()? {
            IpAddr::V4(address) => Some(address.to_string()),
            IpAddr::V6(_) => Some(format!("[{}]", ip.to_ascii_lowercase())),
        },
    }
}

fn rendered() -> Option<String> {
    let bytes = settings::read_regular(
        &settings::home()?.join("caddy/docker-compose.yml"),
        1024 * 1024,
    )
    .ok()?;
    binding(std::str::from_utf8(&bytes).ok()?)
}

fn quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', "'\\''"))
}

pub(super) fn fix(url: &Url) -> String {
    if url.port().is_some() {
        return REASON.into();
    }
    let Some(host) = url.host_str() else {
        return REASON.into();
    };
    let port = if url.scheme() == "https" { 443 } else { 80 };
    let selected = rendered();
    let address = selected.as_deref().unwrap_or("<address>");
    let flags = format!(
        "curl --noproxy {} --resolve {} {}",
        quote(host),
        quote(&format!("{host}:{port}:{address}")),
        quote(url.as_str())
    );
    if selected.is_none() {
        return format!(
            "{REASON} Without it, send the request to the address Hack's proxy publishes port {port} on, for example with {flags}."
        );
    }
    let trust = if port == 443 {
        " (for https, run hack global trust once and load the host trust env file it prints; that part needs no sudo)"
    } else {
        ""
    };
    format!(
        "{REASON} Without it, reach the app through Hack's proxy on this machine with: {flags}{trust}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn curl_needs_one_literal_address_across_all_published_ports() {
        let resolve = |ports: &str| binding(&format!("services:\n  caddy:\n    ports: {ports}\n"));
        assert_eq!(
            resolve(r#"["80:80","443:443"]"#).as_deref(),
            Some("127.0.0.1")
        );
        assert_eq!(
            resolve(r#"["[::]:80:80", {host_ip: "::", published: 443}]"#).as_deref(),
            Some("[::1]")
        );
        for input in [
            r#"["80:80","127.0.0.1:443:443"]"#,
            r#"["$HOST:443:443"]"#,
            "[]",
        ] {
            assert_eq!(resolve(input), None);
        }
        assert_eq!(quote("a'b"), "'a'\\''b'");
    }
}
