//! Only unprivileged resolver observations. Match the installed unit and
//! udev rule to the same templates used by global install.
use super::*;
use crate::compose::client::PROTOCOL;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
};

const ADDRESS: &str = "172.30.0.53";
const GATEWAY: &str = "172.30.0.1";
const UNIT: &str = "/etc/systemd/system/hack-dns@.service";
const RULE: &str = "/etc/udev/rules.d/90-hack-dns.rules";
const BRIDGE_MISSING: &str = "No host interface carries 172.30.0.1: the hack-dev network is down, or Docker runs in a VM (Docker Desktop) or rootless, where the host cannot route to its bridge";

struct Host<'a> {
    signal: &'a AtomicUsize,
    unreadable: Vec<String>,
}
fn missing(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}
impl Host<'_> {
    fn read(&mut self, path: &str) -> Option<String> {
        match file(Path::new(path)) {
            Ok(text) => Some(text),
            Err(e) if missing(&e) => None,
            Err(_) => {
                self.unreadable.push(format!("read {path}"));
                None
            }
        }
    }
    fn files(&mut self, path: &str) -> Vec<String> {
        let result = fs::read_dir(path).and_then(|entries| {
            entries
                .map(|entry| entry.map(|e| e.file_name().to_string_lossy().into_owned()))
                .filter(|n| {
                    n.as_ref().is_err() || n.as_ref().is_ok_and(|name| name.ends_with(".conf"))
                })
                .collect::<io::Result<Vec<_>>>()
        });
        match result {
            Ok(names) => names,
            Err(e) if missing(&e) => Vec::new(),
            Err(_) => {
                self.unreadable.push(format!("list {path}"));
                Vec::new()
            }
        }
    }
    fn probe(&mut self, program: &str, args: &[&str]) -> Option<String> {
        let result = Program::on_path(program).and_then(|p| {
            Task::capture(
                process::tool(p.to_str()?).args(args),
                &[],
                self.signal,
                Duration::from_secs(3),
            )
            .ok()
        });
        if let Some(output) = result {
            if output.status.success() {
                return String::from_utf8(output.stdout).ok();
            }
            if args.first() == Some(&"is-active")
                && !matches!(output.status.code(), Some(124 | 127) | None)
            {
                return None;
            }
        }
        self.unreadable
            .push(format!("{program} {}", args.join(" ")));
        None
    }

    fn network_manager(&mut self) -> bool {
        let dirs = [
            "/usr/lib/NetworkManager/conf.d",
            "/run/NetworkManager/conf.d",
            "/etc/NetworkManager/conf.d",
        ];
        let mut names = BTreeMap::new();
        for dir in dirs {
            for name in self.files(dir) {
                names.insert(name, dir);
            }
        }
        let mut mode = false;
        let mut main = false;
        for dir in dirs {
            let mut paths = vec![];
            if dir == dirs[2] {
                paths.push("/etc/NetworkManager/NetworkManager.conf".to_owned());
            }
            paths.extend(
                names
                    .iter()
                    .filter(|(_, owner)| **owner == dir)
                    .map(|(name, _)| format!("{dir}/{name}")),
            );
            for path in paths {
                for line in self.read(&path).unwrap_or_default().lines().map(str::trim) {
                    if let Some(section) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
                    {
                        main = section.trim().eq_ignore_ascii_case("main");
                    } else if main
                        && let Some((key, val)) = line.split_once('=')
                        && key.trim() == "dns"
                        && val.split_whitespace().count() == 1
                    {
                        mode = val.trim().eq_ignore_ascii_case("dnsmasq");
                    }
                }
            }
        }
        mode
    }
    fn forwarding(&mut self, domains: &[String]) -> bool {
        let dir = "/etc/NetworkManager/dnsmasq.d";
        let files = self.files(dir);
        let lines = files
            .iter()
            .filter_map(|name| self.read(&format!("{dir}/{name}")))
            .collect::<Vec<_>>()
            .join("\n");
        let set: BTreeSet<_> = lines.lines().map(str::trim).collect();
        domains
            .iter()
            .all(|name| set.contains(format!("server=/{name}/{ADDRESS}").as_str()))
    }
    fn link(&mut self) -> Option<String> {
        let raw = self.probe("ip", &["-j", "-4", "addr", "show"])?;
        let rows: Vec<Value> = serde_json::from_str(&raw).ok()?;
        rows.iter().find_map(|item| {
            item["addr_info"]
                .as_array()?
                .iter()
                .any(|a| a["family"] == "inet" && a["local"] == GATEWAY)
                .then(|| item["ifname"].as_str().map(String::from))
                .flatten()
        })
    }
    fn route(&mut self, link: &str, domains: &[String]) -> bool {
        let verbs = ["dns", "domain", "default-route", "dnssec", "dnsovertls"];
        let replies = thread::scope(|s| {
            let signal = self.signal;
            verbs
                .map(|verb| {
                    s.spawn(move || {
                        let mut reader = Host {
                            signal,
                            unreadable: Vec::new(),
                        };
                        let text = reader.probe("resolvectl", &[verb, "--", link])?;
                        let values = text
                            .lines()
                            .map(str::trim)
                            .find(|line| line.starts_with("Link "))?
                            .split_once("):")?
                            .1;
                        Some(
                            values
                                .split_whitespace()
                                .map(str::to_owned)
                                .collect::<BTreeSet<_>>(),
                        )
                    })
                })
                .map(|job| job.join().ok().flatten())
        });
        let mut valid = true;
        for (verb, reply) in verbs.iter().zip(replies) {
            let Some(reply) = reply.filter(|v| matches!(*verb, "dns" | "domain") || !v.is_empty())
            else {
                self.unreadable.push(format!("resolvectl {verb} -- {link}"));
                valid = false;
                continue;
            };
            let expected: BTreeSet<String> = match *verb {
                "dns" => [ADDRESS.into()].into(),
                "domain" => domains.iter().map(|name| format!("~{name}")).collect(),
                _ => ["no".into()].into(),
            };
            valid &= reply == expected;
        }
        valid
    }
}
fn uses_resolve(text: &str) -> bool {
    for row in text.lines() {
        let Some((key, value)) = row.split('#').next().unwrap_or_default().split_once(':') else {
            continue;
        };
        if key.trim() != "hosts" {
            continue;
        }
        for token in value.split_whitespace() {
            if token == "resolve" {
                return true;
            }
            if token == "dns"
                || (token.starts_with('[') && token.to_ascii_lowercase().contains("=return"))
            {
                return false;
            }
        }
    }
    false
}

fn detect(active: bool, resolv: &str, manager: bool) -> &'static str {
    let mut any = false;
    for row in resolv.lines() {
        let mut fields = row.split_whitespace();
        if fields.next() == Some("nameserver")
            && let Some(server) = fields.next()
        {
            any = true;
            if active && matches!(server, "127.0.0.53" | "127.0.0.54") {
                return "systemd-resolved-stub";
            }
        }
    }
    if manager {
        "networkmanager-dnsmasq"
    } else if active {
        "systemd-resolved"
    } else if any {
        "resolv-conf"
    } else {
        "none"
    }
}

fn quoted(domains: &[String]) -> String {
    domains
        .iter()
        .map(|domain| format!("\"~{domain}\""))
        .collect::<Vec<_>>()
        .join(" ")
}
fn forwards(domains: &[String]) -> Vec<String> {
    domains
        .iter()
        .map(|d| format!("  server=/{d}/{ADDRESS}"))
        .collect()
}

fn manual(kind: &str, domains: &[String]) -> Vec<String> {
    let intro = match kind {
        "networkmanager-dnsmasq" => {
            "NetworkManager runs dnsmasq for this host. Add /etc/NetworkManager/dnsmasq.d/hack.conf with:"
        }
        "none" => "No resolver configuration was found (/etc/resolv.conf has no nameserver).",
        "systemd-resolved" => {
            "systemd-resolved is running, but /etc/resolv.conf does not point at its stub and /etc/nsswitch.conf does not reach its `resolve` module, so lookups bypass it and Hack's route has no effect."
        }
        _ => {
            "This host sends every lookup straight to the nameservers in /etc/resolv.conf, which cannot route by suffix."
        }
    };
    let mut lines = vec![intro.to_owned()];
    if kind == "networkmanager-dnsmasq" {
        lines.extend(forwards(domains));
        lines.extend([
            "Then reload NetworkManager:".to_owned(),
            "  sudo systemctl reload NetworkManager".to_owned(),
        ]);
    } else {
        lines.push("Hack does not change this host's resolver. To use Hack's names, have the resolver you run forward these suffixes to Hack's CoreDNS, for example as dnsmasq lines:".into());
        lines.extend(forwards(domains));
        lines.push("Switching this host's resolver is a separate decision with its own risks; see docs/guides/linux-setup.md (Switching resolvers).".into());
    }
    lines
}
pub(in crate::compose::global) fn supported(link: &str) -> bool {
    !link.is_empty()
        && link.len() <= 15
        && !link.starts_with(['-', '.'])
        && link
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
}

fn resolved(
    host: &mut Host<'_>,
    link: Option<&str>,
    domains: &[String],
    bypass: bool,
    description: &str,
) -> Value {
    let version = host.probe("systemctl", &["--version"]).and_then(|text| {
        text.strip_prefix("systemd ")?
            .split(|c: char| !c.is_ascii_digit())
            .next()?
            .parse::<u32>()
            .ok()
    });
    if let Some(n) = version.filter(|v| *v < 240) {
        let mut fix = vec![
            "Upgrade systemd, or route the suffixes another way, for example a local dnsmasq with:"
                .to_owned(),
        ];
        fix.extend(forwards(domains));
        return json!({"state":"manual","code":"linux_dns_systemd_too_old","message":format!("systemd {n} is older than 240; its resolvectl cannot set a routing-only link"),"fix":fix});
    }
    if let Some(name) = link.filter(|s| !supported(s)) {
        let safe = format!("'{}'", name.replace('\'', "'\\''"));
        return json!({"state":"manual","code":"linux_dns_interface_unsupported","message":format!("Hack's bridge has a name Hack does not configure automatically ({})",json!(name)),
        "fix":[
            format!("Hack configures only interface names made of letters, digits, _, . and - (not starting with - or .); set the route by hand (it lasts until {name} is recreated):"),
            format!("  sudo resolvectl dns -- {safe} {ADDRESS}"),
            format!("  sudo resolvectl domain -- {safe} {}",quoted(domains)),
            format!("  sudo resolvectl default-route -- {safe} no"),
            format!("  sudo resolvectl dnssec -- {safe} no"),
            format!("  sudo resolvectl dnsovertls -- {safe} no")
        ]});
    }
    let unit = host.read(UNIT);
    let rule = host.read(RULE);
    if unit.is_none() && rule.is_none() {
        if link.is_none() {
            return json!({"state":"bridge_missing","code":"linux_dns_bridge_missing","message":BRIDGE_MISSING,"fix":["hack global up, then hack global install (Docker Desktop and rootless Docker cannot use this route)"]});
        }
        return json!({"state":"missing","code":"linux_dns_route_missing","message":format!("No Hack DNS route for {description}"),"fix":["hack global install"]});
    }
    if unit.as_deref()
        != Some(
            PROTOCOL
                .linux_dns_unit
                .replace("\"~route.invalid\"", &quoted(domains))
                .as_str(),
        )
        || rule.as_deref() != Some(PROTOCOL.linux_dns_rule.as_str())
    {
        return json!({"state":"stale","code":"linux_dns_route_stale","message":format!("{UNIT} or {RULE} is missing or differs from the expected route for {description}"),"fix":["hack global install"]});
    }
    let Some(name) = link else {
        return json!({"state":"bridge_missing","code":"linux_dns_bridge_missing","message":BRIDGE_MISSING,"fix":["hack global up"]});
    };
    if !host.route(name, domains) {
        return json!({"state":"not_applied","code":"linux_dns_route_not_applied","message":format!("{name} does not carry exactly Hack's DNS route (CoreDNS only, Hack's suffixes only, default-route, DNSSEC and DNS-over-TLS off)"),"fix":["hack global install"]});
    }
    let unit_name = format!("hack-dns@{name}.service");
    let args = ["show", "-p", "NeedDaemonReload", "--", &unit_name];
    let reply = host.probe("systemctl", &args);
    let loaded = reply.as_ref().and_then(|s| {
        s.lines().find_map(|line| match line {
            "NeedDaemonReload=no" => Some(true),
            "NeedDaemonReload=yes" => Some(false),
            _ => None,
        })
    });
    if loaded != Some(true) {
        if reply.is_some() && loaded.is_none() {
            host.unreadable
                .push(format!("systemctl {}", args.join(" ")));
        }
        return json!({"state":"not_applied","code":"linux_dns_reload_pending","message":format!("systemd has not loaded the current {UNIT} (reload pending or unknown)"),"fix":["hack global install"]});
    }
    if bypass {
        return json!({"state":"manual","code":"linux_dns_resolved_bypassed","message":format!("{name} routes {description}, but lookups bypass systemd-resolved"),"fix":manual("systemd-resolved",domains)});
    }
    json!({"state":"configured","code":null,"message":format!("{name} routes {description}"),"fix":[]})
}

pub(super) fn inspect(domains: &[String], signal: &AtomicUsize) -> Value {
    let mut host = Host {
        signal,
        unreadable: Vec::new(),
    };
    let active = host
        .probe("systemctl", &["is-active", "systemd-resolved"])
        .is_some_and(|v| v.trim() == "active");
    let resolv = host.read("/etc/resolv.conf").unwrap_or_default();
    let nss = host.read("/etc/nsswitch.conf").unwrap_or_default();
    let kind = detect(active, &resolv, host.network_manager());
    let link = host.link();
    let description = domains
        .iter()
        .map(|d| format!("*.{d}"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut result = match kind {
        "systemd-resolved" | "systemd-resolved-stub" => resolved(
            &mut host,
            link.as_deref(),
            domains,
            kind == "systemd-resolved" && !uses_resolve(&nss),
            &description,
        ),
        "networkmanager-dnsmasq" if host.forwarding(domains) => {
            json!({"state":"configured","code":null,"message":format!("NetworkManager dnsmasq routes {description}"),"fix":[]})
        }
        _ => {
            json!({"state":"manual","code":"linux_dns_resolver_manual","message":format!("Hack configures DNS only through systemd-resolved; this host uses {kind}"),"fix":manual(kind,domains)})
        }
    };
    result["platform"] = json!(PLATFORM);
    result["resolver"] = json!(kind);
    result["link"] = json!(link);
    result["ok"] = if result["state"] == "configured" {
        json!(true)
    } else if result["state"] == "manual" || !host.unreadable.is_empty() {
        json!(UNKNOWN)
    } else {
        json!(false)
    };
    result["unreadable"] = json!(host.unreadable);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resolver_precedence_and_route_arguments() {
        assert_eq!(
            detect(true, "nameserver 127.0.0.54", true),
            "systemd-resolved-stub"
        );
        assert_eq!(
            detect(true, "nameserver 192.0.2.1", true),
            "networkmanager-dnsmasq"
        );
        assert_eq!(detect(false, "nameserver 127.0.0.53", false), "resolv-conf");
        assert!(!uses_resolve("hosts: files [NOTFOUND=return] resolve"));
        assert!(!uses_resolve("hosts: dns resolve"));
        assert!(uses_resolve("hosts: files resolve [!UNAVAIL=return] dns"));
        assert!(supported("br-0.docker"));
        assert!(!supported("-option"));
        assert!(PROTOCOL.linux_dns_unit.contains("\"~route.invalid\""));
        assert!(PROTOCOL.linux_dns_rule.contains("hack-dns@%k.service"));
    }
}
