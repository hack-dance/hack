use super::*;
use crate::compose::global::dns::read_config;

fn claim_unresolved(plan: &mut Plan) -> bool {
    plan.block(
        "custom-domain preflight",
        "The host-domain ownership probe exceeded its read-only deadline",
        "Readable host-domain ownership state, then plan again",
    );
    false
}

fn foreign(content: &str, domain: &str) -> bool {
    let prefix = format!("address=/.{domain}/");
    content
        .lines()
        .filter_map(|line| line.trim().strip_prefix(&prefix))
        .any(|ip| !matches!(ip, "172.30.0.2" | "127.0.0.1" | "::1"))
}

// The first three suffixes are built in. A custom one must be unclaimed
// or already point to Hack. Existing resolver files aren't offered again.
pub(super) fn claim(
    plan: &mut Plan,
    domains: &mut Vec<String>,
    brew: Option<&str>,
    signal: &AtomicUsize,
) -> bool {
    let Some(domain) = domains.get(3) else {
        return true;
    };
    let path = format!("/etc/resolver/{domain}");
    let Ok(existing) = read_config(Path::new(&path)) else {
        plan.block(
            "custom-domain preflight",
            "Custom-domain preflight failed",
            "Readable host-domain ownership state, then plan again",
        );
        return false;
    };
    if existing
        .as_deref()
        .is_some_and(|s| s.trim() != "nameserver 127.0.0.1")
    {
        plan.refuse(&format!(
            "Existing resolver {path} is not Hack-owned; refusing to overwrite it"
        ));
        return false;
    }
    if let Some(brew) = brew {
        let Some((code, bytes)) = inspect(brew, &["--prefix"], signal) else {
            return claim_unresolved(plan);
        };
        if code == 124 {
            return claim_unresolved(plan);
        }
        let prefix = std::str::from_utf8(&bytes).unwrap_or_default().trim();
        let prefix = if code == 0 && !prefix.is_empty() {
            prefix
        } else {
            "/opt/homebrew"
        };
        let conf = Path::new(prefix).join("etc/dnsmasq.conf");
        let Ok(content) = read_config(&conf) else {
            plan.block(
                "custom-domain preflight",
                "Custom-domain preflight failed",
                "Readable host-domain ownership state, then plan again",
            );
            return false;
        };
        if content.is_some_and(|text| foreign(&text, domain)) {
            plan.refuse(&format!(
                "Existing dnsmasq claim for .{domain}; resolve it before global install"
            ));
            return false;
        }
    }
    if existing.is_some() {
        domains.pop();
    }
    true
}

fn attempts(plan: &mut Plan, command: &[&str], id: &str, when: &str) {
    for (index, prefix) in [&["sudo", "-n"][..], &["sudo"]].iter().enumerate() {
        let suffix = if index == 0 {
            ""
        } else {
            "; only on an interactive terminal and only if the passwordless attempt fails"
        };
        let argv = prefix
            .iter()
            .chain(command)
            .map(|s| (*s).to_owned())
            .collect();
        plan.steps.push(root(
            &format!("{id}-{}", index + 1),
            &command.join(" "),
            argv,
            &format!("{when}{suffix}"),
        ));
    }
}

pub(super) fn steps(
    plan: &mut Plan,
    domains: &[String],
    brew: Option<&str>,
    formula: bool,
    helper: bool,
) {
    let Some(brew) = brew else {
        plan.user(
            "skip-dns",
            "Skip macOS DNS bootstrap because Homebrew is absent",
            "after stack startup",
        );
        return;
    };
    if !formula {
        plan.user(
            "dnsmasq-formula",
            "Offer to install the dnsmasq Homebrew formula",
            "after stack startup",
        );
        plan.block("macOS DNS","dnsmasq is not confirmed installed; bootstrap may install it before reading its Homebrew prefix and preparing DNS","An installed dnsmasq formula and readable Homebrew prefix, then plan again");
        return;
    }
    plan.user("dnsmasq-config","Write or update the user-owned Homebrew dnsmasq configuration for managed domains and the reachable ingress target","after stack startup");
    for (i, domain) in domains.iter().enumerate() {
        let script = format!(
            "mkdir -p /etc/resolver && printf '%s\\n' 'nameserver 127.0.0.1' > /etc/resolver/{domain}"
        );
        plan.steps.push(root(
            &format!("resolver-{}", i + 1),
            &format!("Write /etc/resolver/{domain}"),
            ["sudo", "sh", "-c", &script].map(str::to_owned).to_vec(),
            "only after confirming this resolver file on an interactive terminal",
        ));
    }
    let restart = "after resolver offers; bootstrap stops if every restart attempt fails";
    let flush =
        "after dnsmasq restart succeeds; each later cache command requires previous success";
    let services = [brew, "services", "restart", "dnsmasq"];
    if helper {
        attempts(
            plan,
            &[HELPER, "restart-dnsmasq"],
            "dns-bootstrap-restart-1",
            restart,
        );
        attempts(
            plan,
            &services,
            "dns-bootstrap-restart-2",
            &format!("{restart}; only if the recovery helper's attempts fail"),
        );
        attempts(plan, &[HELPER, "flush-cache"], "dns-flush-1", flush);
    } else {
        attempts(plan, &services, "dns-bootstrap-restart-1", restart);
        attempts(
            plan,
            &["/usr/bin/dscacheutil", "-flushcache"],
            "dns-flush-1",
            flush,
        );
        attempts(
            plan,
            &["/usr/bin/killall", "-HUP", "mDNSResponder"],
            "dns-flush-2",
            flush,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_conflicting_exact_custom_claim_refuses_the_plan() {
        assert!(!foreign(
            "address=/.api.example.test/192.0.2.1\n address=/.example.test/::1\naddress=/.example.test/172.30.0.2",
            "example.test"
        ));
        assert!(foreign(
            "address=/.example.test/127.0.0.1\naddress=/.example.test/192.0.2.1",
            "example.test"
        ));
    }

    #[test]
    fn helper_precedes_brew_and_replaces_both_cache_commands() {
        let mut plan = Plan::new("install");
        steps(&mut plan, &["hack.local".into()], Some("/brew"), true, true);
        assert_eq!(
            plan.steps[2]["argv"],
            json!(["sudo", "-n", HELPER, "restart-dnsmasq"])
        );
        assert_eq!(
            plan.steps[5]["argv"],
            json!(["sudo", "/brew", "services", "restart", "dnsmasq"])
        );
        assert_eq!(
            plan.steps.last().unwrap()["argv"],
            json!(["sudo", HELPER, "flush-cache"])
        );
        assert_eq!(plan.steps.len(), 8);
    }
}
