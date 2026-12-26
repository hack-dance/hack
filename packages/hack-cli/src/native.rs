//! Explicit native commands share admission and state readers with the
//! installed runtime. A development override can select a different protocol,
//! so that executable keeps ownership of the request.
pub(crate) mod admission;
mod binary;
pub(crate) mod boot;
pub(crate) mod direct;
pub(crate) mod inventory;
mod sessions;
pub(crate) use binary::RuntimeFile;
pub(crate) mod https;
pub(crate) mod machine;
pub(crate) mod preflight;
mod recover;
mod setup;
pub(crate) use setup::guidance as setup_guidance;
mod share;

use crate::{cli::Invocation, disk, output, settings};
use hack_runtime_core::{CandidateError, provider::temp_aliases};
use serde::Serialize;
use std::{
    env, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::ExitCode,
};

pub(crate) const PREVIEW_NOTICE: &str = "Native engine (preview): Apple Silicon macOS; Linux KVM development builds. Setup and limits: https://github.com/hack-dance/hack/blob/main/docs/versions/v5/install.md#turn-on-the-native-engine-preview";

/// The Native command protocol accepts a wider set of service names than
/// the Direct VM planner. Keep that distinction for argument diagnostics.
pub(crate) fn service_name(service: &str) -> bool {
    (1..=128).contains(&service.len())
        && service
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

/// Match the TypeScript Native argument contract before checking a
/// particular guest's narrower limits. The command stays borrowed until
/// its backend has been selected.
pub(crate) struct Arguments<'a> {
    pub service: &'a str,
    pub argv: Vec<&'a str>,
    pub workdir: Option<&'a str>,
}

impl<'a> Arguments<'a> {
    pub fn parse(cmd: &'a Invocation) -> Option<Self> {
        Self::with_service_default(cmd).filter(|args| !args.argv.is_empty())
    }

    // Legacy one-offs can omit argv to select the service's command.
    pub fn with_service_default(cmd: &'a Invocation) -> Option<Self> {
        let service = cmd.value("@service")?;
        let workdir = cmd.value("workdir");
        let argv = cmd.values("@cmd").collect::<Vec<_>>();
        if !service_name(service)
            || (argv.is_empty() && cmd.path != "run")
            || argv.first().is_some_and(|arg| arg.is_empty())
            || argv.len() > 256
            || argv
                .iter()
                .any(|arg| arg.len() > 16 * 1024 || arg.contains('\0'))
            || argv.iter().map(|arg| arg.len()).sum::<usize>() > 64 * 1024
            || workdir
                .is_some_and(|dir| !dir.starts_with('/') || dir.len() > 4096 || dir.contains('\0'))
        {
            return None;
        }
        Some(Self {
            service,
            argv,
            workdir,
        })
    }
}

/// Keep receipts and error messages separate. Never format a path or provider
/// detail from a failed response into a public diagnostic.
pub(crate) fn failed(error: CandidateError) -> String {
    let mut message = format!(
        "Native runtime request failed ({}); inspect owned state before retrying.",
        error.code
    );
    if error.message_fixed {
        message.push_str(" Runtime: ");
        message.push_str(&error.message);
    }
    message
}

pub(crate) const INVALID_VMM: &str =
    "HACK_NATIVE_VMM must be 'hack-vmm' (or unset); 'smolvm' has been removed.";

fn runtime_settings() -> Result<(), &'static str> {
    if !default_vmm() {
        return Err(INVALID_VMM);
    }
    boot::reclaim_enabled().map(|_| ())
}

/// The runtime recognizes the empty selector and the explicit default.
/// Do not trim the variable or turn malformed bytes into an empty value.
pub(crate) fn default_vmm() -> bool {
    use hack_runtime_core::provider::VmBackendKind;
    matches!(
        VmBackendKind::from_environment(),
        Ok(VmBackendKind::HackVmm)
    )
}

pub(crate) fn component_override() -> bool {
    [
        "HACK_VMM_BINARY",
        "HACK_VMM_LIBKRUN",
        "HACK_VM_AGENT_BINARY",
        "HACK_IMAGE_STORE_BINARY",
    ]
    .iter()
    .any(|key| env::var_os(key).is_some())
}

/// Custom transports require the full provider configuration and forwarding.
pub(crate) fn standard_transport() -> Option<()> {
    (runtime_settings().is_ok()
        && !component_override()
        && env::var_os("HACK_STEP_STORE").is_none())
    .then_some(())
}

/// Setup and runtime requests share the system environment, but setup's
/// installer has its own allowlist and receives no VM launch options.
fn child(binary: &Path, home: &Path) -> std::process::Command {
    let mut command = std::process::Command::new(binary);
    command.env_clear().stdin(std::process::Stdio::null());
    for key in ["PATH", "HOME", "TMPDIR", "USER", "LOGNAME"] {
        if let Some(value) = env::var_os(key) {
            command.env(key, value);
        }
    }
    command.arg("--candidate-root").arg(home);
    command
}

/// A runtime request inherits only the host settings in its wire contract.
/// In particular, do not leak project environment or candidate launch flags.
pub(crate) fn runtime_command(
    binary: &Path,
    home: &Path,
    args: &[impl AsRef<std::ffi::OsStr>],
) -> Result<std::process::Command, &'static str> {
    let mut command = child(binary, home);
    if let Some(group) = args.first() {
        let family = group.as_ref();
        if family == "runtime" || family == "graph" || family == "direct-vmm" {
            if !default_vmm() {
                return Err(INVALID_VMM);
            }
            if env::var_os("HACK_NATIVE_VMM").is_some_and(|v| !v.is_empty()) {
                command.env("HACK_NATIVE_VMM", "hack-vmm");
            }
        }
        boot::apply_reclaim(&mut command, family, env::var_os(boot::RECLAIM).as_deref())?;
        boot::apply_balloon(
            &mut command,
            family,
            env::var_os(boot::BALLOON_RECLAIM_ENV).as_deref(),
        );
    }
    command.args(args);
    Ok(command)
}

fn runtime_paths(exe: &Path) -> Option<Vec<PathBuf>> {
    let dir = exe.parent()?;
    let configured = settings::var("HACK_ASSETS_DIR")?;
    let mut paths = Vec::new();
    if Path::new(&configured).is_absolute() {
        paths.push(Path::new(&configured).join("native/hack-native"));
    }
    paths.push(dir.join("assets/native/hack-native"));
    paths.push(dir.parent()?.join("assets/native/hack-native"));
    paths.push(dir.join("hack-native"));
    Some(paths)
}

/// Availability describes installed layouts, including a user asset store.
/// It grants no authority to open that store or call it as a bundled runtime.
pub fn installed(exe: &Path) -> Option<bool> {
    if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        return Some(false);
    }
    let mut paths = runtime_paths(exe)?;
    paths.push(settings::home()?.join("assets/native/hack-native"));
    let home = PathBuf::from(settings::var("HOME")?);
    if home.is_absolute() {
        paths.push(home.join(".hack/assets/native/hack-native"));
    }
    Some(paths.iter().any(|p| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }))
}

pub fn bundled(exe: &Path) -> Option<PathBuf> {
    if let Some((_, expected)) = crate::standard::bound_runtime() {
        let actual = crate::standard::binary(exe, crate::standard::identity()?)?;
        return (actual == expected).then_some(actual);
    }
    let dir = exe.parent()?;
    let binary = settings::var("HACK_NATIVE_BINARY")?;
    let path = runtime_paths(exe)?.into_iter().find(|p| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })?;
    if !binary.is_empty() && Path::new(&binary) != path {
        return None;
    }
    // Respect custom asset roots. The adjacent runtime and the public release
    // layouts are the ones compiled from this same source.
    if ![
        dir.join("hack-native"),
        dir.join("assets/native/hack-native"),
        dir.parent()?.join("assets/native/hack-native"),
    ]
    .contains(&path)
    {
        return None;
    }
    Some(path)
}

fn architecture() -> &'static str {
    match env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    }
}

pub fn platform_refusal() -> Option<String> {
    if settings::var("HACK_NATIVE_BINARY").is_none_or(|v| !v.is_empty()) {
        return None;
    }
    host_platform_refusal()
}

/// The runtime.engine selector runs in the caller's environment before
/// the candidate launcher makes its runtime binary available.
pub(crate) fn host_platform_refusal() -> Option<String> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        return None;
    }
    let os = if cfg!(target_os = "macos") {
        "macOS"
    } else {
        env::consts::OS
    };
    let arch = architecture();
    Some(format!(
        "Native (preview) supports Apple Silicon macOS only. This host is {os} {arch}. Run with HACK_RUNTIME_BACKEND=compose."
    ))
}

/// Engine selection may borrow a caller's project registration. Once
/// Native owns the request, use the same CLI home as the candidate launcher.
pub(crate) fn selected_cli_home() -> Option<PathBuf> {
    settings::activated_cli_home().ok()?.or_else(settings::home)
}

pub(crate) fn lifecycle_child(command: &mut std::process::Command) -> Option<()> {
    command.env("HACK_RUNTIME_BACKEND", "native");
    if settings::pending_candidate() {
        if let Some(home) = settings::activated_cli_home().ok()? {
            command
                .env("HACK_HOME", home)
                .env_remove("HACK_GLOBAL_CONFIG_PATH");
        }
        command.env("HACK_NATIVE_HOME", selected_home()?);
    }
    Some(())
}

pub fn selected_home() -> Option<PathBuf> {
    if let Some((home, _)) = crate::standard::bound_runtime() {
        return (settings::native_home()? == home).then(|| home.to_owned());
    }
    if settings::pending_candidate() {
        let managed = settings::var("HACK_CANDIDATE_NATIVE_HOME")?;
        if !managed.is_empty() {
            let selected = settings::var("HACK_NATIVE_HOME")?;
            return (selected.is_empty() || selected == managed).then(|| PathBuf::from(managed));
        }
    }
    settings::native_home()
}

pub fn run(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    if cmd.path == "exec-sessions" {
        return sessions::run(cmd, exe);
    }
    if cmd.path == "native prepare-share" {
        return share::run(cmd, exe);
    }
    let json = cmd.flag("json");
    let fix = cmd.flag("fix");
    let unverified = cmd.flag("include-unverified-volumes");
    if unverified && !fix {
        return Some(output::failure(
            json,
            "E_USAGE",
            "--include-unverified-volumes requires --fix.",
        ));
    }
    if let Some(message) = platform_refusal() {
        if matches!(cmd.path.as_str(), "native setup" | "native recover") {
            let platform = if cfg!(target_os = "macos") {
                "darwin"
            } else {
                env::consts::OS
            };
            return Some(output::with_detail(
                json,
                "E_UNSUPPORTED_PLATFORM",
                &message,
                serde_json::json!({
                    "platform":platform, "arch":architecture()
                }),
            ));
        }
        return Some(output::failure(json, "E_UNSUPPORTED_PLATFORM", &message));
    }
    let binary = bundled(exe)?;
    let home = selected_home()?;
    if cmd.path != "native setup"
        && let Err(message) = runtime_settings()
    {
        return Some(output::failure(json, "E_CONFIG_INVALID", message));
    }
    match cmd.path.as_str() {
        "native recover" => recover::run(cmd, exe, &home, binary),
        "native setup" => setup::run(cmd, exe, &home, &binary),
        "native disk-usage" => disk::run(&home, json),
        "native temp-aliases" => Some(aliases(temp_aliases::sweep(fix, unverified), json)),
        _ => None,
    }
}

fn aliases(report: temp_aliases::Report, json: bool) -> io::Result<ExitCode> {
    let temp_aliases::Report {
        dangling,
        removed,
        uncertain_volume,
        incomplete,
    } = report;
    if json {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Summary {
            dangling: Vec<String>,
            removed: Vec<String>,
            uncertain_volume: Vec<String>,
            incomplete: bool,
        }
        output::text(&serde_json::to_string(&Summary {
            dangling,
            removed,
            uncertain_volume,
            incomplete,
        })?)?;
    } else {
        for name in &dangling {
            let state = if removed.contains(name) {
                "Removed"
            } else {
                "Dangling"
            };
            output::text(&format!("{state} {name}"))?;
        }
        for name in &uncertain_volume {
            if removed.contains(name) {
                output::text(&format!("Removed {name}"))?;
            } else {
                output::text(&format!(
                    "Cannot tell for {name} (volume not mounted, or home deleted)."
                ))?;
            }
        }
        if incomplete {
            output::text("Temporary alias scan was incomplete.")?;
        } else if dangling.is_empty() && uncertain_volume.is_empty() {
            output::text("No old dangling provider HOME aliases found.")?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Follow the setup reader's search order for an explicit observation.
/// Availability alone never selects Native as a project's default.
pub(crate) fn observation_binary(exe: &Path) -> Option<PathBuf> {
    if platform_refusal().is_some() {
        return None;
    }
    let explicit = settings::var("HACK_NATIVE_BINARY")?;
    if !explicit.trim().is_empty() {
        let file = PathBuf::from(explicit.trim());
        return file.is_absolute().then_some(file);
    }
    let mut paths = runtime_paths(exe)?;
    if let Some(home) = settings::home() {
        paths.push(home.join("assets/native/hack-native"));
    }
    let base = PathBuf::from(settings::var("HOME")?);
    if base.is_absolute() {
        paths.push(base.join(".hack/assets/native/hack-native"));
    }
    paths.into_iter().find(|p| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}
