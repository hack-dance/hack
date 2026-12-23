//! A legacy env_file is service-scoped. Migrating it into a global
//! environment must preserve both its audience and Compose precedence.
use super::{
    dotenv::{self, Files},
    *,
};
use serde_yaml_ng::Value;

pub(super) fn names(text: &str) -> Option<Vec<String>> {
    let doc: Value = serde_yaml_ng::from_str(text).ok()?;
    let services = doc.get("services")?.as_mapping()?;
    services
        .keys()
        .map(|k| {
            let s = k.as_str()?;
            (!s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)))
            .then(|| s.to_owned())
        })
        .collect()
}

struct Service {
    label: String,
    listed: Vec<String>,
    environment: BTreeSet<String>,
}

fn environment(value: Option<&Value>) -> Option<BTreeSet<String>> {
    match value {
        None | Some(Value::Null) => Some(BTreeSet::new()),
        Some(Value::Mapping(m)) => m.keys().map(|k| k.as_str().map(str::to_owned)).collect(),
        Some(Value::Sequence(s)) => s
            .iter()
            .map(|v| {
                let line = v.as_str()?;
                Some(settings::trim(line.split_once('=').map_or(line, |(k, _)| k)).to_owned())
            })
            .collect(),
        _ => None,
    }
}

fn service(
    name: &str,
    input: &mut Value,
    files: &Files,
    unchecked: &mut Vec<String>,
) -> Outcome<Service> {
    let label = format!("\"{name}\"");
    let environment = environment(input.get("environment")).ok_or(Failure::Transfer)?;
    let fields = input.as_mapping_mut().ok_or(Failure::Transfer)?;
    if fields.contains_key("extends") {
        unchecked.push(format!("extends in {label}"))
    }
    if fields.contains_key("<<") {
        return Err(Failure::Transfer);
    }
    let mut listed = vec![];
    if let Some(config) = fields.remove("env_file") {
        let paths = config
            .as_sequence()
            .map_or(std::slice::from_ref(&config), Vec::as_slice);
        if paths.is_empty() {
            return Err(Failure::Transfer);
        }
        for entry in paths {
            let path = entry
                .as_str()
                .or_else(|| entry.get("path")?.as_str())
                .ok_or(Failure::Transfer)?;
            let file = path.strip_prefix("./").unwrap_or(path);
            if path.contains('$') {
                unchecked.push(format!("a variable env_file path in {label}"))
            } else if path.starts_with('~') {
                unchecked.push(format!("a home-relative env_file path in {label}"))
            } else if !files.contains_key(file) {
                return Err(Failure::Transfer);
            }
            if listed.iter().any(|s| s == file) {
                unchecked.push(format!("a repeated env_file entry in {label}"))
            }
            if entry.get("format").is_some() {
                unchecked.push(format!("an env_file format in {label}"))
            }
            listed.push(file.to_owned());
        }
    }
    Ok(Service {
        label,
        listed,
        environment,
    })
}

fn check_selection(files: &Files, services: &[Service], selected: Option<&str>) -> Outcome<()> {
    let unselected: Vec<_> = files
        .keys()
        .filter(|s| {
            s.as_str() != ".env"
                && Some(s.as_str()) != selected
                && services.iter().any(|v| v.listed.contains(s))
                && dotenv::changed(files, s).next().is_some()
        })
        .map(|s| format!("\"{s}\""))
        .collect();
    if !unselected.is_empty() {
        let which = if unselected.len() == 1 {
            "that overlay"
        } else {
            "those overlays"
        };
        return Err(invalid(format!(
            r#"Compose env_file uses {}, but a launch without --env would not select {}, so the service would lose its values. Set env.defaultOverlay to the overlay every launch should use, or move its values out of the file and set them with `hack env set --env <name> --service` after migrating, then retry."#,
            unselected.join(", "),
            which
        )));
    }
    Ok(())
}

fn check_audience(
    files: &Files,
    services: &[Service],
    selected: Option<&str>,
    declared: bool,
) -> Outcome<()> {
    let mut missing = vec![];
    for name in files.keys() {
        if dotenv::changed(files, name).next().is_none() {
            continue;
        }
        let mut absent: Vec<_> = services
            .iter()
            .filter(|s| !s.listed.contains(name))
            .map(|s| s.label.as_str())
            .collect();
        absent.sort_unstable();
        if !absent.is_empty() {
            let verb = if absent.len() == 1 { "does" } else { "do" };
            missing.push(format!(
                "{} {verb} not list \"{name}\" in env_file",
                absent.join(", ")
            ))
        }
    }
    let mut order = vec![];
    for s in services {
        let mut had = BTreeMap::new();
        for name in &s.listed {
            had.extend(&files[name]);
        }
        let mut gained = vec![];
        for (key, base) in &files[".env"] {
            match had.get(key) {
                None => gained.push(format!("\"{key}\"")),
                Some(value) => {
                    let expected = selected
                        .and_then(|name| files.get(name)?.get(key))
                        .unwrap_or(base);
                    if *value != expected {
                        order.push(format!("\"{key}\" in {}", s.label))
                    }
                }
            }
        }
        if !gained.is_empty() {
            gained.sort();
            missing.push(format!(
                "{} lists no legacy file that sets {}",
                s.label,
                gained.join(", ")
            ))
        }
    }
    if !declared && !missing.is_empty() {
        missing.sort();
        return Err(invalid(format!(
            r#"{}. Migrated values are global and reach every service, so those services would receive values they never had, including a value that today only feeds Compose interpolation. List the file in env_file for each service that may have its values (an overlay must also be env.defaultOverlay), or move the values out of it and set them with `hack env set --service` after migrating, adding `--env <name>` for an overlay. A value Compose interpolates can't be set per service, because service values don't reach interpolation: keep it in your shell, or list the file. Then retry."#,
            missing.join("; ")
        )));
    }
    if !order.is_empty() {
        order.sort();
        return Err(invalid(format!(
            r#"the order of Compose env_file gives {} a different value from the migrated layers, where the default overlay wins over .hack/.env. List .env before the overlay, or make the files agree, then retry."#,
            order.join(", ")
        )));
    }
    Ok(())
}

fn tool_key(key: &str) -> bool {
    ["DOCKER_", "BUILDKIT_", "BUILDX_"]
        .iter()
        .any(|prefix| key.starts_with(prefix))
        || matches!(
            key,
            "HTTP_PROXY"
                | "HTTPS_PROXY"
                | "NO_PROXY"
                | "ALL_PROXY"
                | "SOURCE_DATE_EPOCH"
                | "HOME"
                | "PATH"
        )
}

fn check_precedence(
    doc: &Value,
    services: &[Service],
    files: &Files,
    selected: Option<&str>,
    unchecked: &[String],
) -> Outcome<()> {
    let keys: BTreeSet<_> = files.values().flat_map(|v| v.keys()).collect();
    let tools: Vec<_> = keys
        .iter()
        .filter(|k| tool_key(k))
        .map(|k| format!("\"{k}\""))
        .collect();
    if !tools.is_empty() {
        return Err(invalid(format!(
            r#"the legacy .env files set {}, which Docker, its build tools or the process read from their environment. After the migration these would reach the Docker client as well as the services. Set them for one service with `hack env set --service --local` after migrating, or in your shell, and remove them from the legacy file, then retry."#,
            tools.join(", ")
        )));
    }
    if !unchecked.is_empty() {
        if keys.is_empty() {
            return Err(Failure::Transfer);
        }
        return Err(invalid(format!(
            r#"Compose uses {}, so the migration cannot tell which values services receive from the legacy .env files. Write those services' env_file entries directly in docker-compose.yml, each file once, with a plain path and no format, and remove any !reset or !override text (a comment or value containing it also matches), then retry."#,
            unchecked.join(", ")
        )));
    }
    let mut conflicts = vec![];
    for s in services {
        for key in s.environment.iter().filter(|k| keys.contains(k)) {
            conflicts.push(format!("\"{key}\" in {}", s.label))
        }
    }
    if !conflicts.is_empty() {
        conflicts.sort();
        return Err(invalid(format!(
            r#"Compose environment sets {}, which the legacy .env files also set; after the migration the .env value would override the Compose value. Remove the key from the legacy .env file or overlay that sets it, or from that service's environment, then retry."#,
            conflicts.join(", ")
        )));
    }
    if let Some(name) = selected {
        let json = serde_json::to_string(doc).map_err(|_| Failure::Transfer)?;
        let words: BTreeSet<_> = json
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .collect();
        let mut keys: Vec<_> = dotenv::changed(files, name)
            .filter(|(k, _)| k.starts_with("COMPOSE_") || words.contains(k.as_str()))
            .map(|(k, _)| format!("\"{k}\""))
            .collect();
        if !keys.is_empty() {
            keys.sort();
            return Err(invalid(format!(
                r#"Compose reads {}, which the default overlay sets differently from .hack/.env. Compose takes these from .hack/.env today, but after the migration the overlay value would apply. Make the two files agree or stop using the key in Compose, then retry."#,
                keys.join(", ")
            )));
        }
    }
    Ok(())
}

pub(super) struct Repair {
    pub references: BTreeSet<String>,
    pub text: Option<String>,
}

pub(super) fn prepare(text: &str, files: &Files, overlay: Option<String>) -> Outcome<Repair> {
    assess(text, files, overlay, false)
}
pub(super) fn contract(text: &str, files: &Files, overlay: Option<String>) -> Outcome<Repair> {
    assess(text, files, overlay, true)
}
fn assess(text: &str, files: &Files, overlay: Option<String>, declared: bool) -> Outcome<Repair> {
    let mut doc: Value = serde_yaml_ng::from_str(text).map_err(|_| Failure::Transfer)?;
    let mut unchecked = vec![];
    if doc.get("include").is_some() {
        unchecked.push("top-level include".into())
    }
    if text.contains("!override") || text.contains("!reset") {
        unchecked.push("a !reset or !override tag".into())
    }
    let mut services = vec![];
    for (key, input) in doc
        .get_mut("services")
        .and_then(Value::as_mapping_mut)
        .ok_or(Failure::Transfer)?
    {
        services.push(service(
            key.as_str().ok_or(Failure::Transfer)?,
            input,
            files,
            &mut unchecked,
        )?)
    }
    let selected = overlay.map(|s| format!(".env.{s}"));
    check_selection(files, &services, selected.as_deref())?;
    if !declared {
        check_precedence(&doc, &services, files, selected.as_deref(), &unchecked)?;
    } else if !unchecked.is_empty() {
        return Err(Failure::Transfer);
    }
    check_audience(files, &services, selected.as_deref(), declared)?;
    let references: BTreeSet<_> = services.into_iter().flat_map(|s| s.listed).collect();
    let text = if references.is_empty() {
        None
    } else {
        let encoded = serde_yaml_ng::to_string(&doc).map_err(|_| Failure::Transfer)?;
        let encoded = encoded.strip_suffix('\n').unwrap_or(&encoded);
        if serde_yaml_ng::from_str::<Value>(encoded).ok().as_ref() != Some(&doc) {
            return Err(Failure::Transfer);
        }
        Some(encoded.to_owned())
    };
    Ok(Repair { references, text })
}
