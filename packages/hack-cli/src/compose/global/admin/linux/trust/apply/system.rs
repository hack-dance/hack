use super::*;

fn known(family: Family, ca: &Root, bundle: &str) {
    output::diagnostic(&format!(
        "System trust store ({}) trusts Caddy's local CA",
        family.name()
    ));
    let other = ca.other_roots(bundle);
    if !other.is_empty() {
        output::diagnostic(
            "WARN: Other Caddy roots are still trusted system-wide. Hack leaves them in place. See docs/guides/linux-certificate-trust.md.",
        );
        for fingerprint in other {
            output::diagnostic(&format!("  SHA-256 {fingerprint}"));
        }
    }
}

fn instructions(family: Option<Family>, sudo: Option<&str>, ca: &Root, path: &str) {
    let code = System::manual_code(family, sudo);
    output::diagnostic(&format!("WARN: System trust not changed (code={code}):"));
    let Some(prefix) = sudo else {
        output::diagnostic(
            "No root-owned, non-writable setuid sudo is available. Verify your distribution's sudo installation, then rerun hack global trust.",
        );
        return;
    };
    if let Some(f) = family {
        let (tool, package) = match f {
            Family::Debian | Family::Suse => ("update-ca-certificates", "ca-certificates"),
            Family::Fedora => ("update-ca-trust", "ca-certificates"),
            Family::Arch if authority::system("trust").is_none() => ("trust", "p11-kit"),
            Family::Arch => ("update-ca-trust", "ca-certificates-utils"),
        };
        output::diagnostic(&format!(
            "{tool} is unavailable as a trusted system executable. Install or repair the {package} package and system bin/sbin permissions, then rerun hack global trust."
        ));
        return;
    }
    output::diagnostic(
        "Unknown distribution (no matching ID or ID_LIKE in /etc/os-release). Run the commands for your distribution family:",
    );
    for (label, f) in [
        ("Debian/Ubuntu", Family::Debian),
        ("Fedora/RHEL", Family::Fedora),
        ("Arch", Family::Arch),
        ("openSUSE", Family::Suse),
    ] {
        output::diagnostic(&format!("  {label}:"));
        if let Some(steps) = f.commands(ca) {
            for op in steps {
                output::diagnostic(&format!("    {}", op.manual_command(prefix, path)));
            }
        } else {
            output::diagnostic(
                "    Missing trusted system tools. No root commands printed for this family.",
            );
        }
    }
}

fn confirm(ca: &Verified<'_>, commands: &[String]) -> Result<bool> {
    output::diagnostic(&format!(
        "System trust\nAdd Caddy's local CA to the system trust store:\n  {}\n  SHA-256 {}\nCommands (each runs with sudo; root installs only bytes with this digest):",
        ca.root.subject(),
        ca.root.fingerprint
    ));
    for line in commands {
        output::diagnostic(&format!("  {line}"));
    }
    let question = format!(
        "Trust this CA (SHA-256 {}) system-wide now? (requires sudo)",
        ca.root.fingerprint
    );
    prompt::ask(ca.signal, |p| p.confirm(&question, false)).map_err(|_| "Trust setup canceled.")
}

pub(super) fn install(ca: &Verified<'_>, interactive: bool) -> Result<Option<Family>> {
    let path = ca.location.join(EXPORT);
    let path = path.to_str().ok_or(CHANGED)?;
    match System::inspect(&ca.root) {
        System::Trusted(f, bundle) => {
            known(f, &ca.root, &bundle);
            Ok(Some(f))
        }
        System::Manual { family, sudo } => {
            instructions(family, sudo.as_deref(), &ca.root, path);
            Ok(family)
        }
        System::Ready {
            family,
            sudo,
            steps,
        } => {
            let lines = steps.each_ref().map(|s| s.manual_command(&sudo, path));
            let name = family.name();
            if !interactive || !confirm(ca, &lines)? {
                output::diagnostic(&format!(
                    "WARN: System trust not changed (code=linux_trust_system_pending). It needs root (sudo) for these steps:\n  1. Copy Hack's local CA certificate into the {name} system trust anchors.\n  2. Rebuild the {name} system trust bundle so programs that use it trust https://*.hack.\nReview, then run these exact commands (hack global trust --plan --json lists the same steps):"
                ));
                for line in lines {
                    output::diagnostic(&format!("  {line}"));
                }
                return Ok(Some(family));
            }
            ca.reverify()?;
            if !matches!(System::inspect(&ca.root),System::Ready{family:f,sudo:s,steps:ops} if f==family&&s==sudo&&ops==steps)
            {
                return Err(
                    "The system trust commands changed during confirmation. Retry hack global trust.",
                );
            }
            for (step, line) in steps.iter().zip(&lines) {
                if !ca.unchanged() {
                    return Err(CHANGED);
                }
                let status = step.apply(&sudo, ca.signal).unwrap_or(127);
                if status != 0 {
                    output::diagnostic(&format!(
                        "System trust failed (code=linux_trust_system_failed): {line} exited {status}"
                    ));
                    return Err("System trust was not confirmed.");
                }
            }
            let Some(bundle) = read(family.bundle()).filter(|b| ca.root.in_bundle(b)) else {
                return Err(
                    "System trust commands ran, but the system bundle still lacks Caddy's local CA.",
                );
            };
            known(family, &ca.root, &bundle);
            Ok(Some(family))
        }
    }
}
