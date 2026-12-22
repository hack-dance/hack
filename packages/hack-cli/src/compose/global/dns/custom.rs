//! A preview may only claim one suffix. Check every source named by
//! dnsmasq, both output files and the receipt before describing it as active.
use super::*;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
const RESOLVER: &str = "nameserver 127.0.0.1\n";
const PARENT: &str = "address=/.hack.gy/";
type Files = BTreeMap<String, String>;
pub(super) struct Snapshot {
    pub etc: String,
    pub main: String,
    pub includes: Files,
    pub resolvers: Files,
    pub hosts: String,
    pub args: Vec<String>,
    pub receipt: Option<Value>,
}
#[derive(Debug)]
pub(super) struct Plan {
    pub active: bool,
    pub has_receipt: bool,
    data: Value,
}
impl Plan {
    pub fn show(&self, machine: bool) -> io::Result<ExitCode> {
        let s = &self.data;
        if machine {
            output::text(&json!({"ok":true,"data":s}).to_string())?;
        } else {
            let get = |k: &str| s[k].as_str().unwrap_or_default();
            let mut lines = vec![
                format!("Native DNS {} for *.{}", get("status"), get("domain")),
                format!("dnsmasq: {}", get("dnsmasqPath")),
                format!(
                    "include: {} (loaded by running dnsmasq {})",
                    get("includeDir"),
                    get("includeLoadedBy")
                ),
                format!("resolver: {}", get("resolverPath")),
                format!("private receipt: {}", get("receiptPath")),
            ];
            lines.extend(
                s["activation"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned),
            );
            output::diagnostic(&lines.join("\n"));
        }
        Ok(ExitCode::SUCCESS)
    }
}
fn digest(value: &str) -> String {
    format!(
        "{:x}",
        hack_runtime_core::Hex(Sha256::digest(value.as_bytes()))
    )
}
fn overlaps(a: &str, b: &str) -> bool {
    fn under(a: &str, b: &str) -> bool {
        a.strip_suffix(b)
            .is_some_and(|p| p.is_empty() || p.ends_with('.'))
    }
    under(a, b) || under(b, a)
}
fn file<'a>(files: &'a Files, key: &str) -> Result<Option<&'a str>, String> {
    for (name, text) in files {
        if key.eq_ignore_ascii_case(name) {
            if name != key {
                return Err("a managed output path has a case-variant collision".into());
            }
            return Ok(Some(text));
        }
    }
    Ok(None)
}
fn option<'a>(arg: &'a str, next: Option<&'a str>, short: &str, long: &str) -> Option<&'a str> {
    if arg == short || arg == long {
        return Some(next.unwrap_or_default());
    }
    arg.strip_prefix(short)
        .or_else(|| arg.strip_prefix(long)?.strip_prefix('='))
}

pub(super) fn source(text: &str, included: &str) -> Option<(usize, String)> {
    text.lines().enumerate().find_map(|(idx, line)| {
        let s = line.trim();
        if s.starts_with('#') {
            return None;
        }
        let (name, value) = s.split_once('=').unwrap_or((s, ""));
        let name = name.trim().to_ascii_lowercase();
        let unknown = match name.as_str() {
            "conf-dir" => value.trim() != included,
            "conf-file" | "conf-script" | "addn-hosts" | "hostsdir" | "servers-file" => true,
            _ => false,
        };
        unknown.then_some((idx + 1, name))
    })
}
fn uninspected(text: &str, included: &str) -> bool {
    source(text, included).is_some()
}
fn check_claims(text: &str, domain: &str, owned: bool, parent: bool) -> Result<(), String> {
    for line in text.lines().map(str::trim).filter(|s| !s.starts_with('#')) {
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        if matches!(
            name.trim().to_ascii_lowercase().as_str(),
            "conf-dir"
                | "conf-file"
                | "log-facility"
                | "pid-file"
                | "resolv-file"
                | "dhcp-hostsfile"
                | "addn-hosts"
        ) {
            continue;
        }
        let value = value.split('#').next().unwrap_or_default();
        for token in value.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '.'))) {
            for part in token.split("..") {
                let name = part.trim_matches('.').to_ascii_lowercase();
                if !name.contains('.')
                    || name.bytes().all(|c| c == b'.' || c.is_ascii_digit())
                    || !overlaps(&name, domain)
                {
                    continue;
                }
                if owned && name == domain
                    || parent && name == "hack.gy" && line.starts_with(PARENT)
                {
                    continue;
                }
                return Err("a foreign or overlapping dnsmasq claim exists".into());
            }
        }
    }
    Ok(())
}
impl Snapshot {
    fn missing(&self, domain: &str, dir: &str) -> String {
        let file = format!("{}/dnsmasq.conf", self.etc);
        let arg = format!("-7 {dir},*.conf");
        let next = format!(
            "Next: restart dnsmasq through its Homebrew service, which passes {arg} (sudo brew services restart dnsmasq), then rerun hack global dns preview --domain {domain}."
        );
        let mut comment = None;
        for (index, line) in self.main.lines().map(str::trim).enumerate() {
            let Some((key, value)) = line.trim_start_matches('#').trim().split_once('=') else {
                continue;
            };
            if !key.trim().eq_ignore_ascii_case("conf-dir")
                || value
                    .split(',')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .trim_end_matches('/')
                    != dir
            {
                continue;
            }
            let n = index + 1;
            if !line.starts_with('#') {
                return format!(
                    "running dnsmasq was not started with {arg}; {file} line {n} names the include directory, but native activation restarts dnsmasq only through its Homebrew service job. {next}"
                );
            }
            comment.get_or_insert(n);
        }
        let detail = comment
            .map(|n| format!("{file} line {n} has its conf-dir commented out"))
            .unwrap_or_else(|| format!("{file} has no conf-dir line for it"));
        format!(
            "running dnsmasq does not load the managed include directory {dir}: the process has no {arg} argument and {detail}. {next}"
        )
    }
    fn include(&self, domain: &str, dir: &str) -> Result<String, String> {
        let expected = format!("{dir},*.conf");
        let main = format!("{}/dnsmasq.conf", self.etc);
        let mut proof = None;
        let mut unexpected = None;
        for (index, arg) in self.args.iter().enumerate() {
            let next = self.args.get(index + 1).map(String::as_str);
            if [
                "-H",
                "--addn-hosts",
                "--hostsdir",
                "--conf-script",
                "--servers-file",
            ]
            .iter()
            .any(|key| arg.starts_with(key))
            {
                unexpected.get_or_insert("an uninspected dnsmasq hosts source is active");
            }
            if let Some(value) = option(arg, next, "-7", "--conf-dir") {
                if value != expected {
                    unexpected.get_or_insert("an uninspected dnsmasq include directory is active");
                } else {
                    proof.get_or_insert_with(|| {
                        if arg == "-7" || arg == "--conf-dir" {
                            format!("{arg} {value}")
                        } else {
                            arg.clone()
                        }
                    });
                }
            }
            if option(arg, next, "-C", "--conf-file").is_some_and(|s| s != main) {
                unexpected.get_or_insert("an uninspected dnsmasq main configuration is active");
            }
        }
        let argument = proof.ok_or_else(|| self.missing(domain, dir))?;
        if let Some(reason) = unexpected {
            return Err(reason.into());
        }
        if uninspected(&self.main, &expected) {
            return Err("the main configuration loads uninspected DNS files".into());
        }
        if self
            .includes
            .values()
            .any(|text| uninspected(text, &expected))
        {
            return Err("an included configuration loads uninspected DNS files".into());
        }
        Ok(argument)
    }
    fn parent(&self, domain: &str) -> Result<bool, String> {
        if domain.ends_with(".hack") || domain.ends_with(".hack.local") {
            return Err("custom domains cannot nest beneath this built-in root".into());
        }
        if !domain.ends_with(".hack.gy") {
            return Ok(false);
        }
        let mut targets = self
            .main
            .lines()
            .filter_map(|s| s.trim().strip_prefix(PARENT));
        if !matches!(targets.next(), Some("127.0.0.1" | "::1" | "172.30.0.2"))
            || targets.next().is_some()
        {
            return Err("the built-in hack.gy parent dnsmasq claim is missing or ambiguous".into());
        }
        if !self
            .resolvers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("hack.gy") && v == RESOLVER)
        {
            return Err(
                "the built-in hack.gy parent resolver claim is missing or unexpected".into(),
            );
        }
        Ok(true)
    }
    fn claims(&self, domain: &str, name: &str, body: &str, parent: bool) -> Result<(), String> {
        check_claims(&self.main, domain, false, parent)?;
        for (key, text) in &self.includes {
            check_claims(text, domain, key == name && text == body, false)?;
        }
        for (key, text) in &self.resolvers {
            let claim = key.to_ascii_lowercase();
            if overlaps(&claim, domain)
                && !(key == domain && text == RESOLVER || parent && claim == "hack.gy")
            {
                return Err("a foreign or overlapping resolver claim exists".into());
            }
        }
        for line in self.hosts.lines() {
            let row = line.split('#').next().unwrap_or_default();
            for host in row.split_whitespace().skip(1) {
                let value = host.trim_end_matches('.').to_ascii_lowercase();
                if value == domain || value.ends_with(&format!(".{domain}")) {
                    return Err("a hosts-file claim exists inside the selected suffix".into());
                }
            }
        }
        Ok(())
    }
    pub fn plan(&self, domain: &str, receipt_path: &str) -> Result<Plan, String> {
        if BUILTINS.contains(&domain)
            || !config::domain(domain)
            || domain != domain.to_ascii_lowercase()
        {
            return Err("the selected suffix must be a canonical custom domain".into());
        }
        let dir = format!("{}/dnsmasq.d", self.etc);
        let proof = self.include(domain, &dir)?;
        let parent = self.parent(domain)?;
        let name = format!("hack-native-{domain}.conf");
        if name.len() > 255 {
            return Err(
                "the managed dnsmasq filename exceeds the filesystem component limit".into(),
            );
        }
        let path = format!("{dir}/{name}");
        let resolver = format!("/etc/resolver/{domain}");
        let body = format!("address=/.{domain}/127.0.0.1\n");
        let included = file(&self.includes, &name)?;
        let resolved = file(&self.resolvers, domain)?;
        self.claims(domain, &name, &body, parent)?;
        let active = included.is_some();
        if active != resolved.is_some() || active && self.receipt.is_none() {
            return Err("partial or unowned managed DNS files require explicit recovery".into());
        }
        if let Some(receipt) = &self.receipt {
            let status = if active { "active" } else { "inactive" };
            let expected = json!({"version":1,"state":status,"domain":domain,"dnsmasqPath":path,"resolverPath":resolver,"dnsmasqSha256":digest(&body),"resolverSha256":digest(RESOLVER)});
            if expected
                .as_object()
                .expect("receipt fields")
                .iter()
                .any(|(k, v)| receipt.get(k) != Some(v))
                || active && (included != Some(&body) || resolved != Some(RESOLVER))
            {
                return Err(
                    "the private DNS receipt or managed files do not match an active claim".into(),
                );
            }
        }
        let activation = if active {
            vec![]
        } else {
            vec![
                "Persist the pending receipt in private state".to_owned(),
                format!("Atomically write {path}"),
                format!("Atomically write {resolver} with privileged authorization"),
                "Restart dnsmasq and flush the host DNS cache".to_owned(),
                "Verify live resolution through the selected suffix".to_owned(),
                "Persist the active receipt in private state".to_owned(),
            ]
        };
        let status = if active { "active" } else { "available" };
        let data = json!({"domain":domain,"status":status,"dnsmasqPath":path,"resolverPath":resolver,"receiptPath":receipt_path,"address":"127.0.0.1","includeDir":dir,"includeLoadedBy":proof,"activation":activation});
        Ok(Plan {
            data,
            active,
            has_receipt: self.receipt.is_some(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const DOMAIN: &str = "api.hack.gy";
    const NAME: &str = "hack-native-api.hack.gy.conf";
    const CONFIG: &str = "address=/.api.hack.gy/127.0.0.1\n";
    fn fixture() -> Snapshot {
        Snapshot {
            etc: "/brew/etc".into(),
            main: "address=/.hack.gy/172.30.0.2\n".into(),
            includes: Files::new(),
            resolvers: Files::from([("hack.gy".into(), RESOLVER.into())]),
            hosts: "127.0.0.1 localhost\n".into(),
            args: vec![
                "dnsmasq".into(),
                "-7".into(),
                "/brew/etc/dnsmasq.d,*.conf".into(),
            ],
            receipt: None,
        }
    }
    fn plan(s: &Snapshot) -> Result<Plan, String> {
        s.plan(DOMAIN, "/private/native.json")
    }
    #[test]
    fn active_claim_requires_two_matching_files_and_the_private_receipt() {
        let mut host = fixture();
        let ready = plan(&host).unwrap();
        assert_eq!(ready.data["status"], "available");
        assert_eq!(ready.data["activation"].as_array().unwrap().len(), 6);
        host.includes.insert(NAME.into(), CONFIG.into());
        assert!(plan(&host).is_err());
        host.resolvers.insert(DOMAIN.into(), RESOLVER.into());
        assert!(plan(&host).is_err());
        let mut receipt = json!({"version":1,"state":"active","domain":DOMAIN,"dnsmasqPath":"/brew/etc/dnsmasq.d/hack-native-api.hack.gy.conf","resolverPath":"/etc/resolver/api.hack.gy","dnsmasqSha256":digest(CONFIG),"resolverSha256":digest(RESOLVER)});
        host.receipt = Some(receipt.clone());
        let active = plan(&host).unwrap();
        assert!(active.active);
        assert_eq!(active.data["activation"], json!([]));
        for field in [
            "version",
            "state",
            "domain",
            "dnsmasqPath",
            "resolverPath",
            "dnsmasqSha256",
            "resolverSha256",
        ] {
            host.receipt.as_mut().unwrap()[field] = Value::Null;
            assert!(plan(&host).is_err(), "{field}");
            host.receipt = Some(receipt.clone());
        }
        host.resolvers.remove(DOMAIN);
        host.includes.remove(NAME);
        assert!(plan(&host).is_err());
        receipt["state"] = json!("inactive");
        host.receipt = Some(receipt);
        assert!(!plan(&host).unwrap().active);
    }
    #[test]
    fn missing_parent_foreign_claims_and_more_sources_refuse() {
        let mut a = fixture();
        a.resolvers.clear();
        let mut b = fixture();
        b.main.clear();
        let mut c = fixture();
        c.hosts += "127.0.0.1 child.API.HACK.GY.\n";
        let mut d = fixture();
        d.includes.insert(
            "other.conf".into(),
            "server=/other.api.hack.gy/127.0.0.1".into(),
        );
        let mut e = fixture();
        e.includes.insert(NAME.to_uppercase(), CONFIG.into());
        let mut f = fixture();
        f.main += "conf-file=/another/file\n";
        let mut g = fixture();
        g.args.push("--hostsdir=/another".into());
        let mut h = fixture();
        h.resolvers
            .insert("other.api.hack.gy".into(), RESOLVER.into());
        let mut i = fixture();
        i.includes
            .insert("dynamic.conf".into(), "conf-script=/another/file".into());
        let mut j = fixture();
        j.main += "address=/.hack.gy/::1\n";
        for (n, case) in [a, b, c, d, e, f, g, h, i, j].iter().enumerate() {
            assert!(plan(case).is_err(), "case {n}");
        }
        for domain in [
            "hack",
            "hack.local",
            "hack.gy",
            "child.hack.local",
            "dev.hack",
        ] {
            assert!(fixture().plan(domain, "/receipt").is_err());
        }
    }
    #[test]
    fn one_exact_process_include_is_required_even_if_the_file_names_it() {
        for option in ["--conf-dir ", "--conf-dir=", "-7 ", "-7"] {
            let mut s = fixture();
            let args = format!("{option}/brew/etc/dnsmasq.d,*.conf");
            s.args = args.split_whitespace().map(str::to_owned).collect();
            assert_eq!(plan(&s).unwrap().data["includeLoadedBy"], args);
            s.args.push("--conf-dir=/another".into());
            assert!(plan(&s).is_err());
        }
        let mut s = fixture();
        s.args.clear();
        s.main += "#conf-dir=/brew/etc/dnsmasq.d,*.conf\n";
        assert!(
            plan(&s)
                .unwrap_err()
                .contains("line 2 has its conf-dir commented out")
        );
    }
}
