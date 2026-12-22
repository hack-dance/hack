//! Read-only macOS install preview. Nothing in the generated command list
//! is executed. Only observe the tools and files the installer would use.
mod dns;
mod recovery;
use super::*;

const HELPER: &str = "/usr/local/libexec/hack-dns-recovery";

fn inspect(tool: &str, args: &[&str], signal: &AtomicUsize) -> Option<(i32, Vec<u8>)> {
    let mut command = process::tool(tool);
    let output =
        Task::capture_bounded(command.args(args), &[], signal, TIMEOUT, 1024 * 1024, 65536).ok()?;
    Some((output.status.code()?, output.stdout))
}

fn append_trust(plan: &mut Plan, trust: Plan) -> Option<()> {
    plan.user(
        "export-ca",
        "Export the CA from the Compose-selected Caddy container",
        "after macOS DNS bootstrap",
    );
    for mut step in trust.steps {
        let id = step["id"].as_str()?;
        if matches!(id, "export-ca" | "start-docker") {
            continue;
        }
        step["id"] = json!(format!("install-{id}"));
        step["when"] = json!(format!(
            "after install exports its CA; {}",
            step["when"].as_str()?
        ));
        if let Some(id) = step.get("gates").and_then(Value::as_str) {
            step["gates"] = json!(format!("install-{id}"));
        }
        plan.steps.push(step);
    }
    plan.blocked.extend(trust.blocked);
    if let Some(reason) = trust.refused {
        plan.block(
            "keychain trust",
            &reason,
            "An eligible exported Caddy CA, then plan again",
        );
    }
    Some(())
}

pub(in crate::compose::global::admin) fn preview(
    plan: &mut Plan,
    cmd: &Invocation,
    signal: &AtomicUsize,
) -> Option<()> {
    let mut domains = observe::resolver_domains()?;
    let brew = Program::on_path("brew");
    let brew = match &brew {
        None => None,
        Some(path) => Some(path.to_str()?),
    };
    if !dns::claim(plan, &mut domains, brew, signal) || !installation(plan, signal) {
        return Some(());
    }
    let formula = brew
        .is_some_and(|tool| matches!(inspect(tool, &["list", "dnsmasq"], signal), Some((0, _))));
    let recovery = recovery::observe(brew, signal);
    dns::steps(plan, &domains, brew, formula, Path::new(HELPER).exists());
    let mut trust_plan = Plan::new("trust");
    trust(&mut trust_plan, cmd, signal, true)?;
    append_trust(plan, trust_plan)?;
    recovery.append(plan)?;
    plan.user(
        "daemon-login",
        "Offer the per-user daemon login service where autostart and launchd access permit",
        "after recovery authorization; runs as the current user",
    );
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_namespaces_both_ends_of_the_passwordless_check() {
        let mut trust = Plan::new("trust");
        trust.user("export-ca", "old", "old");
        actions(&mut trust, "/fixture/ca.crt", false, true);
        let mut plan = Plan::new("install");
        append_trust(&mut plan, trust).unwrap();
        assert_eq!(plan.steps.len(), 3);
        assert_eq!(plan.steps[0]["id"], "export-ca");
        assert_eq!(plan.steps[1]["id"], "install-sudo-probe");
        assert_eq!(plan.steps[1]["gates"], plan.steps[2]["id"]);
        assert_eq!(plan.steps[2]["id"], "install-keychain-trust");
        assert!(
            plan.steps[2]["when"]
                .as_str()
                .unwrap()
                .starts_with("after install exports its CA; ")
        );
        let mut trust = Plan::new("trust");
        trust.refuse(INVALID);
        let mut plan = Plan::new("install");
        append_trust(&mut plan, trust).unwrap();
        assert!(plan.refused.is_none());
        assert_eq!(plan.blocked[0]["reason"], INVALID);
    }
}
