//! Add a named, initially empty overlay. This operation never resolves a
//! project key, interpolates existing values or overwrites a layer.
use super::{write::Write, *};

const INVALID_NAME: &str = "Invalid overlay name. Overlay names must match ^[a-z0-9]+(-[a-z0-9]+)*$; base, default, none and local are reserved.";
const CHANGED: &str =
    "Could not confirm the env layer update. Check hack env overlay list before retrying.";

fn conflict(machine: bool, path: &Path) -> io::Result<ExitCode> {
    output::failure(
        machine,
        "E_PATH_CONFLICT",
        &format!(
            "Overlay already exists: {}. Nothing was changed.",
            path.display()
        ),
    )
}

pub fn menu(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&["no-interactive"]) {
        return None;
    }
    let printed = match cmd.path.as_str() {
        "env overlay" => output::display::commands(
            "Env overlay commands",
            &[
                "hack env overlay list [--json]",
                "hack env overlay add <name> [--json]",
            ],
        ),
        "env backend" => output::display::commands(
            "Env backend commands",
            &[
                "hack env backend status [--json]",
                "hack env backend use <keychain|encrypted_file|cloud> [--store-path <path>] [--provider <aws|gcp|azure|vault>] [--secret-project <id>] [--secret-prefix <prefix>]",
            ],
        ),
        _ => return None,
    };
    Some(printed.map(|()| ExitCode::SUCCESS))
}

pub fn add(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&["path", "project", "json", "@name", "no-interactive"]) {
        return None;
    }
    let machine = cmd.flag("json");
    let name = settings::trim(cmd.value("@name")?);
    if name.len() > 128 {
        return None;
    }
    if resolve::overlay(name).flatten().as_deref() != Some(name) || name == "local" {
        return Some(output::usage(machine, &cmd.path, INVALID_NAME));
    }
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    let result = (|| {
        let selected = match Selection::resolve(cmd, signal)? {
            Ok(p) => p,
            Err(failure) => return Some(failure.report(machine)),
        };
        if selected.authored
            && let Some(error) = bundle::check(exe, machine, signal)
        {
            return Some(error);
        }
        super::migration::automatic::run(
            cmd,
            signal,
            selected,
            || Ok(()),
            |selected, early| {
                let filename = format!("hack.env.{name}.yaml");
                let plan = Write::prepare(
                    cmd,
                    selected,
                    &filename,
                    write::Destination::Overlay,
                    signal,
                )?;
                if plan.before.text.is_some() {
                    if early.is_some() {
                        return Some(output::failure(
                            machine,
                            "E_PATH_CONFLICT",
                            &format!(
                                "Overlay already exists: {}. The legacy env migration ran first; no overlay was created.",
                                plan.path.display()
                            ),
                        ));
                    }
                    return Some(conflict(machine, &plan.path));
                }
                Some(create(plan, name, signal, machine))
            },
        )
    })();
    bundle::interrupted(signal).map(Ok).or(result)
}

fn create(
    plan: Write<'_>,
    name: &str,
    signal: &AtomicUsize,
    machine: bool,
) -> io::Result<ExitCode> {
    let body = yaml::Document::read(name, None)
        .expect("empty overlay")
        .encode();
    if plan.publish(&body, signal).is_err() {
        return output::failure(machine, "E_PATH_CONFLICT", CHANGED);
    }
    let Some(created) = plan
        .selected
        .overlays(signal)
        .and_then(|rows| rows.into_iter().find(|row| row.name == name && row.exists))
        .filter(|row| inputs::document(&row.path).flatten().as_deref() == Some(&body))
    else {
        return output::failure(machine, "E_PATH_CONFLICT", CHANGED);
    };
    let root = &plan.selected.project.root;
    let committed_path_ignored = worktree::ignored(root, &created.path, signal);
    let local_path_ignored = worktree::ignored(root, &created.local_path, signal);
    if let Some(code) = bundle::interrupted(signal) {
        return Ok(code);
    }
    if machine {
        #[derive(Serialize)]
        struct Report {
            project: String,
            created: Overlay,
            committed_path_ignored: Option<bool>,
            local_path_ignored: Option<bool>,
            schema: &'static str,
        }
        output::result(Report {
            project: plan.selected.name,
            created,
            committed_path_ignored,
            local_path_ignored,
            schema: "hack.env-overlays.v1",
        })?;
    } else {
        output::text(&format!("Created .hack/hack.env.{name}.yaml"))?;
        if committed_path_ignored == Some(true) {
            output::diagnostic(
                "WARN: git ignores the new overlay file, so it will not be committed. Check your .gitignore rules.",
            )
        }
        if local_path_ignored == Some(false) {
            output::diagnostic(
                "WARN: git does not ignore the overlay's machine-local layer. Run hack doctor --fix to restore .hack/.gitignore.",
            )
        }
    }
    Ok(ExitCode::SUCCESS)
}
