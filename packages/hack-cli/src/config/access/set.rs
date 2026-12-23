mod value;
use super::*;
use crate::{
    config::edit::Edit, inputs::update::locked, process::QuitSignals, project::registration,
};
use std::sync::atomic::AtomicUsize;

const NOTICE: &str = "Compose and Native (preview) keep separate data. Volumes and images stay with their original engine.";

fn same_target(cmd: &Invocation, selected: &Target, engine: bool) -> Option<()> {
    let again = Target::read(cmd, engine)?;
    (selected.path == again.path
        && selected.project == again.project
        && selected.authored == again.authored)
        .then_some(())
}

fn changed(json: bool) -> io::Result<ExitCode> {
    output::failure(
        json,
        "E_PATH_CONFLICT",
        "Could not confirm the config update. Inspect the selected file before retrying.",
    )
}

fn publish_engine(
    cmd: &Invocation,
    exe: &Path,
    signal: &AtomicUsize,
    mut target: Target,
    new_engine: &'static str,
) -> Option<io::Result<ExitCode>> {
    let json = cmd.flag("json");
    if new_engine == "native"
        && let Some(reason) = if settings::pending_candidate() {
            native::host_platform_refusal()
        } else {
            native::platform_refusal()
        }
    {
        return Some(output::failure(json, "E_UNSUPPORTED_PLATFORM", &reason));
    }
    let mut edit = Edit::read(&target.path)?;
    if target.project.is_some() && edit.file.previous().is_none() {
        return Some(output::usage(
            json,
            &cmd.path,
            "Missing hack.config.json. Run: hack init",
        ));
    }
    if target.authored {
        if env::var_os("HACK_CONFIG_COMPILER_BINARY").is_some() {
            return None;
        }
        if let Some(error) = bundle::check(exe, json, signal) {
            return Some(error);
        }
        if !valid_authored(edit.file.previous()?) {
            return Some(output::usage(
                json,
                &cmd.path,
                "Validate and fix the native project file before setting its engine.",
            ));
        }
    }
    let unchanged = matches!(edit.document.at("runtime").and_then(|v|v.at("engine")),Some(Item::Text(name)) if name==new_engine);
    let next = if unchanged {
        edit.file.previous()?.to_owned()
    } else {
        if let Err(e) = edit.put(
            &["runtime".into(), "engine".into()],
            Item::Text(new_engine.into()),
        ) {
            return Some(output::usage(json, &cmd.path, &e));
        }
        let next = edit.encode()?;
        if target.authored && !valid_authored(&next) {
            return Some(output::usage(
                json,
                &cmd.path,
                "Cannot validate the updated engine in the native project file.",
            ));
        }
        next
    };
    target.document = Some(serde_json::from_str(&next).ok()?);
    let engine = selection(cmd, &target, exe)?.ok()?;
    let Ok(updated) = edit
        .file
        .publish(&next, signal, || same_target(cmd, &target, true))
    else {
        return Some(changed(json));
    };
    #[derive(Serialize)]
    struct ResultData {
        #[serde(flatten)]
        selection: Selection,
        changed: bool,
        notice: &'static str,
    }
    Some(
        if json {
            output::result(ResultData {
                selection: engine,
                changed: updated,
                notice: NOTICE,
            })
        } else {
            let headline = if updated {
                "Updated runtime.engine."
            } else {
                "No changes needed."
            };
            output::text(&format!(
                "{headline} {NOTICE} Start the project on the selected engine when ready."
            ))
        }
        .map(|()| ExitCode::SUCCESS),
    )
}

fn valid_authored(text: &str) -> bool {
    matches!(compile(text.as_bytes(), &[]), CompileResult::Success { .. })
}

fn global_only_key(path: &[String]) -> Option<String> {
    if path.first()?.as_str() != "controlPlane" {
        return None;
    }
    let name = path.get(2)?;
    match path.get(1)?.as_str() {
        "gateway" if matches!(name.as_str(), "allowWrites" | "bind" | "port") => {
            Some(format!("controlPlane.gateway.{name}"))
        }
        "extensions"
            if matches!(
                name.as_str(),
                "dance.hack.cloudflare" | "dance.hack.railway" | "dance.hack.tailscale"
            ) =>
        {
            Some(format!("controlPlane.extensions[\"{name}\"]"))
        }
        _ => None,
    }
}

fn update(
    cmd: &Invocation,
    target: &Target,
    path: &[String],
    value: Item,
    signal: &AtomicUsize,
    lease: impl Fn() -> Option<()>,
) -> io::Result<ExitCode> {
    let json = cmd.flag("json");
    let Some(mut edit) = Edit::read(&target.path) else {
        return changed(json);
    };
    if edit.file.previous().is_none() && target.project.is_some() {
        return invalid(json, "Missing hack.config.json. Run: hack init");
    }
    if target.project.is_some() && edit.document.at("schema_version").is_some() {
        // This route requires a sibling Compose file. A newly arrived
        // Native document conflicts with it, even if the writer waited.
        return inputs::conflict(json);
    }
    if !matches!(edit.document, Item::Object(_)) {
        return invalid(
            json,
            &format!("Expected {} to be an object.", target.path.display()),
        );
    }
    if let Err(error) = edit.put(path, value) {
        return invalid(json, &error);
    }
    if let [root, section, id, ..] = path
        && root == "controlPlane"
        && section == "extensions"
        && id.starts_with("dance.hack.")
        && let Item::Object(doc) = &mut edit.document
        && let Some(Item::Object(control)) = doc.get_mut(root)
    {
        control.shift_remove(id);
    }
    let Some(next) = edit.encode() else {
        return changed(json);
    };
    let Ok(updated) = edit.file.publish(&next, signal, || {
        lease()?;
        same_target(cmd, target, false)
    }) else {
        return changed(json);
    };
    if updated
        && let Some(project) = &target.project
        && let Ok(settings) = serde_json::from_str(&next)
    {
        let _ = registration::touch(project, &settings);
    }
    if json {
        output::result(json!({"changed":updated}))?;
    } else if updated {
        output::text(&format!("Updated {}", target.path.display()))?;
    } else {
        output::text("No changes needed.")?;
    }
    Ok(ExitCode::SUCCESS)
}

fn scoped(
    cmd: &Invocation,
    target: &Target,
    path: &[String],
    value: Item,
    signal: &AtomicUsize,
) -> io::Result<ExitCode> {
    if target.project.is_none() {
        return update(cmd, target, path, value, signal, || Some(()));
    }
    locked(
        &target.path,
        signal,
        cmd.flag("json"),
        || same_target(cmd, target, false),
        |owns| update(cmd, target, path, value, signal, owns),
    )
}
pub fn set(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&[
        "@key",
        "@value",
        "json",
        "global",
        "path",
        "project",
        "no-interactive",
    ]) {
        return None;
    }
    let key = settings::trim(cmd.value("@key")?);
    let raw = settings::trim(cmd.value("@value")?);
    let json = cmd.flag("json");
    let global = cmd.flag("global");
    let engine = key == "runtime.engine";
    let value = if engine {
        let Ok(Item::Text(name)) = value::parse(key, raw, global) else {
            return Some(output::usage(
                json,
                &cmd.path,
                "runtime.engine must be compose or native.",
            ));
        };
        let Some(engine) = engine_name(&name) else {
            return Some(output::usage(
                json,
                &cmd.path,
                "runtime.engine must be compose or native.",
            ));
        };
        Some(engine)
    } else {
        None
    };
    let by_path = cmd.value("path").is_some_and(|s| !s.is_empty());
    if global && (by_path || cmd.value("project").is_some()) {
        return Some(output::usage(
            json,
            &cmd.path,
            "Use --global without --path or --project.",
        ));
    }
    if by_path && cmd.value("project").is_some() {
        return Some(output::usage(
            json,
            &cmd.path,
            "Use either --path or --project (not both).",
        ));
    }
    let Some(target) = Target::read(cmd, engine) else {
        return unsupported(cmd, engine, json);
    };
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    let result = (|| {
        if let Some(wanted) = value {
            return publish_engine(cmd, exe, signal, target, wanted);
        }
        let path = key_path(key);
        if path.is_empty() {
            return Some(output::usage(
                json,
                &cmd.path,
                if key.is_empty() {
                    "Missing required argument: key"
                } else {
                    "Invalid config key."
                },
            ));
        }
        if path
            .iter()
            .any(|p| matches!(p.as_str(), "__proto__" | "prototype" | "constructor"))
        {
            return None;
        }
        let value = match value::parse(&path.join("."), raw, global) {
            Ok(value) => value,
            Err(value::Invalid::Usage(s)) => return Some(output::usage(json, &cmd.path, &s)),
            Err(value::Invalid::Closed(s)) => return Some(output::closed(json, s)),
            Err(value::Invalid::Transfer) => return None,
        };
        if !global && let Some(id) = global_only_key(&path) {
            let message = format!("Key {id} is global-only. Re-run with --global.");
            if !json {
                output::diagnostic(&format!("ERROR: {message}"));
                // A free-form extension setting can be private. Do not
                // include its argument in a suggested follow-up command.
                let example = if id.starts_with("controlPlane.gateway.")
                    && matches!(value, Item::Number(_) | Item::Bool(_))
                {
                    raw
                } else {
                    "<value>"
                };
                return Some(
                    output::text(&format!("Fix: hack config set --global '{key}' {example}"))
                        .map(|()| ExitCode::FAILURE),
                );
            }
            return Some(invalid(json, &message));
        }
        Some(scoped(cmd, &target, &path, value, signal))
    })();
    bundle::interrupted(signal).map(Ok).or(result)
}
