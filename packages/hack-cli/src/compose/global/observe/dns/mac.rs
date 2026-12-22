//! Verify each resolver, dnsmasq rule and the same fixed DNS question as
//! global status. Nothing here starts a resolver, Homebrew service or VM.
use super::*;
use std::{
    net::{Ipv4Addr, UdpSocket},
    time::Instant,
};

fn check(name: &str, outcome: &str, message: impl AsRef<str>) -> Value {
    json!({"name":name,"outcome":outcome,"message":message.as_ref()})
}

fn config(path: &Path, name: &str) -> Result<String, Value> {
    file(path).map_err(|e| {
        if matches!(
            e.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
        ) {
            check(name, "missing", format!("Missing {}", path.display()))
        } else {
            check(name, UNKNOWN, format!("Could not read {}", path.display()))
        }
    })
}
fn resolver(domain: &str) -> Value {
    let name = format!("resolver:{domain}");
    let path = format!("/etc/resolver/{domain}");
    match config(Path::new(&path), &name) {
        Err(row) => row,
        Ok(text)
            if text
                .lines()
                .any(|line| line.trim() == "nameserver 127.0.0.1") =>
        {
            check(&name, "ok", path)
        }
        Ok(_) => check(
            &name,
            "missing",
            format!("Unexpected contents in {path} (expected \"nameserver 127.0.0.1\")"),
        ),
    }
}

fn caddy(client: &Client<'_>) -> Option<Option<String>> {
    let ps = client.read(client.stack.command().args([
        "ps",
        "-q",
        "--filter",
        "label=com.docker.compose.project=hack-dev-proxy",
        "--filter",
        "label=com.docker.compose.service=caddy",
    ]))?;
    let Some(id) = std::str::from_utf8(&ps)
        .ok()?
        .lines()
        .map(str::trim)
        .find(|s| !s.is_empty())
    else {
        return Some(None);
    };
    if !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let raw = client.read(client.stack.command().args([
        "inspect",
        "--format",
        "{{json .NetworkSettings.Networks}}",
        id,
    ]))?;
    let report: Value = serde_json::from_slice(&raw).ok()?;
    let networks = report.as_object()?;
    Some(
        networks
            .get(INGRESS)
            .and_then(|n| n["IPAddress"].as_str())
            .filter(|s| !s.is_empty())
            .map(String::from),
    )
}
fn dnsmasq(
    domain: &str,
    prefix: Option<&Path>,
    address: impl FnOnce() -> Option<Option<String>>,
) -> Value {
    let name = format!("dnsmasq.conf:{domain}");
    let Some(prefix) = prefix else {
        return check(
            &name,
            UNKNOWN,
            "Homebrew's prefix could not be found, so dnsmasq.conf cannot be located",
        );
    };
    let file = prefix.join("etc/dnsmasq.conf");
    let text = match config(&file, &name) {
        Ok(text) => text,
        Err(row) => return row,
    };
    let path = file.display();
    let rule = format!("address=/.{domain}/");
    let target = |ip: &str| {
        text.lines()
            .any(|line| line.trim() == format!("{rule}{ip}"))
    };
    if ["172.30.0.2", "::1", "127.0.0.1"].into_iter().any(target) {
        return check(&name, "ok", path.to_string());
    }
    if !text.lines().any(|s| s.trim().starts_with(&rule)) {
        return check(
            &name,
            "missing",
            format!("Missing .{domain} dnsmasq address line in {path}"),
        );
    }
    match &address() {
        None => check(
            &name,
            UNKNOWN,
            format!("{path} routes .{domain} to an address only Docker could confirm"),
        ),
        Some(Some(ip)) if target(ip) => check(&name, "ok", path.to_string()),
        _ => check(
            &name,
            "missing",
            format!("The .{domain} line in {path} does not point at Caddy"),
        ),
    }
}

const QUESTION: &[u8] = b"\x04logs\x04hack\0\0\x01\0\x01";

fn answer(buf: &[u8], id: [u8; 2]) -> Option<Ipv4Addr> {
    let header = buf.get(..12)?;
    if header[..2] != id
        || header[2] & 0xfa != 0x80
        || header[3] & 0xf != 0
        || header[4..6] != [0, 1]
        || header[6..8] == [0, 0]
    {
        return None;
    }
    let record = buf[12..].strip_prefix(QUESTION)?;
    let data = record
        .strip_prefix(&[0xc0, 12])
        .or_else(|| record.strip_prefix(&QUESTION[..QUESTION.len() - 4]))?;
    if data.get(..4)? != [0, 1, 0, 1] || data.get(8..10)? != [0, 4] {
        return None;
    }
    Some(Ipv4Addr::new(
        *data.get(10)?,
        *data.get(11)?,
        *data.get(12)?,
        *data.get(13)?,
    ))
}

fn port53(signal: &AtomicUsize) -> Option<Ipv4Addr> {
    let mut id = [0u8; 2];
    getrandom::fill(&mut id).ok()?;
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
    socket.connect((Ipv4Addr::LOCALHOST, 53)).ok()?;
    let mut packet = vec![id[0], id[1], 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    packet.extend_from_slice(QUESTION);
    if interrupted_exit(signal).is_some() {
        return None;
    }
    socket.send(&packet).ok()?;
    let mut buf = [0u8; 512];
    let until = Instant::now() + Duration::from_millis(900);
    while interrupted_exit(signal).is_none() {
        let left = until.checked_duration_since(Instant::now())?;
        socket
            .set_read_timeout(Some(left.min(Duration::from_millis(100))))
            .ok()?;
        match socket.recv(&mut buf) {
            Ok(n) => {
                if let Some(ip) = answer(&buf[..n], id) {
                    return Some(ip);
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(_) => return None,
        }
    }
    None
}

pub(super) fn inspect(
    domains: &[String],
    client: Option<&Client<'_>>,
    signal: &AtomicUsize,
) -> Value {
    let prefix = Program::on_path("brew")
        .and_then(|p| {
            Task::inspect(
                process::tool(p.to_str()?).arg("--prefix"),
                signal,
                Duration::from_secs(3),
            )
        })
        .and_then(|raw| String::from_utf8(raw).ok())
        .map(|s| PathBuf::from(s.trim()))
        .filter(|p| p.is_absolute());
    let address = std::cell::LazyCell::new(|| client.and_then(caddy));
    let mut checks: Vec<_> = domains.iter().map(|d| resolver(d)).collect();
    checks.extend(
        domains
            .iter()
            .map(|d| dnsmasq(d, prefix.as_deref(), || (*address).clone())),
    );
    checks.push(match port53(signal) {
        None => check(
            "dnsmasq:53",
            "missing",
            "No DNS response from 127.0.0.1:53 (run: sudo brew services restart dnsmasq)",
        ),
        Some(ip) => check(
            "dnsmasq:53",
            if ip == Ipv4Addr::LOCALHOST || ip == Ipv4Addr::new(172, 30, 0, 2) {
                "ok"
            } else {
                "missing"
            },
            format!("logs.hack → {ip} (from 127.0.0.1:53)"),
        ),
    });
    let (state, ok) = if checks.iter().any(|r| r["outcome"] == "missing") {
        ("not_configured", json!(false))
    } else if checks.iter().any(|r| r["outcome"] == UNKNOWN) {
        (UNKNOWN, json!(UNKNOWN))
    } else {
        ("configured", json!(true))
    };
    json!({"platform":PLATFORM,"state":state,"ok":ok,"checks":checks})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn require_a_matching_dns_question_and_complete_ipv4_answer() {
        let mut reply = vec![17, 21, 0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 0];
        reply.extend_from_slice(QUESTION);
        reply.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 10, 0, 4, 127, 0, 0, 1]);
        assert_eq!(answer(&reply, [17, 21]), Some(Ipv4Addr::LOCALHOST));
        assert!(answer(&reply, [17, 20]).is_none());
        for n in 0..reply.len() {
            assert!(answer(&reply[..n], [17, 21]).is_none());
        }
    }
}
