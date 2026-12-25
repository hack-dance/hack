//! Machine mode deliberately omits checkout files and Claude project
//! entries. A probe receives the resolved path and a minimal environment,
//! never client arguments or the client's environment object.
use super::*;

struct CommandRef<'a> {
    word: &'a str,
    search: Option<&'a str>,
}

fn wrapped(args: &Value) -> Option<CommandRef<'_>> {
    let mut iter = args.as_array()?.iter();
    let mut search = None;
    while let Some(arg) = iter.next() {
        let raw = arg.as_str()?;
        if matches!(raw, "-u" | "-C" | "-S") {
            iter.next()?.as_str()?;
            continue;
        }
        if raw.starts_with('-') {
            continue;
        }
        if let Some((name, value)) = raw.split_once('=') {
            if name == "PATH" {
                search = Some(value)
            }
            continue;
        }
        let word = raw.trim();
        return (!word.is_empty()).then_some(CommandRef { word, search });
    }
    None
}

fn command(entry: &Value) -> Option<CommandRef<'_>> {
    let search = entry["env"]["PATH"].as_str();
    if let Some(word) = entry["env"]["HACK_MCP_COMMAND"]
        .as_str()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        return Some(CommandRef { word, search });
    }
    let word = entry["command"].as_str()?.trim();
    if (word == "env" || word.ends_with("/env"))
        && let Some(cmd) = wrapped(&entry["args"])
    {
        return Some(CommandRef {
            word: cmd.word,
            search: cmd.search.or(search),
        });
    }
    (!word.is_empty()).then_some(CommandRef { word, search })
}

fn read(path: &Path, toml: bool) -> Option<Value> {
    let file = path.canonicalize().ok()?;
    let bytes = settings::read_regular(&file, 1024 * 1024).ok()?;
    if toml {
        toml::from_str(std::str::from_utf8(&bytes).ok()?).ok()
    } else {
        serde_json::from_slice(&bytes).ok()
    }
}

fn describe(
    bins: &mut Inventory<'_>,
    client: &str,
    label: &str,
    cmd: CommandRef<'_>,
    project: bool,
) -> Value {
    let bare = cmd.word == "hack";
    let scope = if project { "project" } else { "user" };
    let mut entry = json!({"client":client,"scope":scope,"path":label,"command":safe_text(cmd.word),"bare":bare});
    let (input, target) = if bare {
        let Some(search) = cmd.search else {
            if let Some(first) = bins.binaries.first() {
                entry["resolvedPath"] = json!(first.path);
                entry["resolvedVersion"] = json!(first.version);
                entry["older"] = json!(first.older);
            }
            return entry;
        };
        let Some(selected) =
            paths(search).find_map(|path| Some((path.clone(), Program::canonical(&path)?)))
        else {
            entry["missing"] = json!(true);
            return entry;
        };
        entry["resolvedPath"] = json!(bins.show(&selected.0));
        selected
    } else {
        let input = match cmd.word.strip_prefix("~/") {
            Some(name) => settings::absolute(&bins.user.join(name)),
            None => Some(PathBuf::from(cmd.word)),
        };
        let Some(input) = input.filter(|p| p.is_absolute()) else {
            return entry;
        };
        entry["command"] = json!(bins.show(&input));
        let Ok(target) = input.canonicalize() else {
            entry["missing"] = json!(true);
            return entry;
        };
        entry["resolvedPath"] = json!(bins.show(&target));
        if Program::canonical(&target).is_none() {
            entry["notExecutable"] = json!(true);
            return entry;
        }
        (input, target)
    };
    let version = if project || !bins.probe_clients {
        bins.project_version(&target, cmd.search)
    } else {
        bins.version(&input, &target, cmd.search)
    };
    entry["older"] = json!(older(version.as_deref()));
    entry["resolvedVersion"] = json!(version);
    entry
}

#[derive(Default)]
struct Findings {
    entries: Vec<Value>,
    bare: Vec<String>,
    ambient: Vec<String>,
    older: Vec<String>,
    explicit: Vec<String>,
    missing: Vec<String>,
    not_executable: Vec<String>,
    summary: Vec<String>,
}

impl Findings {
    fn add(&mut self, entry: Value, ambient: bool) {
        let file = entry["path"].as_str().expect("config path");
        let word = entry["command"].as_str().expect("command");
        let target = entry["resolvedPath"].as_str().unwrap_or("PATH");
        let version = entry["resolvedVersion"].as_str();
        let bare = entry["bare"] == true;
        if bare {
            self.bare.push(file.into());
            if ambient {
                self.ambient.push(file.into())
            }
            let suffix = version.map(|v| format!(" {v}")).unwrap_or_default();
            self.summary
                .push(format!("{file} (bare 'hack' -> {target}{suffix})"));
        } else {
            self.summary.push(format!("{file} ({word})"))
        }
        if entry["older"] == true {
            self.older.push(file.into());
            if !bare || !ambient {
                self.explicit.push(format!(
                    "{file} -> {} ({})",
                    if bare { target } else { word },
                    version.unwrap_or("version unknown")
                ));
            }
        }
        if entry["missing"] == true {
            self.missing.push(format!("{file} -> {word}"))
        }
        if entry["notExecutable"] == true {
            self.not_executable.push(format!("{file} -> {word}"))
        }
        self.entries.push(entry);
    }

    fn warnings(&self, bins: &Inventory<'_>) -> Vec<String> {
        let mut warnings = Vec::new();
        if !self.explicit.is_empty() {
            warnings.push(format!(
                "MCP config points to older hack: {} (current is {VERSION}).",
                self.explicit.join(", ")
            ));
        }
        if !self.missing.is_empty() {
            warnings.push(format!(
                "MCP config points to a missing hack binary: {}.",
                self.missing.join(", ")
            ));
        }
        if !self.not_executable.is_empty() {
            warnings.push(format!(
                "MCP config points to a non-executable hack target: {}.",
                self.not_executable.join(", ")
            ));
        }
        if !self.ambient.is_empty() {
            let list = self.ambient.join(", ");
            let older = bins.older();
            if bins.binaries.is_empty() {
                warnings.push(format!("MCP config uses bare 'hack' ({list}), but no hack binary was found on PATH. Pin an absolute hack path in the MCP config or add hack to PATH."));
            } else if !older.is_empty()
                || bins.binaries.len() != 1
                || bins.mismatch
                || bins.binaries.first().is_some_and(|first| {
                    !first.current && first.version.as_deref() != Some(VERSION)
                })
            {
                let note = if older.is_empty() {
                    String::new()
                } else {
                    format!(
                        " Older hack on PATH: {} (current is {VERSION}).",
                        older.join(", ")
                    )
                };
                warnings.push(format!("MCP config uses bare 'hack' ({list}), which depends on the client's PATH and may launch the wrong binary.{note} Pin an absolute hack path in the MCP config or remove older hack binaries."));
            }
        }
        warnings
    }
}

pub(super) fn inspect(bins: &mut Inventory<'_>, root: Option<&Path>) -> Option<Observation> {
    let desktop = if cfg!(target_os = "macos") {
        "Library/Application Support/Claude/claude_desktop_config.json"
    } else {
        ".config/Claude/claude_desktop_config.json"
    };
    let mut findings = Findings::default();
    let user = [
        ("cursor", ".cursor/mcp.json"),
        ("claude", ".claude.json"),
        ("claude-desktop", desktop),
        ("codex", ".codex/config.toml"),
    ]
    .map(|(client, name)| (client, bins.user.join(name), false));
    let project = root.into_iter().flat_map(|dir| {
        [
            ("cursor", dir.join(".cursor/mcp.json"), true),
            ("claude", dir.join(".mcp.json"), true),
            ("codex", dir.join(".codex/config.toml"), true),
        ]
    });
    for (client, path, local) in user.into_iter().chain(project) {
        if Instant::now() >= bins.until || interrupted_exit(bins.signal).is_some() {
            return None;
        }
        let toml = client == "codex";
        let Some(config) = read(&path, toml) else {
            continue;
        };
        let name = if toml { "mcp_servers" } else { "mcpServers" };
        let label = bins.show(&path);
        if let Some(cmd) = command(&config[name]["hack"]) {
            let ambient = cmd.search.is_none();
            findings.add(describe(bins, client, &label, cmd, local), ambient);
        }
        if !local
            && client == "claude"
            && let Some(key) = root.and_then(Path::to_str)
            && let Some(cmd) = command(&config["projects"][key]["mcpServers"]["hack"])
        {
            let ambient = cmd.search.is_none();
            findings.add(
                describe(bins, client, &format!("{label} (project)"), cmd, true),
                ambient,
            );
        }
    }
    if Instant::now() >= bins.until {
        return None;
    }
    let warnings = findings.warnings(bins);
    let (level, detail) = if findings.entries.is_empty() {
        (
            "ok",
            "No known MCP configs define a hack server.".to_owned(),
        )
    } else if warnings.is_empty() {
        (
            "ok",
            format!("MCP configs checked: {}.", findings.summary.join(", ")),
        )
    } else {
        ("warn", warnings.join(" "))
    };
    Some(Observation {
        level,
        detail,
        field: "mcpConfig",
        report: json!({"entries":findings.entries,"bareEntries":findings.bare,"olderEntries":findings.older}),
    })
}
