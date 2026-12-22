//! Read only client settings and the local Claude install inventory.
//! No client process, account lookup or configuration writes.
use super::{Scope, settings};
use serde_json::Value;
use std::path::Path;

const ID: &str = "hack@hack-dance";
pub(super) const CLIENTS: [&str; 3] = ["claude", "codex", "cursor"];

pub(super) fn message(status: &str) -> &'static str {
    match status {
        "verified" => "The client configuration enables the hack plugin for this scope.",
        "skipped" => "The replacement check was skipped explicitly.",
        "not-installed" => {
            "The client configuration does not enable the hack plugin for this scope. Install it, verify it loads in a fresh session, then rerun."
        }
        "disabled" => {
            "The client configuration disables the hack plugin for this scope. Enable it, verify it loads in a fresh session, then rerun."
        }
        "incomplete" => {
            "The installed hack plugin copy is missing a replacement skill. Update or reinstall the plugin, then rerun."
        }
        "unreadable" => {
            "The client configuration could not be read or parsed; the replacement is not verified."
        }
        _ => {
            "Hack cannot inspect this client's plugin installs. Verify the plugin loads in a fresh session, then pass --skip-plugin-check for this client."
        }
    }
}

fn document(path: &Path, toml: bool) -> Option<Option<Value>> {
    let bytes = match settings::read_regular(path, 4 * 1024 * 1024) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(None),
        Err(_) => return None,
    };
    let data: Value = if toml {
        toml::from_str(std::str::from_utf8(&bytes).ok()?).ok()?
    } else {
        serde_json::from_slice(&bytes).ok()?
    };
    data.as_object()?;
    Some(Some(data))
}

fn installed(home: &Path) -> Option<&'static str> {
    let Some(doc) = document(&home.join(".claude/plugins/installed_plugins.json"), false)? else {
        return Some("not-installed");
    };
    let Some(rows) = doc["plugins"].as_object()?.get(ID) else {
        return Some("not-installed");
    };
    let installs = rows
        .as_array()
        .map_or(std::slice::from_ref(rows), Vec::as_slice);
    let mut saw_path = false;
    for dir in installs
        .iter()
        .filter_map(|row| row["installPath"].as_str())
        .map(Path::new)
        .filter(|p| p.is_absolute())
    {
        saw_path = true;
        if ["hack-cli", "hack-init"].iter().all(|name| {
            let path = dir.join("skills").join(name).join("SKILL.md");
            settings::read_regular(&path, 1024 * 1024).is_ok_and(|bytes| {
                String::from_utf8_lossy(&bytes).contains(&format!("name: {name}"))
            })
        }) {
            return Some("verified");
        }
    }
    saw_path.then_some("incomplete")
}

fn lookup(client: &str, scope: Scope, root: &Path, home: &Path) -> Option<&'static str> {
    let codex = client == "codex";
    if client == "cursor" {
        return Some("not-inspectable");
    }
    let file = if codex {
        ".codex/config.toml"
    } else {
        ".claude/settings.json"
    };
    let mut paths = Vec::new();
    if scope == Scope::Project {
        if !codex {
            paths.push(root.join(".claude/settings.local.json"))
        }
        paths.push(root.join(file));
    }
    paths.push(home.join(file));
    for path in paths {
        let Some(doc) = document(&path, codex)? else {
            continue;
        };
        let Some(plugins) = doc.get(if codex { "plugins" } else { "enabledPlugins" }) else {
            continue;
        };
        let Some(entry) = plugins.as_object()?.get(ID) else {
            continue;
        };
        let enabled = if codex {
            entry.as_object()?.get("enabled") == Some(&Value::Bool(true))
        } else {
            entry == true
        };
        if !enabled {
            return Some("disabled");
        }
        return if codex {
            Some("verified")
        } else {
            installed(home)
        };
    }
    Some("not-installed")
}

pub(super) fn check(client: &str, scope: Scope, root: &Path, home: &Path) -> &'static str {
    lookup(client, scope, root, home).unwrap_or("unreadable")
}
