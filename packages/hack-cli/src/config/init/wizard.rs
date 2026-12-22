//! Ask for the mutable parts of a frozen scaffold. The terminal is restored
//! before compiler checks, any writes, and success or failure diagnostics.
use super::{
    Discovery, Draft, Plan,
    discovery::{Choice, service},
    host_error, project,
};
use crate::prompt::{Error, Prompt};
use std::{
    collections::BTreeSet,
    io::{self, Write},
};

type Result<T> = std::result::Result<T, Error>;
fn line(text: &str) -> Result<()> {
    write!(io::stdout().lock(), "{text}\r\n")?;
    Ok(())
}
fn confirm(p: &Prompt<'_>, message: &str, initial: bool) -> Result<bool> {
    let answer = p.confirm(message, initial)?;
    line("")?;
    Ok(answer)
}
fn input(
    p: &Prompt<'_>,
    field: &str,
    default: &str,
    check: impl Fn(&str) -> Option<&'static str>,
) -> Result<String> {
    if default.chars().any(char::is_control) {
        return Err(Error::Terminal);
    }
    let answer = p.text(&format!("{field} [{default}]"), false, |text| {
        let value = if text.is_empty() {
            default
        } else {
            text.trim()
        };
        if value.is_empty() {
            Some("Required")
        } else {
            check(value)
        }
    })?;
    line("")?;
    Ok(if answer.is_empty() {
        default.to_owned()
    } else {
        answer.trim().to_owned()
    })
}
pub(super) fn label(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .enumerate()
            .all(|(i, b)| b.is_ascii_lowercase() || b.is_ascii_digit() || i > 0 && b == b'-')
}

fn working_dir(p: &Prompt<'_>, name: &str) -> Result<String> {
    let relative = input(
        p,
        &format!("Working dir (relative to repo root) for \"{name}\":"),
        ".",
        |text| {
            (text.starts_with('/') || text.split('/').any(|part| part == ".."))
                .then_some("Use a repo-relative path (e.g. ., apps/api)")
        },
    )?;
    let mut value = "/app".to_owned();
    for component in relative
        .split('/')
        .filter(|part| !matches!(*part, "" | "."))
    {
        value.push('/');
        value.push_str(component);
    }
    Ok(value)
}

fn suggest(choice: Option<&Choice>, port: Option<u16>) -> String {
    let base = choice.map_or("bun run dev", |c| c.base.as_str());
    match port {
        None => base.into(),
        Some(port) if choice.is_some_and(|c| c.next) => format!("{base} -- -p {port} -H 0.0.0.0"),
        Some(port) => format!("{base} -- --port {port} --host 0.0.0.0"),
    }
}

#[derive(Default)]
struct Services {
    names: BTreeSet<String>,
    ports: BTreeSet<u16>,
    warnings: Vec<String>,
}

impl Services {
    fn add(&mut self, p: &Prompt<'_>, choice: Option<&Choice>) -> Result<Draft> {
        let mut draft = choice.map_or_else(Draft::manual, |c| c.draft.clone());
        if let Some(c) = choice {
            line(&c.title)?;
        }
        let default = service::unique(&draft.name, &mut self.names.clone());
        let role = p.choose(
            &format!("Service role for \"{default}\":"),
            &["HTTP (routed via Caddy)", "Internal (not routed via Caddy)"],
            usize::from(draft.port.is_none()),
        )?;
        let name = input(p, "docker compose service name:", &default, |value| {
            if !label(value) {
                Some("Use lowercase letters, numbers, and '-' only")
            } else if choice.is_some() && matches!(value, "redis" | "db") {
                Some("Reserved name")
            } else if self.names.contains(value) {
                Some("Duplicate")
            } else {
                None
            }
        })?;
        self.names.insert(name.clone());
        if let Some(c) = choice {
            if let Some(warning) = &c.warning {
                self.warnings.push(warning.replacen(&draft.name, &name, 1));
            }
            for comment in &mut draft.comments {
                *comment = comment.replacen(
                    &format!(": {} looks like", draft.name),
                    &format!(": {name} looks like"),
                    1,
                );
            }
        } else {
            draft.image = input(p, &format!("Image for \"{name}\":"), &draft.image, |_| None)?;
            draft.work = working_dir(p, &name)?;
        }
        draft.name = name;
        let suffix = if choice.is_some() {
            String::new()
        } else {
            format!(" for \"{}\"", draft.name)
        };
        draft.port = if role == 0 {
            let port = choice
                .and_then(|c| c.inferred)
                .unwrap_or_else(|| service::standard_port(&draft.name));
            let raw = input(
                p,
                &format!("Internal HTTP port{suffix}:"),
                &port.to_string(),
                |value| {
                    value
                        .parse::<u16>()
                        .ok()
                        .is_none_or(|v| v == 0)
                        .then_some("Invalid port")
                },
            )?;
            Some(raw.parse().map_err(|_| Error::Terminal)?)
        } else {
            None
        };
        draft.command = input(
            p,
            &format!("Container command{suffix}:"),
            &suggest(choice, draft.port),
            |_| None,
        )?;
        if let Some(original) = draft.port
            && choice.is_some()
        {
            let mut assigned = original;
            while !self.ports.insert(assigned) {
                assigned = assigned.checked_add(1).ok_or(Error::Terminal)?;
            }
            if original != assigned {
                self.warnings.push(format!(
                    "{}: port {original} was already taken — reassigned to {assigned}",
                    draft.name
                ));
                draft.port = Some(assigned);
                draft.command = suggest(choice, draft.port);
            }
        }
        Ok(draft)
    }
}

fn routes(p: &Prompt<'_>, plan: &mut Plan, discovered: bool) -> Result<()> {
    let routed = plan
        .services
        .iter()
        .filter(|d| d.port.is_some())
        .map(|d| d.name.as_str())
        .collect::<Vec<_>>();
    if routed.is_empty() {
        return Ok(());
    }
    let initial = routed
        .iter()
        .position(|&name| discovered && name == "www")
        .unwrap_or_default();
    let primary = routed[p.choose(
        &format!("Which service should be routed at https://{}?", plan.host),
        &routed,
        initial,
    )?]
    .to_owned();
    for draft in &mut plan.services {
        if draft.port.is_none() || draft.name == primary {
            continue;
        }
        let default = match draft.name.as_str() {
            name if name.contains("api") => "api",
            "web" | "www" => "www",
            s => s,
        };
        draft.label = input(
            p,
            &format!(
                "Subdomain for \"{}\" (https://<sub>.{}):",
                draft.name, plan.host
            ),
            default,
            |s| (!label(s)).then_some("Invalid subdomain"),
        )?;
    }
    Ok(())
}

pub(super) fn ask(
    p: &Prompt<'_>,
    plan: &mut Plan,
    suffix: Option<&str>,
    mut report: Discovery,
    existing_dir: bool,
) -> Result<Option<Discovery>> {
    let name = input(p, "Project name (slug):", &plan.name, |_| None)?;
    plan.name = project::slug(&name).unwrap_or_else(|| "project".into());
    if let Some(suffix) = suffix {
        plan.host = format!("{}.{suffix}", plan.name);
    }
    plan.host = input(p, "DEV_HOST:", &plan.host, host_error)?;
    plan.oauth = if confirm(
        p,
        "Enable OAuth-safe alias host (https://<project>.hack.gy)?",
        plan.oauth.is_some(),
    )? {
        Some(
            input(
                p,
                "OAuth alias TLD (optional):",
                plan.oauth.as_deref().unwrap_or("gy"),
                |v| (!label(&v.to_ascii_lowercase())).then_some("Invalid TLD label"),
            )?
            .to_ascii_lowercase(),
        )
    } else {
        None
    };
    let discovered = !report.choices.is_empty()
        && confirm(p, "Auto-discover dev scripts and generate services?", true)?;
    if existing_dir && !confirm(p, ".hack/ already exists. Overwrite scaffold files?", false)? {
        return Ok(None);
    }
    let mut edits = Services::default();
    plan.services.clear();
    if discovered {
        let items = report
            .choices
            .iter()
            .map(|c| (c.title.as_str(), c.selected))
            .collect::<Vec<_>>();
        let selected = p.multiple("Select dev scripts to include as services:", &items)?;
        if report
            .choices
            .iter()
            .enumerate()
            .all(|(i, c)| c.selected || selected.contains(&i))
        {
            report.info.clear();
        }
        for index in selected {
            plan.services
                .push(edits.add(p, Some(&report.choices[index]))?);
        }
        edits.warnings.append(&mut report.warnings);
        report.warnings = edits.warnings;
        plan.header.clone_from(&report.header);
    } else {
        report = Discovery::default();
        loop {
            plan.services.push(edits.add(p, None)?);
            if !confirm(p, "Add another service?", false)? {
                break;
            }
        }
    }
    routes(p, plan, discovered)?;
    Ok(Some(report))
}
