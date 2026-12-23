//! A Direct VM can run on hosts that the shared Native pool cannot. Those
//! hosts have no second Native engine, so a project that a Direct VM refuses
//! is an error there. It never moves to the pool or to Compose.
use super::{Engine, Invocation, Path, Project, config, definition, output};
use hack_vmm::host::{DirectHost, Hypervisor};
use std::{io, process::ExitCode};

const POOL_ONLY: &str = "This project or option needs the shared Native VM, which requires Apple Silicon macOS. A Direct VM on Linux runs hack.config.json projects with registry images, without builds, volumes or bind mounts. No runtime was started. To use Docker instead, run with HACK_RUNTIME_BACKEND=compose.";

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

/// Only a new boot opens the hypervisor. Status, logs and shutdown of a
/// running VM must not depend on access that the user has since lost.
pub(super) fn boot_refusal(cmd: &Invocation) -> Option<String> {
    if cmd.path != "up" {
        return None;
    }
    let host = DirectHost::current().ok()?;
    if host.hypervisor != Hypervisor::Kvm {
        return None;
    }
    host.check_access().err().map(|error| {
        format!(
            "A Direct VM needs read and write access to {}, and this user cannot open it ({error}). No VM was started. Hack does not change device permissions.",
            hack_vmm::host::KVM_DEVICE
        )
    })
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

/// Answer a Native project command that the Direct VM did not take. Other
/// projects and commands keep their existing handler.
pub(super) fn refuse_pool(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    if !matches!(
        cmd.path.as_str(),
        "up" | "down" | "restart" | "ps" | "logs" | "exec" | "run" | "pull" | "open" | "status"
    ) {
        return None;
    }
    // An unreadable or changed selection keeps its own diagnostics. Every
    // later handler selects the engine again and refuses Native on this host.
    if selects_compose_project(cmd) != Some(true) {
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
