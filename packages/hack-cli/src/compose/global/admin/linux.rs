mod authority;
pub(in crate::compose::global) mod installation;
mod privilege;
pub(super) mod trust;
use super::*;
use crate::compose::client::PROTOCOL;
use sha2::{Digest, Sha256};
use std::os::unix::fs::MetadataExt;

fn sudo() -> Option<PathBuf> {
    ["/usr/bin/sudo", "/bin/sudo"].into_iter().find_map(|p| {
        let path = Path::new(p).canonicalize().ok()?;
        for item in path.ancestors() {
            let m = item.symlink_metadata().ok()?;
            if m.uid() != 0
                || m.mode() & 0o022 != 0
                || if item == path {
                    !m.is_file() || m.mode() & 0o4000 == 0
                } else {
                    !m.is_dir()
                }
            {
                return None;
            }
        }
        Some(path)
    })
}
const UNIT: &str = "/etc/systemd/system/hack-dns@.service";
const RULE: &str = "/etc/udev/rules.d/90-hack-dns.rules";

#[derive(PartialEq)]
struct Operation {
    argv: Vec<String>,
    input: Option<String>,
    description: String,
}

fn sha(text: &str) -> String {
    format!(
        "{:x}",
        hack_runtime_core::Hex(Sha256::digest(text.as_bytes()))
    )
}
impl Operation {
    fn install(path: &str, content: String) -> Self {
        let argv = vec![
            "/bin/sh".into(),
            "-c".into(),
            ASSETS["stdinInstall"].as_str().expect("installer").into(),
            "hack-install".into(),
            content.len().to_string(),
            sha(&content),
            path.into(),
            "0644".into(),
        ];
        Self {
            argv,
            input: Some(content),
            description: format!("install {path}"),
        }
    }
    fn command(args: &[&str]) -> Self {
        let argv = args.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        Self {
            description: format!("sudo {}", shell(&argv)),
            argv,
            input: None,
        }
    }
    fn planned(&self, prefix: &str, id: &str, when: &str, content: &str) -> Value {
        let argv = self.privileged(prefix);
        let mut step = root(id, &self.description, argv, when);
        if let Some(text) = &self.input {
            step["stdin"] = json!({"bytes":text.len(),"sha256":sha(text),"content":content});
        }
        step
    }
}
fn operations(report: &Value, domains: &[String]) -> Vec<Operation> {
    let mut ops = Vec::new();
    if matches!(report["state"].as_str(), Some("missing" | "stale")) {
        let args = domains
            .iter()
            .map(|s| format!("\"~{s}\""))
            .collect::<Vec<_>>()
            .join(" ");
        ops.push(Operation::install(
            UNIT,
            PROTOCOL.linux_dns_unit.replace("\"~route.invalid\"", &args),
        ));
        ops.push(Operation::install(RULE, PROTOCOL.linux_dns_rule.clone()));
    }
    ops.push(Operation::command(&["systemctl", "daemon-reload"]));
    ops.push(Operation::command(&["udevadm", "control", "--reload"]));
    if let Some(link) = report["link"]
        .as_str()
        .filter(|s| observe::valid_interface(s))
    {
        ops.push(Operation::command(&[
            "systemctl",
            "restart",
            "--",
            &format!("hack-dns@{link}.service"),
        ]));
    }
    ops
}

fn required(report: &Value) -> bool {
    matches!(
        report["state"].as_str(),
        Some("missing" | "stale" | "not_applied")
    )
}

pub(in crate::compose::global) fn manual(report: &Value) {
    if !required(report) {
        return;
    }
    let Some(domains) = observe::resolver_domains() else {
        return;
    };
    output::diagnostic(
        "Linux DNS was not applied. Review these commands, then check with hack doctor.",
    );
    for op in operations(report, &domains) {
        let command = format!("sudo {}", shell(&op.argv));
        if let Some(input) = op.input {
            output::diagnostic(&format!(
                "{command} <<'HACK_DNS_FILE_END'\n{input}HACK_DNS_FILE_END"
            ));
        } else {
            output::diagnostic(&command);
        }
    }
}

pub(super) fn install(plan: &mut Plan, signal: &AtomicUsize) {
    if !installation(plan, signal) {
        return;
    }
    match docker(&["network","inspect","hack-dev"],signal){
        Some((0,raw)) if up::install::networks::subnet(&raw)=>dns(plan,&observe::installation_dns(signal)),
        Some((0,_))=>plan.user("skip-dns","Skip Linux DNS: the existing ingress network lacks the fixed subnet","after stack startup"),
        _=>plan.block("Linux DNS","The ingress network is absent or unreadable; install decides its subnet after starting Docker and ensuring the network","An existing readable ingress network, then plan again"),
    }
}
fn dns(plan: &mut Plan, report: &Value) {
    let domains = observe::resolver_domains();
    if domains.is_none()
        || report["state"] == "bridge_missing"
        || report["unreadable"]
            .as_array()
            .is_none_or(|v| !v.is_empty())
    {
        plan.block(
            "Linux DNS",
            "The host-visible bridge or resolver state is not known before bootstrap",
            "A running host-visible ingress bridge and readable resolver state, then plan again",
        );
    } else if required(report) {
        let Some(path) = sudo() else {
            plan.block(
                "Linux DNS",
                "No vetted system sudo is available",
                "A vetted system sudo, then plan again",
            );
            return;
        };
        for (i, op) in operations(report, &domains.unwrap_or_default())
            .iter()
            .enumerate()
        {
            plan.steps.push(op.planned(&path.to_string_lossy(),&format!("linux-dns-{}",i+1),"after bootstrap succeeds and you confirm DNS setup on an interactive terminal; later steps require previous success","managed DNS configuration"));
        }
    } else {
        plan.user("host-dns","DNS is already configured or manual for the detected resolver; no administrator commands run","after stack startup");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolver_plan_binds_the_bytes_and_keeps_content_out_of_the_document() {
        let report = json!({"state":"missing","link":"br-docker"});
        let domains = ["hack", "hack.local", "hack.gy", "example.test"].map(str::to_owned);
        let steps = operations(&report, &domains);
        assert_eq!(steps.len(), 5);
        let doc = steps[0].planned(
            "/usr/bin/sudo",
            "first",
            "after consent",
            "managed DNS configuration",
        );
        let source = steps[0].input.as_ref().unwrap();
        assert!(source.contains("\"~example.test\""));
        assert!(!source.contains("route.invalid"));
        assert_eq!(doc["stdin"]["bytes"], source.len());
        assert_eq!(doc["stdin"]["sha256"], sha(source));
        assert!(doc["shell"].as_str().unwrap().contains(&sha(source)));
        assert!(!doc.to_string().contains("example.test"));
        assert_eq!(
            steps[4].argv,
            ["systemctl", "restart", "--", "hack-dns@br-docker.service"]
        );
        assert_eq!(
            shell(&["a'b".to_owned(), "a b".to_owned()]),
            "'a'\\''b' 'a b'"
        );
        let pending = operations(&json!({"state":"not_applied","link":"--link"}), &domains);
        assert_eq!(pending.len(), 2);
        assert!(pending.iter().all(|s| s.input.is_none()));
    }
}
