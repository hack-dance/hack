//! Listener names are optional advice after a failed loopback probe.
//! A listing never grants permission to connect or serves as proxy identity.
use super::{Failure, Task, process};
use std::{sync::atomic::AtomicUsize, time::Duration};

pub(super) fn visible(failed: &[Failure], signal: &AtomicUsize) -> Option<Vec<String>> {
    let text = listener_listing(signal)?;
    Some(conflicts(failed, &text, cfg!(target_os = "macos")))
}

pub(crate) fn listener_listing(signal: &AtomicUsize) -> Option<String> {
    let mac = cfg!(target_os = "macos");
    let file = crate::host::Program::on_path(if mac { "lsof" } else { "ss" })?;
    let mut tool = process::tool(file);
    if mac {
        tool.args(["-nP", "-iTCP", "-sTCP:LISTEN"]);
    } else {
        tool.arg("-Hltnp");
    }
    let result = Task::capture_bounded(
        &mut tool,
        &[],
        signal,
        Duration::from_secs(3),
        1024 * 1024,
        16384,
    )
    .ok()?;
    if !result.status.success() {
        return None;
    }
    String::from_utf8(result.stdout).ok()
}

fn listener(line: &str, mac: bool) -> Option<(&str, u16, &str)> {
    let mut fields = line.split_whitespace();
    let (socket, process) = if mac {
        let process = fields.next()?;
        if fields.next_back()? != "(LISTEN)" {
            return None;
        }
        (fields.next_back()?, process)
    } else {
        let (_, rest) = line.split_once("users:((\"")?;
        let (process, pid) = rest.split_once("\",pid=")?;
        if !pid.as_bytes().first()?.is_ascii_digit() {
            return None;
        }
        (fields.nth(3)?, process)
    };
    let (address, port) = socket.rsplit_once(':')?;
    let address = address.split('%').next()?.trim_matches(['[', ']']);
    (!address.is_empty() && !process.is_empty()).then_some((address, port.parse().ok()?, process))
}

fn conflicts(failed: &[Failure], text: &str, mac: bool) -> Vec<String> {
    let observed: Vec<_> = text
        .lines()
        .skip(usize::from(mac))
        .filter_map(|line| listener(line, mac))
        .collect();
    let mut names = vec![];
    for (endpoint, _) in failed {
        let address = endpoint.ip().to_string();
        for &(ip, port, command) in &observed {
            if port != endpoint.port() || !(ip == address || matches!(ip, "*" | "::" | "0.0.0.0")) {
                continue;
            }
            let name: String = command
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || "_. -".contains(*c))
                .take(64)
                .collect();
            let text = if ip.contains(':') {
                format!("{name} ([{ip}]:{port})")
            } else {
                format!("{name} ({ip}:{port})")
            };
            if !names.contains(&text) {
                names.push(text);
            }
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_only_conflicting_listeners_and_never_includes_pid_or_arguments() {
        let failed = [
            ("127.0.0.1:443".parse().unwrap(), "unreachable"),
            ("[::1]:443".parse().unwrap(), "unreachable"),
        ];
        let mac = "COMMAND PID NAME\nvpn 15 TCP *:443 (LISTEN)\nelse 16 TCP 127.0.0.1:80 (LISTEN)\nserver 42 TCP [::1]:443 (LISTEN)";
        assert_eq!(
            conflicts(&failed, mac, true),
            ["vpn (*:443)", "server ([::1]:443)"]
        );
        let linux = "LISTEN 0 128 [::]:443 [::]:* users:((\"serve#r\",pid=42,fd=4))\nLISTEN 0 10 127.0.0.3:443 0.0.0.0:* users:((\"other\",pid=16,fd=3))";
        assert_eq!(conflicts(&failed, linux, false), ["server ([::]:443)"]);
    }
}
