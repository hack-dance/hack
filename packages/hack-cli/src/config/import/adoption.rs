//! Read-only qualification of an existing Compose checkout. A conversion
//! alone is never a resource proof and a preview never stops a container.
use super::*;
use crate::config::{self, Engine, legacy};
mod layout;
mod plan;
mod probe;
mod proof;
mod runtime;
use plan::{Plan, Selection};
mod generation;
pub(crate) use generation::{Presence, presence, service};

/// Detach and pull inspect the project format before opening an adopted
/// service. An active receipt still selects native input if its file is gone.
pub(crate) fn input_conflict(cmd: &Invocation) -> Option<bool> {
    let project = crate::project::Project::adoption(cmd)?;
    let saved = presence(&project.root)?;
    if !matches!(saved, Presence::Active(_)) {
        return None;
    }
    let conflict = conflicting_files(&project)?;
    (presence(&project.root)? == saved).then_some(conflict)
}

pub(crate) fn conflicting_files(project: &crate::project::Project) -> Option<bool> {
    use crate::inputs::{self, Format};
    let legacy = inputs::document(&project.dir.join("hack.config.json"))?.is_some_and(|raw| {
        !serde_json::from_str::<Value>(&raw).is_ok_and(|doc| doc.get("schema_version").is_some())
    });
    Some(legacy || inputs::format_at(&project.root, true)? == Format::Conflict)
}

const UNAVAILABLE: &str = "unsafe_changed_or_unavailable_binding";
const MODE: &str = "unsafe_adoption_directory_mode";
const LITERAL: &str = "generated_env_override_holds_values";
const LITERAL_HELP: &str = "Refused adoption: .hack/.internal/compose.env.override.yml holds literal env values written by an earlier Hack version, and adoption would keep them on disk. Run 'hack up' once so Hack rewrites it with references only, then retry 'hack config adopt'. Values omitted.";
const MODE_HELP: &str = "Check write permissions on the project, .hack, Git and mounted folders. Only you may write to them. Private adoption folders require mode 700.";

#[derive(Serialize)]
struct Preview {
    complete: bool,
    adoption: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    containers: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    volumes: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stop: Option<&'static str>,
    fields: Vec<Field>,
}
impl Preview {
    fn refused(mut fields: Vec<Field>, code: &'static str) -> Self {
        fields.push(Field::refusal(CONFIG, "", code));
        Self {
            complete: false,
            adoption: "not_performed",
            containers: None,
            volumes: None,
            stop: None,
            fields,
        }
    }
    fn emit(self, json: bool) -> io::Result<ExitCode> {
        if json {
            output::json(&self)?;
        } else {
            let mut out = io::stdout().lock();
            writeln!(
                out,
                "Legacy adoption preview {}; no inputs or resources changed.",
                if self.complete { "complete" } else { "refused" }
            )?;
            for field in &self.fields {
                field.print(&mut out)?;
            }
            for (code, hint) in [
                (LITERAL, LITERAL_HELP),
                (MODE, MODE_HELP),
                (STORAGE, STORAGE_HELP),
            ] {
                if self.fields.iter().any(|f| f.code == code) {
                    writeln!(out, "{hint}")?;
                }
            }
        }
        Ok(if self.complete {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        })
    }
}

fn verify_again(plan: &Selection, binding: &proof::Proof, signal: &AtomicUsize) -> Option<()> {
    plan.fresh()?;
    if &proof::observe(&plan.plan, signal)? != binding {
        return None;
    }
    plan.fresh()
}
fn qualify(selected: Selection, stop: bool, signal: &AtomicUsize) -> Preview {
    let plan = &selected.plan;
    // Acquisition and resolution each recheck the saved binding. Until
    // both checks pass the fields do not belong to a stable preparation.
    let Some(binding) = proof::observe(plan, signal)
        .filter(|binding| verify_again(&selected, binding, signal).is_some())
    else {
        return Preview::refused(vec![], UNAVAILABLE);
    };
    if verify_again(&selected, &binding, signal).is_none() {
        return Preview::refused(vec![], UNAVAILABLE);
    }
    if !plan.eligible() {
        return Preview::refused(
            selected.plan.fields,
            "selection_outside_retained_container_slice",
        );
    }
    if !compiled(&plan.candidate) {
        return Preview::refused(selected.plan.fields, "candidate_compiler_refused");
    }
    let Some(states) =
        runtime::hashes(plan, &binding, signal).and_then(|_| runtime::states(&binding, signal))
    else {
        return Preview::refused(selected.plan.fields, UNAVAILABLE);
    };
    if states.values().any(|s| {
        s.paused
            || s.running && !stop
            || !matches!(s.status.as_str(), "created" | "running" | "exited")
    }) {
        return Preview::refused(selected.plan.fields, "original_containers_must_be_stopped");
    }
    if verify_again(&selected, &binding, signal).is_none() {
        return Preview::refused(selected.plan.fields, UNAVAILABLE);
    }
    Preview {
        complete: true,
        adoption: "not_performed",
        containers: Some(binding.containers.len()),
        volumes: Some(binding.volumes.len()),
        stop: Some(if stop { "requested" } else { "not_requested" }),
        fields: selected.plan.fields,
    }
}

fn backend(cmd: &Invocation, root: &Path) -> Option<Engine> {
    if cmd.flag("recover")
        || matches!(
            settings::var("HACK_RUNTIME_BACKEND")?.as_str(),
            "native" | "compose"
        )
    {
        return Some(config::configured_engine(None)?.unwrap_or(Engine::Compose));
    }
    let selected = match legacy::discover(root) {
        Some(legacy::Family::Compose(p)) => {
            crate::inputs::document(&p.dir.join("hack.config.json"))?
                .and_then(|s| serde_json::from_str(&s).ok())
        }
        Some(legacy::Family::Absent) => None,
        None if !crate::inputs::absent(
            &root.join(".hack/.internal/legacy-compose-adoption-v1"),
        ) =>
        {
            None
        }
        _ => return None,
    };
    Some(config::configured_engine(selected.as_ref())?.unwrap_or(Engine::Compose))
}

pub(crate) fn run(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&[
        "path",
        "dry-run",
        "stop",
        "recover",
        "rollback",
        "branch",
        "json",
        "no-interactive",
    ]) {
        return None;
    }
    let root = settings::absolute(Path::new(cmd.value("path").unwrap_or(".")))?;
    let machine = cmd.flag("json");
    if backend(cmd, &root)? == Engine::Native {
        let mut rerun = String::from("hack config adopt");
        for arg in ["dry-run", "rollback", "recover", "stop"] {
            if cmd.flag(arg) {
                rerun.push_str(" --");
                rerun.push_str(arg);
            }
        }
        return Some(output::failure(
            machine,
            "E_NATIVE_PROJECT_UNSUPPORTED",
            &format!(
                "Native project configuration currently requires the Compose backend. The selected runtime was not changed. Rerun with HACK_RUNTIME_BACKEND=compose, for example: HACK_RUNTIME_BACKEND=compose {rerun}"
            ),
        ));
    }
    if cmd.flag("stop") && cmd.flag("rollback") {
        return Some(output::usage(
            cmd.flag("json"),
            &cmd.path,
            "Use --stop separately from --rollback.",
        ));
    }
    if !cmd.flag("dry-run") {
        return generation::run(cmd, &root);
    }
    if cmd.flag("recover") || cmd.flag("rollback") {
        return Some(output::usage(
            cmd.flag("json"),
            &cmd.path,
            "Use --dry-run separately from --rollback or --recover.",
        ));
    }
    if cmd.value("branch").is_some() {
        return Some(output::usage(
            cmd.flag("json"),
            &cmd.path,
            "Branch-selected adoption preview is unavailable; omit --dry-run for the saved owner.",
        ));
    }
    if std::env::var_os("HACK_CONFIG_COMPILER_BINARY").is_some() {
        return None;
    }
    let signals = QuitSignals::listen().ok()?;
    let result = match Selection::select(&root) {
        Ok(None) => return None,
        Err(code) => Preview::refused(vec![], code),
        Ok(Some(plan)) => qualify(plan, cmd.flag("stop"), &signals.status),
    };
    if let Some(exit) = super::super::bundle::interrupted(&signals.status) {
        return Some(Ok(exit));
    }
    Some(result.emit(machine))
}
