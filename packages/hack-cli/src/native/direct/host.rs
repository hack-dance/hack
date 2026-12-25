//! A Direct VM can run on hosts that the shared Native pool cannot. Those
//! hosts have no second Native engine, so a project that a Direct VM refuses
//! is an error there. It never moves to the pool or to Compose.
use super::{Engine, Invocation, Path, Project, config, definition, output};
use hack_vmm::host::{DirectHost, Hypervisor};
use serde_yaml_ng::Value;
use std::{io, process::ExitCode};

const POOL_ONLY: &str = "This project or option needs the shared Native VM, which requires Apple Silicon macOS. A Direct VM on Linux runs hack.config.json projects with registry images, without builds, volumes, bind mounts or Hack HTTPS routes. No runtime was started. To use Docker instead, run with HACK_RUNTIME_BACKEND=compose.";

/// Both Native engines are available. This is the only host with a fallback
/// from a Direct VM to the shared pool.
pub(crate) const fn pool() -> bool {
    cfg!(all(target_os = "macos", target_arch = "aarch64"))
}

/// The installed bundle can run a Direct VM on this host family. A missing
/// bundle keeps the ordinary platform refusal, as does a candidate launcher,
/// which owns a pool-based protocol.
pub(crate) fn available(exe: &Path) -> bool {
    cfg!(direct_project)
        && DirectHost::current().is_ok()
        && (pool()
            || (!crate::settings::pending_candidate() && crate::native::bundled(exe).is_some()))
}

/// A bundle that runs Direct VMs on a host where the pool cannot run. Listings
/// need this because pool availability is the only evidence they otherwise use.
pub(crate) fn without_pool(exe: &Path) -> bool {
    !pool() && available(exe)
}

/// `hack-vmm` accepts Unix socket paths of at most 103 bytes, and each stack
/// keeps its sockets in a directory below the runtime home.
const SOCKET_SUFFIX: &str = "/.hack-local/run/hack-vmm/stacks/d0123456789abcdef/control.sock";
const SOCKET_LIMIT: usize = 103;

/// Explain a host that cannot start a new VM. A running VM needs none of this,
/// so status, logs, shutdown and a repeated up never call it. The runtime
/// checks the hypervisor again before it boots.
pub(super) fn boot_refusal(home: &Path) -> Option<String> {
    use std::os::unix::ffi::OsStrExt;
    let host = DirectHost::current().ok()?;
    if host.hypervisor != Hypervisor::Kvm {
        return None;
    }
    if home.as_os_str().as_bytes().len() + SOCKET_SUFFIX.len() > SOCKET_LIMIT {
        return Some(format!(
            "The native home path is too long for the VM's Unix sockets. Set HACK_NATIVE_HOME to an absolute path of at most {} bytes. No VM was started.",
            SOCKET_LIMIT - SOCKET_SUFFIX.len()
        ));
    }
    host.check_access().err().map(|error| {
        format!(
            "A Direct VM needs read and write access to {}, and this user cannot open it ({error}). No VM was started. Hack does not change device permissions.",
            hack_vmm::host::KVM_DEVICE
        )
    })
}

/// Each reason a new VM cannot start here, for a report that starts nothing.
/// These are the start's own bundle and host checks. An empty list does not
/// prove that a start succeeds: no library is loaded and no program runs.
pub(crate) fn start_problems(binary: &Path, home: &Path) -> Vec<String> {
    let mut found = Vec::new();
    if crate::native::RuntimeFile::pin_executable(binary, true).is_none()
        || super::prepare::helpers(binary).is_none()
    {
        found.push("The Direct VM bundle is incomplete or could not be verified. Keep hack-native, hack-vmm, hack-image-store and hack-vm-agent from one build in the same directory.".to_owned());
    } else if let Ok(host) = DirectHost::current()
        && let Err(error) =
            hack_vmm::host::verify_guest_binary(&binary.with_file_name("hack-vm-agent"), host.guest)
    {
        found.push(format!(
            "The bundled guest agent cannot run here ({error}). Use a bundle built for {}.",
            host.guest.platform()
        ));
    }
    found.extend(boot_refusal(home));
    found
}

/// Whether a start accepts the machine and environment settings that apply to
/// this project. An invalid one and one that needs the pool are both refused.
pub(crate) fn admits_settings(root: &Path, name: &str, home: &Path) -> bool {
    crate::native::share::direct(root, name, home).is_some()
}

/// Add recovery steps to a refusal that keeps an unproven VM record. Accept the
/// runtime's closed code only, and never print its text.
pub(super) fn explain_uncertain_owner(output: &std::process::Output, home: &Path, owner: &str) {
    if let Some(message) = uncertain_owner(output, home, owner) {
        output::diagnostic(&message);
    }
}

/// The runtime's closed code for a service start that the guest did not confirm.
/// Its text is never used.
pub(super) fn unconfirmed_service(output: &std::process::Output) -> bool {
    #[derive(serde::Deserialize)]
    struct Refusal {
        code: String,
    }
    serde_json::from_slice::<Refusal>(&output.stderr)
        .is_ok_and(|refusal| refusal.code == "direct_service_unconfirmed")
}

fn uncertain_owner(output: &std::process::Output, home: &Path, owner: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Refusal {
        code: String,
        message: String,
    }
    let refusal: Refusal = serde_json::from_slice(&output.stderr).ok()?;
    if refusal.code != "direct_owner_uncertain" {
        return None;
    }
    // This code's message is only a list of roles and process numbers, or a lock
    // that some process outside the record holds.
    let mut named = Vec::new();
    let mut pids = Vec::new();
    let mut held = false;
    for item in refusal.message.split(',') {
        if item == "lock=held" {
            held = true;
            continue;
        }
        let (role, pid) = item.split_once('=')?;
        let pid: u32 = pid.parse().ok()?;
        named.push(match role {
            "worker" => format!("VM process {pid}"),
            "proxy" => format!("port proxy {pid}"),
            _ => return None,
        });
        pids.push(pid.to_string());
    }
    let record = home
        .join(".hack-local/run/hack-vmm/stacks")
        .join(format!("d{}", owner.get(..16)?))
        .join("stack-state.json");
    const OLD: &str = "An older development build recorded this project's VM without the host boot, so Hack cannot confirm which running process belongs to it";
    // The record cannot name the lock's holder, so checking the recorded process
    // numbers never shows that it is safe to give the record up.
    if held {
        let mut also = String::new();
        if !named.is_empty() {
            also = format!(
                " Also not confirmed: {}. Check with ps -o pid,lstart,args -p {}.",
                named.join(" and "),
                pids.join(",")
            );
        }
        return Some(format!(
            "{OLD}: a process that the record does not identify holds {}. Hack signalled nothing and kept the record. Find the holder with lslocks --notruncate --output PID,COMMAND,PATH.{also} If one is hack-vmm for this project, end that process with kill, then run hack down again. Do not move {} while the lock is held.",
            record.with_file_name(".agent.sock.lock").display(),
            record.display()
        ));
    }
    Some(format!(
        "{OLD}: {}. It signalled nothing and kept the record. Check with ps -o pid,lstart,args -p {}. If one is hack-vmm for this project, end that process with kill, then run hack down again. Only when none of them is this project's hack-vmm, move {} aside and run hack down again.",
        named.join(" and "),
        pids.join(","),
        record.display()
    ))
}

/// Compose starts a service without profiles, and one with an active profile.
fn starts(service: &Value, active: &[String]) -> bool {
    match service.get("profiles") {
        None | Some(Value::Null) => true,
        Some(Value::Sequence(list)) => {
            list.is_empty()
                || list
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|name| active.iter().any(|profile| profile == name))
        }
        Some(_) => false,
    }
}

/// Name the first starting service whose declared platform this guest cannot
/// run. Hosts with a pool keep their existing reader, which can also offer
/// translation. An unreadable selection is left to the full review.
pub(super) fn platform_refusal(
    cmd: &Invocation,
    client: &super::Client<'_>,
    retained: Option<&super::Run>,
) -> Option<String> {
    use crate::native::preflight::{Assessment, Issue, inspect_selected};
    if pool() {
        return None;
    }
    let project = client.project;
    let Assessment::Compose(report) =
        inspect_selected(&project.root, &project.dir, cmd.value("profile"))?
    else {
        return None;
    };
    let foreign: Vec<_> = report
        .issues
        .iter()
        .filter_map(|issue| match issue {
            Issue::ForeignPlatform(service, guest) => Some((service, guest)),
            _ => None,
        })
        .collect();
    if foreign.is_empty() {
        return None;
    }
    let active = super::prepare::active_profiles(cmd, client, retained)?;
    let (_, document) = super::input::document(project)?;
    let (service, guest) = foreign
        .into_iter()
        .find(|(service, _)| starts(&document["services"][service.as_str()], &active))?;
    let (message, fix) = guest.platform_advice();
    Some(format!(
        "Service {service}: {message} {fix} No VM was started."
    ))
}

/// The project selected Native in the reference format. Authored projects
/// still depend on host-process support that exists only on macOS.
pub(super) fn selects_compose_project(cmd: &Invocation) -> Option<bool> {
    let project = Project::select_direct(cmd)?;
    let settings = definition::settings(&project, project.engine_origin(cmd))?;
    Some(
        !definition::authored(&settings)
            && config::selected_engine(Some((&settings, &project.root)))? == Engine::Native
            && project.unchanged(),
    )
}

/// Answer a project command that the Direct VM did not take. The caller has
/// already selected Native for this invocation. Do not select an engine again,
/// because an edited configuration could then start Compose instead.
pub(super) fn refuse_pool(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    if !matches!(
        cmd.path.as_str(),
        "up" | "down" | "restart" | "ps" | "logs" | "exec" | "run" | "pull" | "open" | "status"
    ) {
        return None;
    }
    if let Some(message) = crate::project::lifecycle_options(cmd, true) {
        return Some(output::usage(cmd.flag("json"), &cmd.path, message));
    }
    Some(refuse(cmd, POOL_ONLY))
}

pub(super) fn refuse(cmd: &Invocation, message: &str) -> io::Result<ExitCode> {
    if cmd.flag("json") && cmd.follows_logs() {
        output::stream_error("E_UNSUPPORTED_PLATFORM", message)
    } else {
        output::failure(cmd.flag("json"), "E_UNSUPPORTED_PLATFORM", message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_closed_owner_refusal_explains_recovery() {
        use std::os::unix::process::ExitStatusExt;
        let owner = "0123456789abcdef0123456789abcdef";
        let explain = |stderr: &str| {
            let output = std::process::Output {
                status: std::process::ExitStatus::from_raw(2 << 8),
                stdout: vec![],
                stderr: stderr.into(),
            };
            uncertain_owner(&output, Path::new("/native"), owner)
        };
        let text =
            explain(r#"{"code":"direct_owner_uncertain","message":"worker=12,proxy=34"}"#).unwrap();
        assert!(text.contains("signalled nothing"));
        assert!(text.contains("VM process 12 and port proxy 34"));
        assert!(text.contains("-p 12,34."));
        assert!(text.contains(
            "/native/.hack-local/run/hack-vmm/stacks/d0123456789abcdef/stack-state.json"
        ));
        for (message, also) in [
            ("lock=held", None),
            (
                "lock=held,proxy=34",
                Some("port proxy 34. Check with ps -o pid,lstart,args -p 34."),
            ),
            (
                "worker=12,lock=held,proxy=34",
                Some("VM process 12 and port proxy 34. Check with ps -o pid,lstart,args -p 12,34."),
            ),
        ] {
            let text = explain(&format!(
                r#"{{"code":"direct_owner_uncertain","message":"{message}"}}"#
            ))
            .unwrap();
            assert!(text.contains("stacks/d0123456789abcdef/.agent.sock.lock"));
            assert!(text.contains("Do not move") && !text.contains("aside"));
            assert_eq!(text.contains("Also not confirmed"), also.is_some());
            assert!(also.is_none_or(|also| text.contains(also)), "{text}");
        }
        for other in [
            "",
            "direct_owner_uncertain",
            r#"{"code":"direct_stack_failed","message":"worker=1"}"#,
            r#"{"code":"direct_owner_uncertain","message":"private text"}"#,
            r#"{"code":"direct_owner_uncertain","message":"worker=1,other=2"}"#,
        ] {
            assert!(explain(other).is_none());
        }
    }

    #[test]
    fn only_the_closed_service_code_reports_an_unconfirmed_start() {
        use std::os::unix::process::ExitStatusExt;
        let reports = |stderr: &str| {
            unconfirmed_service(&std::process::Output {
                status: std::process::ExitStatus::from_raw(2 << 8),
                stdout: vec![],
                stderr: stderr.into(),
            })
        };
        assert!(reports(
            r#"{"code":"direct_service_unconfirmed","message":"any text"}"#
        ));
        for other in [
            "",
            "direct_service_unconfirmed",
            r#"{"code":"direct_stack_failed","message":"direct_service_unconfirmed"}"#,
            r#"{"code":"direct_project_changed","message":""}"#,
            r#"{"code":"direct_owner_uncertain","message":"worker=1"}"#,
            r#"{"code":["direct_service_unconfirmed"]}"#,
            r#"{"code":"direct_service_unconfirmed"} trailing"#,
        ] {
            assert!(!reports(other), "{other}");
        }
    }

    #[test]
    fn platform_advice_covers_only_services_that_start() {
        use serde_json::json;
        for (service, active, expected) in [
            (json!({}), &[][..], true),
            (json!({"profiles":null}), &[], true),
            (json!({"profiles":[]}), &[], true),
            (json!({"profiles":["tools"]}), &[], false),
            (json!({"profiles":["tools"]}), &["web"], false),
            (json!({"profiles":["tools"]}), &["web", "tools"], true),
            (json!({"profiles":"tools"}), &["tools"], false),
        ] {
            let service = serde_yaml_ng::to_value(&service).unwrap();
            let active: Vec<String> = active.iter().map(|&name| name.into()).collect();
            assert_eq!(
                starts(&service, &active),
                expected,
                "{service:?} {active:?}"
            );
        }
    }

    /// A Mac without the runtime must still report it as missing. Treating the
    /// pool's host as proof of a bundle made project listings fail there.
    #[test]
    fn a_missing_bundle_is_never_direct_evidence() {
        let exe = Path::new("/nonexistent/hack-direct-host/bin/hack");
        assert!(!without_pool(exe));
        assert_eq!(available(exe), pool() && cfg!(direct_project));
    }
}
