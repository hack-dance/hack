//! Apply the same Linux DNS operations described by global install --plan.
//! A declined plan is a successful skip. A failed confirmed step stops the plan.
use super::*;
use crate::prompt;

type Outcome = Result<bool, &'static str>;
const CHANGED: &str = "The network, resolver files or global stack changed during DNS setup. Rerun hack global install.";

type ResolverFiles = [Option<[u8; 32]>; 2];

fn files() -> Option<ResolverFiles> {
    Some([digest(UNIT)?, digest(RULE)?])
}

#[derive(PartialEq)]
struct Offer {
    domains: Vec<String>,
    steps: Vec<Operation>,
    files: ResolverFiles,
}

fn digest(path: &str) -> Option<Option<[u8; 32]>> {
    let target = Path::new(path);
    if inputs::absent(target) {
        return Some(None);
    }
    Some(Some(
        Sha256::digest(settings::read_regular(target, 1024 * 1024).ok()?).into(),
    ))
}

impl Offer {
    fn read(report: &Value) -> Option<Self> {
        if !required(report)
            || !report["unreadable"].as_array()?.is_empty()
            || !observe::valid_interface(report["link"].as_str()?)
        {
            return None;
        }
        let domains = observe::resolver_domains()?;
        let steps = operations(report, &domains);
        let files = files()?;
        Some(Self {
            domains,
            steps,
            files,
        })
    }

    fn confirm(&self, signal: &AtomicUsize) -> Outcome {
        output::diagnostic("Linux DNS");
        for (i, step) in self.steps.iter().enumerate() {
            output::diagnostic(&step.description);
            if let Some(content) = &step.input {
                if self.files.get(i).is_some_and(Option::is_some) {
                    output::diagnostic(
                        "This replaces an existing file, including any local edits.",
                    );
                }
                output::diagnostic(content.trim_end());
            }
        }
        match prompt::ask(signal, |p| {
            p.confirm("Apply these DNS changes now? (requires sudo)", true)
        }) {
            Ok(answer) => Ok(answer),
            Err(prompt::Error::Canceled) => Ok(false),
            Err(_) => Err("Could not read the Linux DNS confirmation."),
        }
    }

    fn run(
        &self,
        approved: bool,
        recheck: impl FnOnce() -> Option<Self>,
        current: impl Fn(&ResolverFiles) -> bool,
        mut execute: impl FnMut(&Operation) -> io::Result<u8>,
    ) -> Outcome {
        if !approved {
            return Ok(false);
        }
        if recheck().as_ref() != Some(self) {
            return Err(CHANGED);
        }
        let mut expected = self.files;
        for (i, step) in self.steps.iter().enumerate() {
            if !current(&expected) {
                return Err(CHANGED);
            }
            let status = execute(step).unwrap_or(127);
            if status != 0 {
                output::diagnostic(&format!(
                    "Linux DNS setup failed. {} exited {status}.",
                    step.description
                ));
                return Err("DNS setup stopped. Check the reported step before retrying.");
            }
            if let Some(input) = &step.input {
                *expected.get_mut(i).ok_or(CHANGED)? =
                    Some(Sha256::digest(input.as_bytes()).into());
            }
        }
        Ok(true)
    }
}

pub(in crate::compose::global) fn bootstrap(
    report: &Value,
    interactive: bool,
    signal: &AtomicUsize,
    current: &dyn Fn() -> bool,
) -> Outcome {
    if !required(report) {
        return Ok(report["state"] == "configured");
    }
    if !interactive {
        manual(report);
        return Ok(false);
    }
    let (Some(plan), Some(sudo)) = (Offer::read(report), sudo()) else {
        manual(report);
        return Ok(false);
    };
    if interrupted_exit(signal).is_some() || !current() {
        return Err(CHANGED);
    }
    let approved = plan.confirm(signal)?;
    let applied = plan.run(
        approved,
        || {
            let again = observe::installation_dns(signal);
            if again != *report {
                return None;
            }
            Offer::read(&again)
        },
        |expected| {
            interrupted_exit(signal).is_none() && current() && files().as_ref() == Some(expected)
        },
        |op| op.apply(&sudo.to_string_lossy(), signal),
    )?;
    if !applied {
        manual(report);
        return Ok(false);
    }
    if interrupted_exit(signal).is_some() || !current() {
        return Err(CHANGED);
    }
    let after = observe::installation_dns(signal);
    if let Some(message) = after["message"].as_str() {
        output::diagnostic(message);
    }
    if after["link"] != report["link"]
        || observe::resolver_domains().as_ref() != Some(&plan.domains)
    {
        return Err(CHANGED);
    }
    if after["state"] == "configured" {
        Ok(true)
    } else if after["code"] == "linux_dns_resolved_bypassed" {
        Ok(false)
    } else {
        Err("The Linux DNS route could not be verified. Inspect it with hack doctor.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer(link: &str) -> Offer {
        let domains = vec!["hack".to_owned(), "hack.local".to_owned()];
        let steps = operations(&json!({"state":"missing","link":link}), &domains);
        Offer {
            domains,
            steps,
            files: [None, None],
        }
    }

    #[test]
    fn terminal_decision_restores_input_without_running_system_commands() {
        const CHILD: &str = "HACK_TEST_DNS_DECISION";
        if let Ok(answer) = std::env::var(CHILD) {
            let plan = offer("br-test");
            let accepted = plan.confirm(&AtomicUsize::new(0)).unwrap();
            assert_eq!(accepted, answer == "yes");
            return;
        }
        for (answer, key) in [("yes", b'y'), ("no", b'n'), ("cancel", 3)] {
            let mut child = Command::new(std::env::current_exe().unwrap());
            child.env_clear().env("TERM","xterm-256color").env(CHILD,answer).args([
                "--exact","compose::global::admin::linux::installation::tests::terminal_decision_restores_input_without_running_system_commands","--nocapture"
            ]);
            let mut tty = crate::pty::Pty::spawn(&mut child);
            tty.until(|t| t.sent("Apply these DNS changes now? (requires sudo)"));
            assert!(tty.sent("install /etc/systemd/system/hack-dns@.service"));
            assert!(tty.sent("install /etc/udev/rules.d/90-hack-dns.rules"));
            assert!(tty.sent("sudo systemctl restart -- hack-dns@br-test.service"));
            tty.send(&[key]);
            tty.expect_exit(0);
        }
    }

    #[test]
    fn consent_binds_bridge_and_replaced_files() {
        let plan = offer("br-test");
        let unexpected = |_: &Operation| -> io::Result<u8> { panic!("unexpected operation") };
        assert_eq!(
            plan.run(false, || panic!(), |_| panic!(), unexpected),
            Ok(false)
        );
        assert_eq!(
            plan.run(true, || Some(offer("br-other")), |_| true, unexpected),
            Err(CHANGED)
        );
        let mut altered = offer("br-test");
        altered.files[1] = Some([1; 32]);
        assert_eq!(
            plan.run(true, || Some(altered), |_| true, unexpected),
            Err(CHANGED)
        );
        assert_eq!(
            plan.run(true, || Some(offer("br-test")), |_| false, unexpected),
            Err(CHANGED)
        );
    }

    #[test]
    fn a_changed_second_file_stops_before_installing_it() {
        let plan = offer("br-test");
        let mut writes = 0;
        let result = plan.run(
            true,
            || Some(offer("br-test")),
            |expected| {
                if expected[0].is_none() {
                    return true;
                }
                assert_eq!(
                    expected[0],
                    Some(Sha256::digest(plan.steps[0].input.as_ref().unwrap().as_bytes()).into())
                );
                assert_eq!(expected[1], None);
                false
            },
            |_| {
                writes += 1;
                Ok(0)
            },
        );
        assert_eq!(result, Err(CHANGED));
        assert_eq!(writes, 1);
    }

    #[test]
    fn ordered_setup_never_resumes_after_a_failure() {
        let plan = offer("br-test");
        for stop in 0..=plan.steps.len() {
            let mut seen = Vec::new();
            let result = plan.run(
                true,
                || Some(offer("br-test")),
                |_| true,
                |step| {
                    seen.push(step.description.clone());
                    Ok(if seen.len() == stop { 7 } else { 0 })
                },
            );
            assert_eq!(result == Ok(true), stop == 0);
            let count = if stop == 0 { 5 } else { stop };
            let expected = [
                "install /etc/systemd/system/hack-dns@.service",
                "install /etc/udev/rules.d/90-hack-dns.rules",
                "sudo systemctl daemon-reload",
                "sudo udevadm control --reload",
                "sudo systemctl restart -- hack-dns@br-test.service",
            ];
            assert_eq!(seen, &expected[..count]);
        }
    }
}
