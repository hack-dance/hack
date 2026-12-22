//! The built-in suffix is never a custom claim. Inspect the existing
//! repair receipt, relay and files in order, without creating a lock.
use super::*;
use std::{
    collections::BTreeMap,
    net::{SocketAddr, TcpStream},
};

const PREFIX: &str = "address=/.hack.local/";
const LOOPBACK: &str = "127.0.0.1";
const RELAY_LINE: &str = "address=/.hack.local/127.0.0.1";
const RESOLVER: &str = "/etc/resolver/hack.local";
const RESOLVER_LINE: &str = "nameserver 127.0.0.1";
const REPAIR: &str = "hack doctor --fix";
const ROLLBACK: &str = "hack global dns deactivate --domain hack.local";
const UNREADABLE: &str = "The dnsmasq configuration, an included .conf file or the resolver is not a bounded, unlinked regular UTF-8 file (for example a symlink or invalid UTF-8); refusing to change it.";
const TARGETS: [&str; 3] = [LOOPBACK, "172.30.0.2", "::1"];

fn printable(value: &str) -> String {
    value
        .chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}
fn numeric(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit())
}
fn valid(doc: &Value) -> bool {
    let text = |k: &str| doc[k].as_str().unwrap_or_default();
    let nonempty = |k| (1..4096).contains(&text(k).len());
    let digest = |k| {
        text(k).len() == 64
            && text(k)
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    };
    let path =
        |k| nonempty(k) && text(k).starts_with('/') && !text(k).chars().any(char::is_control);
    doc["version"] == 1
        && doc["kind"] == "hack-local-route-repair"
        && doc["domain"] == RELAY
        && matches!(
            text("state"),
            "pending" | "applied" | "rolled-back" | "released"
        )
        && path("dnsmasqPath")
        && path("resolverPath")
        && text("oldLine")
            .strip_prefix(PREFIX)
            .is_some_and(|v| TARGETS.contains(&v))
        && text("newLine") == RELAY_LINE
        && digest("beforeSha256")
        && digest("afterSha256")
        && matches!(text("resolverAction"), "keep" | "create")
        && digest("resolverSha256")
        && (doc.get("resolverIdentity") == Some(&Value::Null)
            || text("resolverIdentity")
                .split_once(':')
                .is_some_and(|(a, b)| numeric(a) && numeric(b)))
        && doc["relayPort"]
            .as_u64()
            .is_some_and(|n| (1..=65535).contains(&n))
        && nonempty("createdAt")
        && nonempty("updatedAt")
}
fn receipt(raw: Option<&str>) -> Result<Option<String>, &'static str> {
    let Some(raw) = raw else { return Ok(None) };
    let parsed: Value =
        serde_json::from_str(raw).map_err(|_| "hack.local repair receipt is not valid JSON")?;
    if !valid(&parsed) {
        return Err("hack.local repair receipt has an unexpected shape");
    }
    Ok(parsed["state"].as_str().map(str::to_owned))
}
fn claims(line: &str) -> bool {
    let Some((_, body)) = line.split('#').next().unwrap_or_default().split_once('=') else {
        return false;
    };
    body.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '.'))
        .flat_map(|s| s.split(".."))
        .any(|s| {
            let s = s.trim_matches('.').to_ascii_lowercase();
            s == RELAY || s.ends_with(".hack.local")
        })
}
fn reachable(ip: &str, port: u16) -> bool {
    ip.parse().is_ok_and(|addr| {
        TcpStream::connect_timeout(&SocketAddr::new(addr, port), Duration::from_millis(1500))
            .is_ok()
    })
}
struct Files {
    main: Option<String>,
    includes: BTreeMap<String, String>,
    resolver: Option<String>,
}
struct Info {
    etc: PathBuf,
    report: Value,
}
impl Info {
    fn new(etc: PathBuf, path: &Path, state: Option<&str>) -> Self {
        let report = json!({"dnsmasqPath":etc.join("dnsmasq.conf"),"resolverPath":RESOLVER,"receiptPath":path,"receiptState":state});
        Self { etc, report }
    }
    fn refused(mut self, reason: &str, detail: &str) -> Self {
        self.report["status"] = json!("refused");
        self.report["reason"] = json!(reason);
        self.report["detail"] = json!(printable(detail));
        if reason == "pending-receipt" {
            self.report["command"] = json!(ROLLBACK);
        }
        self
    }
    fn read(&self) -> Option<Files> {
        let dir = self.etc.join("dnsmasq.d");
        Some(Files {
            main: inspect::read(&self.etc.join("dnsmasq.conf")).ok()?,
            includes: if inputs::absent(&dir) {
                BTreeMap::new()
            } else {
                inspect::directory(&dir, true).ok()?
            },
            resolver: inspect::read(Path::new(RESOLVER)).ok()?,
        })
    }
    fn analyze(mut self, port: u16, files: Files, probe: impl FnOnce(&str, u16) -> bool) -> Self {
        let Some(main) = files.main else {
            return self.refused(
                "dnsmasq-config-missing",
                "The dnsmasq configuration does not exist.",
            );
        };
        let dir = self.etc.join("dnsmasq.d");
        let expected = format!("{},*.conf", dir.display());
        for (path, value) in std::iter::once((self.etc.join("dnsmasq.conf"), &main)).chain(
            files
                .includes
                .iter()
                .map(|(name, text)| (dir.join(name), text)),
        ) {
            if let Some((line, key)) = custom::source(value, &expected) {
                return self.refused("uninspected-config-source",&format!("{} line {line} uses {key}, which loads DNS data Hack did not inspect; refusing to change the hack.local route.",path.display()));
            }
        }
        if let Some((name, _)) = files
            .includes
            .iter()
            .find(|(_, text)| text.lines().any(claims))
        {
            return self.refused(
                "unmanaged-line",
                &format!(
                    "{} also claims .hack.local; Hack manages only the main configuration line.",
                    dir.join(name).display()
                ),
            );
        }
        let mut entries = main.lines().enumerate().filter(|(_, text)| claims(text));
        let Some((index, line)) = entries.next() else {
            return self.refused(
                "no-managed-line",
                "No address=/.hack.local/<target> line exists; the native repair never adds one.",
            );
        };
        let count = 1 + entries.count();
        if count > 1 {
            return self.refused("unmanaged-line",&format!("{count} lines claim .hack.local; only a single Hack-managed line can be rewritten."));
        }
        let n = index + 1;
        let target = line.strip_prefix(PREFIX).unwrap_or_default();
        if target.is_empty()
            || !target
                .bytes()
                .all(|c| c.is_ascii_hexdigit() || matches!(c, b'.' | b':'))
        {
            return self.refused("unmanaged-line",&format!("Line {n} claims .hack.local but is not in the Hack-managed address=/.hack.local/<address> form."));
        }
        if !TARGETS.contains(&target) {
            return self.refused("foreign-target",&format!("Line {n} routes .hack.local to an address Hack never wrote; refusing to replace it."));
        }
        let action=match files.resolver.as_deref(){
            None=>"create",Some(text) if text.trim()==RESOLVER_LINE=>"keep",
            Some(_)=>return self.refused("foreign-resolver","/etc/resolver/hack.local exists with content Hack did not write; refusing to change it."),
        };
        if target != LOOPBACK && probe(target, 443) {
            return self.refused("old-target-live",&format!("{target}:443 still answers (Docker Caddy may be running); refusing to break the live route."));
        }
        self.report["relayPort"] = json!(port);
        if target == LOOPBACK && action == "keep" {
            self.report["status"] = json!("current");
            if self.report["receiptState"] == "applied" {
                self.report["command"] = json!(ROLLBACK);
            }
        } else {
            self.report["status"] = json!("repairable");
            self.report["oldLine"] = json!(line);
            self.report["newLine"] = json!(RELAY_LINE);
            self.report["resolverAction"] = json!(action);
            self.report["command"] = json!(REPAIR);
        }
        self
    }
    fn describe(&self) -> String {
        let data = &self.report;
        let get = |key: &str| data[key].as_str().unwrap_or_default();
        let line = match get("status") {
            "current" => {
                let suffix = if get("receiptState") == "applied" {
                    format!(" Undo the native repair with: {ROLLBACK}")
                } else {
                    String::new()
                };
                format!(
                    "*.hack.local routes to the native relay on 127.0.0.1:{}.{suffix}",
                    data["relayPort"]
                )
            }
            "repairable" => {
                let mut edits = Vec::new();
                if get("oldLine") != RELAY_LINE {
                    edits.push(format!(
                        "rewrite \"{}\" to \"{RELAY_LINE}\" in {}",
                        get("oldLine"),
                        get("dnsmasqPath")
                    ));
                }
                if get("resolverAction") == "create" {
                    edits.push(format!("create {RESOLVER} with \"{RESOLVER_LINE}\""));
                }
                format!("Proposed: {}. Apply with: {REPAIR}", edits.join(" and "))
            }
            _ => format!("Not repairable ({}): {}", get("reason"), get("detail")),
        };

        printable(&line)
    }
    fn show(self, machine: bool) -> io::Result<ExitCode> {
        if machine {
            output::text(&json!({"ok":true,"data":self.report}).to_string())?;
        } else {
            output::diagnostic(&self.describe());
        }
        Ok(ExitCode::SUCCESS)
    }
}
fn inspect_route(
    home: &Path,
    path: &Path,
    state: Result<Option<String>, &'static str>,
    signal: &AtomicUsize,
    selected: impl FnOnce() -> Option<PathBuf>,
) -> Option<Info> {
    let invalid = |why: &str| format!("{why}; refusing to infer ownership of {}.", path.display());
    let info = Info::new(
        inspect::brew(signal).join("etc"),
        path,
        state.as_ref().ok().and_then(|s| s.as_deref()),
    );
    let result=match state{
        Err(why)=>info.refused("invalid-receipt",&invalid(why)),
        Ok(Some(s)) if s=="pending"=>info.refused("pending-receipt",&format!("An interrupted hack.local repair left a pending receipt. Run {ROLLBACK} to restore the recorded earlier line, or, if dnsmasq.conf changed since, to release the receipt without writing.")),
        _=>{
            let selected=selected()?;
            match native::https::verified_relay(home,&selected)?.filter(|port|reachable(LOOPBACK,*port)){
                None=>info.refused("relay-not-verified","No verified native HTTPS relay is listening on 127.0.0.1; start a native project before repairing *.hack.local."),
                Some(port)=>match info.read(){
                    None=>info.refused("unreadable-config",UNREADABLE),
                    Some(files)=>info.analyze(port,files,reachable),
                }
            }
        }
    };

    Some(result)
}

pub(crate) fn doctor(
    home: &Path,
    binary: &Path,
    signal: &AtomicUsize,
) -> Option<Result<(Value, String), String>> {
    let path = home.join("native-dns/hack-local-route.json");
    let raw = match inspect::read(&path) {
        Ok(raw) => raw,
        Err(msg) => return Some(Err(printable(&msg))),
    };
    if crate::host::Program::on_path("brew").is_none() {
        return raw.map(|_|Err("This native home has a saved hack.local DNS repair receipt. Make Homebrew available on PATH and run doctor again to inspect it.".to_owned()));
    }
    let Some(result) = inspect_route(home, &path, receipt(raw.as_deref()), signal, || {
        Some(binary.to_owned())
    }) else {
        return Some(Err("Could not verify the saved native HTTPS owner.".into()));
    };
    let line = result.describe();
    Some(Ok((result.report, line)))
}

pub(super) fn run(
    home: &Path,
    exe: &Path,
    rollback: bool,
    machine: bool,
    signal: &AtomicUsize,
) -> Option<io::Result<ExitCode>> {
    let path = home.join("native-dns/hack-local-route.json");
    let raw = match inspect::read(&path) {
        Ok(raw) => raw,
        Err(msg) => return Some(error(machine, &msg)),
    };
    let state = receipt(raw.as_deref());
    let invalid = |why: &str| format!("{why}; refusing to infer ownership of {}.", path.display());
    if rollback {
        let (code, detail) = match state {
            Ok(Some(s)) if s == "pending" || s == "applied" => return None,
            Ok(_) => (
                "no-receipt",
                format!(
                    "No applied or interrupted hack.local repair is recorded at {}; nothing to roll back.",
                    path.display()
                ),
            ),
            Err(why) => ("invalid-receipt", invalid(why)),
        };
        output::diagnostic(&printable(&format!(
            "ERROR: hack.local rollback refused ({code}): {detail}"
        )));
        return Some(Ok(ExitCode::FAILURE));
    }
    let result = inspect_route(home, &path, state, signal, || {
        native::observation_binary(exe)
    })?;
    Some(match interrupted_exit(signal) {
        Some(code) => Ok(code),
        None => result.show(machine),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn files() -> Files {
        Files {
            main: Some("address=/.hack.local/172.30.0.2\n".into()),
            includes: BTreeMap::new(),
            resolver: None,
        }
    }
    fn info() -> Info {
        Info::new(
            "/brew/etc".into(),
            Path::new("/private/receipt.json"),
            Some("applied"),
        )
    }
    #[test]
    fn only_one_exact_former_target_may_be_considered() {
        let repair = info().analyze(443, files(), |ip, port| {
            assert_eq!(ip, "172.30.0.2");
            assert_eq!(port, 443);
            false
        });
        assert_eq!(repair.report["status"], "repairable");
        assert_eq!(repair.report["resolverAction"], "create");
        assert_eq!(repair.report["newLine"], RELAY_LINE);
        assert_eq!(
            info().analyze(443, files(), |_, _| true).report["reason"],
            "old-target-live"
        );
        for (line, reason) in [
            ("# ignored", "no-managed-line"),
            ("address=/.hack.local/192.0.2.1", "foreign-target"),
            ("address=/.hack.local/127.0.0.1 # custom", "unmanaged-line"),
            ("server=/x.hack.local/127.0.0.1", "unmanaged-line"),
            (
                "address=/.hack.local/::1\naddress=/.hack.local/127.0.0.1",
                "unmanaged-line",
            ),
            ("conf-file=/example", "uninspected-config-source"),
        ] {
            let mut f = files();
            f.main = Some(line.into());
            let r = info().analyze(443, f, |_, _| panic!("must not connect"));
            assert_eq!(r.report["reason"], reason);
        }
    }
    #[test]
    fn owned_resolver_and_relay_report_the_existing_undo_command() {
        let mut f = files();
        f.main = Some(format!("{RELAY_LINE}\r\n"));
        f.resolver = Some(format!("{RESOLVER_LINE}\n"));
        let r = info().analyze(8443, f, |_, _| panic!("already loopback"));
        assert_eq!(r.report["command"], ROLLBACK);
        assert_eq!(r.report["relayPort"], 8443);
        let mut f = files();
        f.resolver = Some("nameserver 192.0.2.1".into());
        assert_eq!(
            info().analyze(443, f, |_, _| panic!()).report["reason"],
            "foreign-resolver"
        );
        let mut f = files();
        f.includes.insert(
            "other.conf".into(),
            "server=/custom.hack.local/127.0.0.1".into(),
        );
        assert_eq!(
            info().analyze(443, f, |_, _| panic!()).report["reason"],
            "unmanaged-line"
        );
    }
    #[test]
    fn receipt_does_not_infer_missing_or_unsafe_fields() {
        assert!(receipt(None).unwrap().is_none());
        let h = "a".repeat(64);
        let mut r = json!({"version":1,"kind":"hack-local-route-repair","domain":RELAY,"state":"pending","dnsmasqPath":"/example","resolverPath":RESOLVER,"oldLine":"address=/.hack.local/::1","newLine":RELAY_LINE,"beforeSha256":h,"afterSha256":h,"resolverAction":"create","resolverSha256":h,"resolverIdentity":null,"relayPort":443,"createdAt":"time","updatedAt":"time"});
        assert!(valid(&r));
        for name in r.as_object().unwrap().keys() {
            let mut removed = r.clone();
            removed.as_object_mut().unwrap().remove(name);
            assert!(!valid(&removed), "{name}");
        }
        r["dnsmasqPath"] = json!("/redirect\nanother");
        assert!(!valid(&r));
    }
}
