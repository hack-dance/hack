//! Explain a proxy that Compose could not start, and retire what it left.
//! Docker keeps a container whose ports it could not publish in the created
//! state. A later start with an unchanged file runs it attached to no
//! network, so remove it for the next attempt to recreate. Never retry the
//! start, stop a container or remove one that has ever run.
use super::{Problem, Runner};
use crate::{
    compose::global::observe,
    process::{self, Task, interrupted_exit},
    settings,
};
use serde_json::Value;
use std::{net::IpAddr, path::Path, time::Duration};

const LIMIT: Duration = Duration::from_secs(15);
const PROJECT: &str = "hack-dev-proxy";
const NEVER: &str = "0001-01-01T00:00:00Z";
const INSPECT: &str = r#"{"id":{{json .Id}},"status":{{json .State.Status}},"started":{{json .State.StartedAt}},"error":{{json .State.Error}},"project":{{json (index .Config.Labels "com.docker.compose.project")}},"service":{{json (index .Config.Labels "com.docker.compose.service")}},"oneoff":{{json (index .Config.Labels "com.docker.compose.oneoff")}},"dir":{{json (index .Config.Labels "com.docker.compose.project.working_dir")}}}"#;

struct Caddy {
    id: String,
    /// Compose created this service container from this home's proxy file.
    /// Several Hack homes can share one Docker daemon and project label.
    ours: bool,
    running: bool,
    unstarted: bool,
    error: String,
}

/// Only a complete ID names one container for its whole life. A prefix can
/// match another container, and a name can move to a replacement.
fn complete(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn caddy(row: &Value, mine: &dyn Fn(&str) -> bool) -> Option<Caddy> {
    let text = |key: &str| row[key].as_str();
    let id = text("id").filter(|id| complete(id))?;
    Some(Caddy {
        id: id.to_owned(),
        ours: text("project") == Some(PROJECT)
            && text("service") == Some("caddy")
            && text("oneoff") == Some("False")
            && text("dir").is_some_and(mine),
        running: text("status")? == "running",
        unstarted: text("status")? == "created" && text("started")? == NEVER,
        error: text("error")?.trim().to_owned(),
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Cause {
    Port,
    /// A sibling service failed. The listener we see may be Caddy itself.
    Running,
    /// Docker recorded another error, or Compose failed before it created
    /// Caddy, the only service that publishes ports.
    Other,
    Unknown,
}

fn port(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    [
        "port is already allocated",
        "address already in use",
        "ports are not available",
        "bind: ",
        "failed to bind",
        "cannot assign requested address",
    ]
    .iter()
    .any(|text| error.contains(text))
}

fn cause(found: Option<&[Caddy]>) -> Cause {
    let Some(found) = found else {
        return Cause::Unknown;
    };
    if found.is_empty() {
        return Cause::Other;
    }
    if found.iter().any(|c| c.ours && c.running)
        && !found
            .iter()
            .any(|c| c.ours && (c.unstarted || port(&c.error)))
    {
        return Cause::Running;
    }
    let mut errors = found
        .iter()
        .filter(|c| c.ours && !c.error.is_empty())
        .map(|c| port(&c.error))
        .peekable();
    if errors.peek().is_none() {
        Cause::Unknown
    } else if errors.any(|bind| bind) {
        Cause::Port
    } else {
        Cause::Other
    }
}

/// The address in the generated file, not the setting, is what Docker used.
/// No address means Docker's default.
fn published(file: &str) -> Option<&str> {
    file.lines()
        .find_map(|line| {
            let entry = line
                .trim()
                .strip_prefix('-')?
                .trim_start()
                .strip_prefix('"')?
                .strip_suffix('"')?;
            if entry == "443:443" {
                return Some(None);
            }
            let host = entry
                .strip_suffix(":443:443")?
                .trim_start_matches('[')
                .trim_end_matches(']');
            Some((!host.is_empty()).then_some(host))
        })
        .flatten()
}

fn wildcard(address: &str) -> bool {
    matches!(address, "0.0.0.0" | "::" | "*")
}

struct Listener<'a> {
    address: &'a str,
    port: u16,
    owner: Option<(&'a str, &'a str)>,
}

/// One line of `ss -Hltnp` or `lsof -nP -iTCP -sTCP:LISTEN`. Another user's
/// process has no visible owner without root.
fn listener(line: &str, mac: bool) -> Option<Listener<'_>> {
    let fields = line.split_whitespace().collect::<Vec<_>>();
    let (socket, owner) = if mac {
        let [name, pid, .., socket, "(LISTEN)"] = fields[..] else {
            return None;
        };
        (socket, Some((name, pid)))
    } else {
        let owner = line
            .split_once("users:((\"")
            .and_then(|(_, rest)| rest.split_once("\",pid="))
            .map(|(name, rest)| {
                let end = rest
                    .find(|c: char| !c.is_ascii_digit())
                    .unwrap_or(rest.len());
                (name, &rest[..end])
            })
            .filter(|(name, pid)| !name.is_empty() && !pid.is_empty());
        (*fields.get(3)?, owner)
    };
    let (address, port) = socket.rsplit_once(':')?;
    let address = address
        .split('%')
        .next()?
        .trim_start_matches('[')
        .trim_end_matches(']');
    if address.is_empty() {
        return None;
    }
    Some(Listener {
        address,
        port: port.parse().ok()?,
        owner,
    })
}

/// Any listener conflicts with every interface. A specific address conflicts
/// only with itself or a wildcard.
fn conflicts(text: &str, mac: bool, bind: Option<&str>) -> Vec<String> {
    text.lines()
        .skip(usize::from(mac))
        .filter_map(|line| listener(line, mac))
        .filter(|l| {
            matches!(l.port, 80 | 443)
                && (bind.is_none_or(wildcard) || wildcard(l.address) || bind == Some(l.address))
        })
        .map(|l| {
            let host = if l.address.contains(':') {
                format!("[{}]", l.address)
            } else {
                l.address.to_owned()
            };
            let owner = l.owner.map_or_else(
                || "an unknown process (run with sudo to see it)".to_owned(),
                |(name, pid)| {
                    let name: String = name.chars().filter(|c| !c.is_control()).take(64).collect();
                    format!("{name} (pid {pid})")
                },
            );
            format!("- {host}:{} {owner}", l.port)
        })
        .collect()
}

fn advice(cause: Cause, bind: Option<&str>, busy: &[String]) -> String {
    if cause == Cause::Running {
        return "Caddy is already running. Check Docker's error above and the other proxy services with hack global status before retrying.".to_owned();
    }
    let address = match bind {
        None => "all interfaces (Docker's default)",
        // Do not print an unexpected value from an edited file.
        Some(host) if host.parse::<IpAddr>().is_err() => "the configured address",
        Some(host) => host,
    };
    if !busy.is_empty() {
        return format!(
            "The proxy cannot publish ports 80 and 443 on {address}; already in use by:\n{}\nStop that listener, or publish the proxy on another address: hack config set --global proxy.bind_address 127.0.0.1 && hack global install",
            busy.join("\n")
        );
    }
    if cause == Cause::Other {
        return "The proxy did not start, and Docker did not report a problem with ports 80 or 443. Read Docker's error above, fix it, then rerun: hack global install. `hack doctor` checks Docker, its Compose plugin and the shared networks.".to_owned();
    }
    format!(
        "The proxy could not start on ports 80 and 443 ({address}). If another program or container already uses one of them (a VPN client, for example), stop it or publish the proxy on another address:\n  hack config set --global proxy.bind_address 127.0.0.1 && hack global install"
    )
}

impl Runner<'_> {
    /// Call once, after the proxy's only `up` failed. Its exit status stays
    /// the result, whatever the diagnosis or cleanup could establish.
    pub(super) fn refused_proxy(&self, status: u8) -> Problem {
        if interrupted_exit(self.signal).is_some() {
            return Problem::child(status, "hack global up failed");
        }
        // Read the start errors before removing the containers that hold them.
        let found = self.caddies();
        if interrupted_exit(self.signal).is_some() {
            return Problem::child(status, "hack global up failed");
        }
        let cause = cause(found.as_deref());
        match &found {
            Some(found) => self.retire(found),
            None => self.log(
                "WARN",
                &format!(
                    "Could not identify never-started proxy containers. Before retrying, run \
                     docker ps --all --filter label=com.docker.compose.project={PROJECT} \
                     --filter label=com.docker.compose.service=caddy --filter status=created"
                ),
            ),
        }
        let bind = published(self.plan.proxy.text.as_deref().unwrap_or_default());
        let busy = if cause == Cause::Running || interrupted_exit(self.signal).is_some() {
            Vec::new()
        } else {
            self.listening(bind).unwrap_or_default()
        };
        Problem::child(status, &advice(cause, bind, &busy))
    }

    fn caddies(&self) -> Option<Vec<Caddy>> {
        let raw = Task::inspect(
            self.stack.command().args([
                "ps",
                "--all",
                "--no-trunc",
                "--quiet",
                "--filter",
                &format!("label=com.docker.compose.project={PROJECT}"),
                "--filter",
                "label=com.docker.compose.service=caddy",
            ]),
            self.signal,
            LIMIT,
        )?;
        let mut ids = std::str::from_utf8(&raw)
            .ok()?
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|id| complete(id).then_some(id))
            .collect::<Option<Vec<_>>>()?;
        ids.sort_unstable();
        ids.dedup();
        self.caddy_state(&ids)
    }

    /// Return a record for every requested container, or nothing.
    fn caddy_state(&self, ids: &[&str]) -> Option<Vec<Caddy>> {
        if ids.is_empty() {
            return Some(vec![]);
        }
        let raw = Task::inspect(
            self.stack
                .command()
                .args(["inspect", "--type", "container", "--format", INSPECT])
                .args(ids),
            self.signal,
            LIMIT,
        )?;
        let dir = self.stack.home.join("caddy");
        let real = dir.canonicalize().ok();
        let mine = |label: &str| {
            let label = Path::new(label);
            label == dir.as_path() || real.as_deref() == Some(label)
        };
        let found = observe::strict_rows(&raw)?
            .iter()
            .map(|row| caddy(row, &mine))
            .collect::<Option<Vec<_>>>()?;
        (found.len() == ids.len() && ids.iter().all(|id| found.iter().any(|c| c.id == *id)))
            .then_some(found)
    }

    fn retire(&self, found: &[Caddy]) {
        let mut changed = vec![];
        let mut failed = vec![];
        for id in found
            .iter()
            .filter(|c| c.ours && c.unstarted)
            .map(|c| c.id.as_str())
        {
            if interrupted_exit(self.signal).is_some() {
                return;
            }
            // Confirm this exact container again while we hold the proxy
            // lock. Docker itself refuses to remove a running one unforced.
            let current = self.check().is_ok()
                && self
                    .caddy_state(&[id])
                    .is_some_and(|now| now.iter().all(|c| c.ours && c.unstarted));
            if !current {
                changed.push(id);
            } else if !Task::capture(
                self.stack.command().args(["rm", id]),
                &[],
                self.signal,
                LIMIT,
            )
            .is_ok_and(|out| out.status.success())
            {
                failed.push(id);
            }
        }
        if interrupted_exit(self.signal).is_some() {
            return;
        }
        if !failed.is_empty() {
            self.log(
                "WARN",
                &format!(
                    "Could not remove a never-started proxy container. Check its network before retrying with docker inspect {}",
                    failed.join(" ")
                ),
            );
        }
        if !changed.is_empty() {
            self.log(
                "WARN",
                &format!(
                    "Kept the proxy container ({}). Its state or the proxy settings changed before cleanup.",
                    changed.join(", ")
                ),
            );
        }
        let foreign = found
            .iter()
            .filter(|c| !c.ours && c.unstarted)
            .map(|c| c.id.as_str())
            .collect::<Vec<_>>();
        if !foreign.is_empty() {
            self.log(
                "WARN",
                &format!(
                    "Kept a never-started proxy container whose ownership this Hack home could not confirm ({}).",
                    foreign.join(", ")
                ),
            );
        }
    }

    /// Advice only. An unreadable listing never hides the setting to change.
    fn listening(&self, bind: Option<&str>) -> Option<Vec<String>> {
        if settings::var("HACK_HOST_PROBES_DISABLE")? == "1" {
            return None;
        }
        let mac = cfg!(target_os = "macos");
        let mut tool = if mac {
            let mut cmd = process::tool("lsof");
            cmd.args(["-nP", "-iTCP", "-sTCP:LISTEN"]);
            cmd
        } else {
            let mut cmd = process::tool("ss");
            cmd.arg("-Hltnp");
            cmd
        };
        let out = Task::capture_bounded(
            &mut tool,
            &[],
            self.signal,
            Duration::from_secs(3),
            1024 * 1024,
            16384,
        )
        .ok()?;
        if !out.status.success() {
            return None;
        }
        Some(conflicts(std::str::from_utf8(&out.stdout).ok()?, mac, bind))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row() -> Value {
        json!({"id":"a".repeat(64),"status":"created","started":NEVER,"error":"","project":PROJECT,
            "service":"caddy","oneoff":"False","dir":"/fixture/a/.hack/caddy"})
    }
    fn read(row: &Value) -> Option<Caddy> {
        caddy(row, &|dir| dir == "/fixture/a/.hack/caddy")
    }
    fn with(key: &str, value: Value) -> Value {
        let mut row = row();
        row[key] = value;
        row
    }

    #[test]
    fn only_a_never_started_service_of_this_home_can_be_removed() {
        assert!(read(&row()).is_some_and(|c| c.ours && c.unstarted));
        assert!(!read(&with("oneoff", Value::Null)).unwrap().ours);
        for (key, value) in [
            ("project", "other"),
            ("service", "coredns"),
            ("oneoff", "True"),
            ("oneoff", ""),
            ("oneoff", "true"),
            ("dir", "/fixture/b/.hack/caddy"),
            ("dir", ""),
        ] {
            assert!(!read(&with(key, json!(value))).unwrap().ours, "{key}");
        }
        for (key, value) in [
            ("status", "exited"),
            ("status", "running"),
            ("started", "2026-12-22T01:02:03Z"),
        ] {
            assert!(!read(&with(key, json!(value))).unwrap().unstarted, "{key}");
        }
        for (key, value) in [
            ("id", json!("a".repeat(12))),
            ("id", json!("A".repeat(64))),
            ("status", Value::Null),
            ("started", Value::Null),
            ("error", Value::Null),
        ] {
            assert!(read(&with(key, value)).is_none(), "{key}");
        }
    }

    #[test]
    fn only_recorded_publish_errors_blame_a_port() {
        for text in [
            "driver failed programming external connectivity on endpoint hack-dev-proxy-caddy-1: Bind for 0.0.0.0:443 failed: port is already allocated",
            "failed to set up container networking: failed to bind host port 0.0.0.0:443/tcp: address already in use",
            "Ports are not available: exposing port TCP 0.0.0.0:443",
            "listen tcp 192.0.2.9:443: bind: cannot assign requested address",
        ] {
            assert!(port(text), "{text}");
        }
        let found = |ours: bool, error: &str| Caddy {
            id: String::new(),
            ours,
            running: false,
            unstarted: true,
            error: error.into(),
        };
        let bind = "address already in use";
        assert_eq!(cause(None), Cause::Unknown);
        assert_eq!(cause(Some(&[])), Cause::Other);
        assert_eq!(cause(Some(&[found(true, "")])), Cause::Unknown);
        assert_eq!(
            cause(Some(&[found(true, "network hack-dev not found")])),
            Cause::Other
        );
        // Another home's error says nothing about this start.
        assert_eq!(cause(Some(&[found(false, bind)])), Cause::Unknown);
        assert_eq!(
            cause(Some(&[found(true, "no such image"), found(true, bind)])),
            Cause::Port
        );
    }

    #[test]
    fn the_generated_file_selects_the_reported_address() {
        for (line, expected) in [
            ("      - \"443:443\"", None),
            ("      - \"127.0.0.1:443:443\"", Some("127.0.0.1")),
            ("- \"[::1]:443:443\"", Some("::1")),
            ("- \"8443:443\"", None),
            ("services: {}", None),
        ] {
            let file = format!("ports:\n- \"80:80\"\n{line}\n");
            assert_eq!(published(&file), expected, "{line}");
        }
        let text = advice(Cause::Port, Some("\u{1b}[31m"), &[]);
        assert!(text.contains("(the configured address)"));
        assert!(advice(Cause::Unknown, None, &[]).contains("proxy.bind_address 127.0.0.1"));
        assert!(!advice(Cause::Other, None, &[]).contains("proxy.bind_address"));
    }

    #[test]
    fn listeners_conflict_only_on_the_published_ports_and_address() {
        let ss = "LISTEN 0 128 192.0.2.8:443 0.0.0.0:* users:((\"vpn\",pid=42,fd=4))\nLISTEN 0 128 [::]:80 [::]:*\nLISTEN 0 10 127.0.0.1:8443 0.0.0.0:* users:((\"other\",pid=16,fd=3))\nLISTEN 0 10 127.0.0.53%lo:443 0.0.0.0:*";
        let unknown = "an unknown process (run with sudo to see it)";
        assert_eq!(
            conflicts(ss, false, None),
            [
                "- 192.0.2.8:443 vpn (pid 42)".to_owned(),
                format!("- [::]:80 {unknown}"),
                format!("- 127.0.0.53:443 {unknown}"),
            ]
        );
        assert_eq!(
            conflicts(ss, false, Some("127.0.0.1")),
            [format!("- [::]:80 {unknown}")]
        );
        let lsof = "COMMAND PID USER FD TYPE DEVICE SIZE/OFF NODE NAME\nvpn 15 me 3u IPv4 0x0 0t0 TCP *:443 (LISTEN)\nweb 16 me 3u IPv6 0x0 0t0 TCP [::1]:80 (LISTEN)\nweb 17 me 3u IPv6 0x0 0t0 TCP [::1]:81 (LISTEN)";
        assert_eq!(
            conflicts(lsof, true, Some("::1")),
            ["- *:443 vpn (pid 15)", "- [::1]:80 web (pid 16)"]
        );
        assert_eq!(
            conflicts(lsof, true, Some("127.0.0.1")),
            ["- *:443 vpn (pid 15)"]
        );
        // A named listener wins, whatever Docker recorded.
        let text = advice(Cause::Other, None, &conflicts(ss, false, None));
        assert!(text.starts_with("The proxy cannot publish ports 80 and 443 on all interfaces"));
        assert!(text.contains("vpn (pid 42)"));
    }
}
