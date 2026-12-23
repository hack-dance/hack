//! A malformed or unrecognised command must not disappear during the
//! permissive listing parser's normalization. Check the input shape as
//! well as the resulting commands before the Direct VM claims the project.
use super::{Definition, Value};

#[derive(Copy, Clone)]
enum Group {
    Startup,
    Before,
    Process,
    Finite,
}

fn singleton(policy: &Value) -> Option<()> {
    let ports = policy.get("ports")?.as_array()?;
    if ports.is_empty()
        || ports.iter().any(|v| {
            !v.as_f64()
                .is_some_and(|n| n.fract() == 0. && (1.0..=f64::from(u16::MAX)).contains(&n))
        })
    {
        return None;
    }
    for (field, value) in policy.as_object()? {
        match field.as_str() {
            "ports" => (),
            "onConflict" if matches!(value.as_str()?.trim(), "fail" | "adopt") => (),
            _ => return None,
        }
    }
    Some(())
}

fn commands(steps: &Value, group: Group) -> Option<()> {
    for step in steps.as_array()? {
        if step.is_string() {
            continue;
        }
        let process = matches!(group, Group::Process) || step["persistent"] == true;
        for (key, value) in step.as_object()? {
            match key.as_str() {
                "persistent"
                    if value
                        .as_bool()
                        .is_some_and(|p| !p || matches!(group, Group::Startup | Group::Before)) => {
                }
                "run"
                    if matches!(group, Group::Startup)
                        && step.get("command").is_none()
                        && value.is_string() => {}
                "name" | "command" | "cwd" if value.is_string() => (),
                "singleton" if process => singleton(value)?,
                _ => return None,
            }
        }
    }
    Some(())
}

pub(super) fn definition(config: &Value) -> Option<Definition> {
    if let Some(lifecycle) = config.get("lifecycle") {
        for (key, section) in lifecycle.as_object()? {
            match key.as_str() {
                "runner" if matches!(section.as_str(), Some("mux" | "supervisor")) => continue,
                "sharedHelpers" => {
                    crate::shared_host::validate(config).ok()?;
                    continue;
                }
                "processes" => {
                    commands(section, Group::Process)?;
                    continue;
                }
                "up" | "down" => (),
                _ => return None,
            }
            for (phase, steps) in section.as_object()? {
                if !matches!(phase.as_str(), "before" | "after") {
                    return None;
                }
                let group = if key == "up" && phase == "before" {
                    Group::Before
                } else {
                    Group::Finite
                };
                commands(steps, group)?;
            }
        }
    }
    let count = |value: Option<&Value>| value.and_then(Value::as_array).map_or(0, Vec::len);
    let startup = config.get("startup");
    if let Some(value) = startup {
        commands(value, Group::Startup)?;
    }
    let d = Definition::read(config);
    if !d.supported()
        || d.up_before.len() + d.processes.len()
            != count(config.pointer("/lifecycle/up/before"))
                + count(startup)
                + count(config.pointer("/lifecycle/processes"))
        || d.up_after.len() != count(config.pointer("/lifecycle/up/after"))
        || d.down_before.len() != count(config.pointer("/lifecycle/down/before"))
        || d.down_after.len() != count(config.pointer("/lifecycle/down/after"))
        || d.up_before
            .iter()
            .chain(&d.processes)
            .chain(&d.up_after)
            .chain(&d.down_before)
            .chain(&d.down_after)
            .any(|c| c.cwd.as_ref().is_some_and(|p| p.contains('\0')))
    {
        return None;
    }
    Some(d)
}
