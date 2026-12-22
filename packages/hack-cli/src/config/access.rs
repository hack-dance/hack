mod set;
use super::*;
use crate::output::Item;
use crate::{
    inputs::{self, Authored, absent},
    native,
    project::Project,
    standard,
};
pub use set::set;
use std::path::PathBuf;

fn key_path(key: &str) -> Vec<String> {
    let mut path = Vec::new();
    let mut buffer = String::new();
    let mut quoted = None;
    let mut bracket = false;
    let mut escaped = false;
    let mut push = |s: &mut String| {
        let part = settings::trim(s);
        if !part.is_empty() {
            path.push(part.to_owned());
        }
        s.clear();
    };
    for c in key.chars() {
        if escaped {
            escaped = false;
            buffer.push(c);
        } else if c == '\\' {
            escaped = true;
        } else if let Some(quote) = quoted {
            if c == quote {
                quoted = None;
            } else {
                buffer.push(c);
            }
        } else if bracket {
            match c {
                '\'' | '"' => quoted = Some(c),
                ']' => {
                    bracket = false;
                    push(&mut buffer);
                }
                _ => buffer.push(c),
            }
        } else if c == '.' || c == '[' {
            bracket = c == '[';
            push(&mut buffer);
        } else {
            buffer.push(c);
        }
    }
    push(&mut buffer);
    if path.len() >= 3 && path[0] == "controlPlane" && path[1].starts_with("dance.hack.") {
        path.insert(1, "extensions".to_string());
    }
    path
}

struct Target {
    project: Option<Project>,
    path: PathBuf,
    document: Option<Item>,
    authored: bool,
}

impl Target {
    fn read(cmd: &Invocation, engine: bool) -> Option<Self> {
        if cmd.flag("global") {
            let path = settings::config_path()?;
            let document = if absent(&path) {
                None
            } else {
                let bytes = settings::read_regular(&path, MAX_INPUT_BYTES).ok()?;
                Some(serde_json::from_slice(&bytes).ok()?)
            };
            return Some(Self {
                project: None,
                path,
                document,
                authored: false,
            });
        }

        let project = Project::select(cmd).ok()?;
        let start = if cmd.value("project").is_some() {
            &project.root
        } else {
            Project::input_start(cmd)?
        };
        let path = project.dir.join("hack.config.json");
        // Native projects expose the engine selector here. Other key paths
        // are legacy settings and must retain the format-specific refusal.
        if let Some(authored) = Authored::select(&project, start) {
            if !engine {
                return None;
            }
            let path = Authored::selected_path(&project, start)?;
            return Some(Self {
                project: Some(project),
                path,
                document: Some(serde_json::from_str(&authored.text).ok()?),
                authored: true,
            });
        }
        // Do not skip an ambiguous selection or read through a directory
        // alias. A settings file by itself is not a legacy Compose project.
        if cmd.value("project").is_none() {
            let lexical = std::path::absolute(start).ok()?;
            if lexical.canonicalize().ok()? != lexical
                || !lexical.starts_with(&project.root)
                || lexical
                    .ancestors()
                    .take_while(|p| *p != project.root)
                    .any(|p| !absent(&p.join(".hack/.internal/legacy-compose-adoption-v1")))
            {
                return None;
            }
        }
        let compose = project.dir.join("docker-compose.yml");
        if !compose.symlink_metadata().ok()?.is_file()
            || !absent(&project.root.join(".hack/hack.project.json"))
            || !absent(
                &project
                    .root
                    .join(".hack/.internal/legacy-compose-adoption-v1"),
            )
        {
            return None;
        }
        // A project writer needs a stable location here. Its peer can
        // atomically replace hack.config.json until the writer owns the
        // lock. Read and classify the document once the edit is admitted.
        if cmd.path == "config set" && !engine {
            if !inputs::present(&path)? && !absent(&project.dir.join("hack.toml")) {
                return None;
            }
            return project.unchanged().then_some(Self {
                project: Some(project),
                path,
                document: None,
                authored: false,
            });
        }
        let document = match inputs::document(&path)? {
            Some(text) => {
                let obj: Item = serde_json::from_str(&text).ok()?;
                if obj.at("schema_version").is_some() {
                    return None;
                }
                Some(obj)
            }
            None if absent(&project.dir.join("hack.toml")) => None,
            None => return None,
        };
        project.unchanged().then_some(Self {
            project: Some(project),
            path,
            document,
            authored: false,
        })
    }
}

#[derive(Serialize)]
struct Selection {
    engine: &'static str,
    engine_source: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    engine_reason: Option<&'static str>,
    configured: Option<&'static str>,
    native_available: bool,
    native_preview: bool,
}

fn engine_name(value: &str) -> Option<&'static str> {
    match value {
        "native" => Some("native"),
        "compose" => Some("compose"),
        _ => None,
    }
}

fn configured(data: Option<&Item>) -> Option<Option<&'static str>> {
    let Some(runtime) = data.and_then(|d| d.at("runtime")) else {
        return Some(None);
    };
    if !matches!(runtime, Item::Object(_)) {
        return None;
    }
    match runtime.at("engine") {
        None => Some(None),
        Some(Item::Text(s)) => Some(Some(engine_name(s)?)),
        _ => None,
    }
}

fn selection(
    cmd: &Invocation,
    target: &Target,
    exe: &Path,
) -> Option<Result<Selection, standard::Refusal>> {
    let Some(configured) = configured(target.document.as_ref()) else {
        return Some(Err(standard::Refusal::InvalidEngine));
    };
    let (engine, engine_source) = if let Some(value) =
        engine_name(&settings::var("HACK_RUNTIME_BACKEND")?)
    {
        (value, "environment")
    } else if let Some(v) = configured {
        (
            v,
            if target.project.is_some() {
                "project"
            } else {
                "global"
            },
        )
    } else if target.project.is_some() && !absent(&settings::config_path()?) {
        let path = settings::config_path()?;
        let global: Item =
            serde_json::from_slice(&settings::read_regular(&path, MAX_INPUT_BYTES).ok()?).ok()?;
        match self::configured(Some(&global)) {
            Some(Some(v)) => (v, "global"),
            Some(None) => ("compose", "default"),
            None => return Some(Err(standard::Refusal::InvalidEngine)),
        }
    } else {
        ("compose", "default")
    };
    let native_available = match standard::identity() {
        Some(identity) => standard::binary(exe, identity).is_some(),
        None => native::installed(exe)?,
    };
    let (engine, engine_reason) = if engine_source == "default" && settings::pending_candidate() {
        let choice = match &target.project {
            Some(project) if !target.authored => {
                match standard::candidate::has_compose_data(cmd, project)? {
                    Ok(true) => "compose",
                    Ok(false) => "native",
                    Err(error) => return Some(Err(error)),
                }
            }
            Some(project) => {
                crate::saved::no_compose_store(&project.root)?;
                "native"
            }
            None => "native",
        };
        (choice, None)
    } else if engine_source == "default" && standard::identity().is_some() {
        let (machine, reason) = match &target.project {
            Some(project) if target.authored => {
                match standard::authored_choice(cmd, project, native_available)? {
                    Ok(choice) => choice,
                    Err(error) => return Some(Err(error)),
                }
            }
            Some(project) => match standard::legacy_choice(cmd, project, native_available)? {
                Ok(choice) => choice,
                Err(error) => return Some(Err(error)),
            },
            None => match standard::machine(native_available)? {
                Ok(choice) => choice,
                Err(error) => return Some(Err(error)),
            },
        };
        (machine, Some(reason))
    } else {
        (engine, None)
    };
    Some(Ok(Selection {
        engine,
        engine_reason,
        engine_source,
        configured,
        native_available,
        native_preview: true,
    }))
}

fn invalid(json: bool, message: &str) -> io::Result<ExitCode> {
    if json {
        return output::failure(true, "E_CONFIG_INVALID", message);
    }
    output::diagnostic(&format!("ERROR: {message}"));
    Ok(ExitCode::FAILURE)
}

fn unsupported(cmd: &Invocation, engine: bool, json: bool) -> Option<io::Result<ExitCode>> {
    if cmd.flag("global") {
        return None;
    }
    let project = Project::select(cmd).ok()?;
    let config = project.dir.join("hack.config.json");
    let marked = inputs::present(&config)?
        && serde_json::from_str::<Value>(&inputs::document(&config)??)
            .ok()?
            .get("schema_version")
            .is_some();
    match inputs::format_at(&project.root, marked)? {
        inputs::Format::Native if !engine => Some(inputs::legacy_only(json)),
        inputs::Format::Conflict => Some(inputs::conflict(json)),
        _ => None,
    }
}

pub fn get(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&[
        "@key",
        "json",
        "global",
        "path",
        "project",
        "no-interactive",
    ]) {
        return None;
    }
    let json = cmd.flag("json");
    let key = settings::trim(cmd.value("@key")?);
    if cmd.flag("global")
        && (cmd.value("path").is_some_and(|p| !p.is_empty()) || cmd.value("project").is_some())
    {
        return Some(output::usage(
            json,
            &cmd.path,
            "Use --global without --path or --project.",
        ));
    }
    let Some(target) = Target::read(cmd, key == "runtime.engine") else {
        return unsupported(cmd, key == "runtime.engine", json);
    };
    if key == "runtime.engine" {
        let route = match selection(cmd, &target, exe)? {
            Ok(route) => route,
            Err(error) => return Some(error.show(json)),
        };
        return Some(
            if json {
                output::result(route)
            } else {
                output::text(route.configured.unwrap_or(route.engine))
            }
            .map(|()| ExitCode::SUCCESS),
        );
    }
    let path = key_path(key);
    if path.is_empty() {
        let message = if key.is_empty() {
            "Missing required argument: key"
        } else {
            "Invalid config key."
        };
        return Some(output::usage(json, &cmd.path, message));
    }
    let Some(mut value) = target.document else {
        let message = if target.project.is_none() {
            format!(
                "Missing global config at {}. Run: hack config set --global <key> <value>",
                target.path.display()
            )
        } else {
            "Missing hack.config.json. Run: hack init".to_owned()
        };
        return Some(invalid(json, &message));
    };
    if !matches!(value, Item::Object(_)) {
        return Some(invalid(
            json,
            &format!("Expected {} to be an object.", target.path.display()),
        ));
    }
    for part in path {
        let next = match &mut value {
            Item::Object(map) => map.shift_remove(&part),
            _ => None,
        };
        let Some(next) = next else {
            return Some(invalid(json, &format!("Key not found: {key}")));
        };
        value = next;
    }
    value.normalize()?;
    #[derive(Serialize)]
    struct Response {
        value: Item,
    }
    Some(
        if json {
            output::result(Response { value })
        } else if let Item::Text(text) = value {
            output::text(&format!("{text}\n"))
        } else {
            output::json(value)
        }
        .map(|()| ExitCode::SUCCESS),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_can_contain_dots_quotes_and_brackets() {
        assert_eq!(
            key_path(r#"controlPlane["dance.hack.tools"].enabled"#),
            ["controlPlane", "extensions", "dance.hack.tools", "enabled"]
        );
        assert_eq!(key_path(r#"x\.y['z\']']..b"#), ["x.y", "z']", "b"]);
        assert_eq!(
            key_path("  \u{feff}first . a . b[ 'c.d']"),
            ["first", "a", "b", "c.d"]
        );
        assert!(key_path(".[]").is_empty());
    }

    #[test]
    fn preserve_order_except_for_ecmascript_array_indices() {
        let mut obj: Item =
            serde_json::from_str(r#"{"z":"v","7":2.0,"a":null,"2":-0,"01":true,"4294967295":[]}"#)
                .unwrap();
        obj.normalize().unwrap();
        assert_eq!(
            serde_json::to_string(&obj).unwrap(),
            r#"{"2":0,"7":2,"z":"v","a":null,"01":true,"4294967295":[]}"#
        );
    }
}
