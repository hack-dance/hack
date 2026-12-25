//! The ordinary doctor for a Compose-file project that explicitly selects
//! Native on Linux, where a development bundle runs Direct VMs and there is
//! no shared pool. It reads files and opens the KVM device. It asks no
//! runtime, guest or container engine for anything and reads no key or secret.
use super::*;
use crate::native::direct::host;
use hack_runtime_core::{Candidate, provider::setup::validate_home_path};
use std::path::PathBuf;

/// Checks that need a pool, a running VM or a secret. Name them so that a
/// short report cannot be read as a complete one.
const UNCHECKED: &str = "Not checked for a Direct VM: free memory and disk, whether libkrun loads, image downloads, the environment key, stored secrets, and a VM that is already running (use hack ps). The shared pool, its image builder and Hack's HTTPS routes do not run on Linux, so their checks were skipped.";

struct Selected<'a> {
    project: &'a Project,
    start: &'a Path,
    settings: Value,
    source: &'static str,
    binary: PathBuf,
}

impl<'a> Selected<'a> {
    /// A named runtime, a candidate, a release and a custom transport each
    /// keep their existing owner. Decide before the first observation.
    fn read(exe: &Path, project: &'a Project, start: &'a Path) -> Option<Self> {
        if !host::without_pool(exe)
            || native::platform_refusal().is_none()
            || standard::identity().is_some()
        {
            return None;
        }
        native::standard_transport()?;
        let settings = Compose::settings(project, start)?;
        if config::configured_engine(Some(&settings))? != Some(Engine::Native) {
            return None;
        }
        Some(Self {
            project,
            start,
            source: legacy::source(&settings)?,
            settings,
            binary: native::bundled(exe)?,
        })
    }

    fn unchanged(&self, exe: &Path) -> bool {
        self.project.unchanged()
            && Self::read(exe, self.project, self.start)
                .is_some_and(|now| now.settings == self.settings && now.binary == self.binary)
    }
}

fn setup(audit: &mut Audit, exe: &Path, binary: &Path, home: Option<&Path>) {
    let start = Instant::now();
    let mut problems = Vec::new();
    match home {
        None => problems.push("HACK_NATIVE_HOME must be an absolute path.".to_owned()),
        Some(home) => {
            // The first start creates a missing home under the same rules.
            if validate_home_path(home).is_err()
                || (!crate::inputs::absent(home) && Candidate::discover_installed(home).is_err())
            {
                problems.extend(native::setup_guidance(exe, InstallationState::UnsafeHome));
            }
            problems.extend(host::start_problems(binary, home));
        }
    }
    let (status, detail) = if problems.is_empty() {
        (
            "ok",
            format!(
                "{} The bundle's programs are present, and this user can open {}.",
                crate::doctor::preflight::DIRECT_SETUP,
                hack_vmm::host::KVM_DEVICE
            ),
        )
    } else {
        ("error", problems.join(" "))
    };
    audit.record("native runtime setup", start, status, detail);
    // The closed "unknown" state means that the runtime was not asked.
    audit.record("native start capacity", Instant::now(), "warn", UNCHECKED)["nativeStartCapacity"] = json!({"state":"unknown","diskFreeBytes":null,"diskRequiredBytes":null,"firstStart":null,
            "memoryAvailableBytes":null,"memoryRequiredBytes":null,"reasons":[]});
}

pub(in crate::doctor) fn run(
    cmd: &Invocation,
    exe: &Path,
    project: &Project,
    start: &Path,
) -> Option<io::Result<ExitCode>> {
    let selected = Selected::read(exe, project, start)?;
    let signals = QuitSignals::listen().ok()?;
    inspect(cmd, exe, &selected, &signals).or_else(|| interrupted_exit(&signals.status).map(Ok))
}

fn inspect(
    cmd: &Invocation,
    exe: &Path,
    selected: &Selected<'_>,
    signals: &QuitSignals,
) -> Option<io::Result<ExitCode>> {
    let signal = &signals.status;
    let project = selected.project;
    let json = cmd.flag("json");
    let user = settings::absolute(Path::new(&settings::var("HOME")?))?;
    let cli_home = settings::absolute(&settings::home()?)?;
    let global = settings::absolute(&settings::config_path()?)?;
    let native_home = native::selected_home();
    let mut audit = Audit::default();
    install::machine(&mut audit, cmd, exe, signal.clone())?;
    let parts: [&dyn Fn(&mut Audit); 3] = [
        &|audit| setup(audit, exe, &selected.binary, native_home.as_deref()),
        &|audit| {
            let check = legacy::Check::prepare(project, selected.start, exe, signal);
            legacy::review(audit, project, check.as_ref(), native_home.as_deref());
        },
        &|audit| {
            binaries::observe_installs(audit, exe, &user, &cli_home, signal, &project.root);
            projects(audit, &global);
        },
    ];
    for part in parts {
        if let Some(code) = interrupted_exit(signal) {
            return Some(Ok(code));
        }
        part(&mut audit);
    }
    let unchanged = selected.unchanged(exe);
    if let Some(code) = interrupted_exit(signal) {
        return Some(Ok(code));
    }
    if !unchanged {
        return Some(output::failure(
            json,
            "E_CONFIG_INVALID",
            "The project or its Native selection changed during doctor. Run the check again.",
        ));
    }
    Some(audit.native(selected.source, false, json))
}
