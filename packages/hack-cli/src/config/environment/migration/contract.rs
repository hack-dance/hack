//! Convert a legacy declaration and its input files to scoped layers. Do
//! not fill absent cells from this process or contact providers in a preview.
pub(super) mod delivery;
mod normalize;
pub(super) mod read;
pub(in crate::config::environment) mod report;
mod store;
use super::*;
use journal::Kind;
use plan::Plan;
use serde_json::Value;

pub(super) struct Entry {
    key: String,
    scopes: Vec<String>,
    secret: bool,
    required: bool,
}

fn variable(v: &Value) -> Option<Entry> {
    let key = v.get("key")?.as_str()?;
    if !layers::variable(key)
        || v.get("required").is_some_and(|b| !b.is_boolean())
        || v.get("description").is_some_and(|s| !s.is_string())
    {
        return None;
    }
    let secret = match v.get("source") {
        None => false,
        Some(source) => match source.as_str()? {
            "keychain" => true,
            "plain_env" => false,
            _ => return None,
        },
    };
    let mut scopes = Vec::new();
    if let Some(list) = v.get("services").filter(|v| !v.is_null()) {
        for name in list.as_array()? {
            let name = name.as_str()?;
            if name.is_empty() || settings::trim(name) != name {
                return None;
            }
            scopes.push(name.to_owned());
        }
    }
    if scopes.is_empty() {
        scopes.push("global".to_owned());
    }
    Some(Entry {
        required: v.get("required").and_then(Value::as_bool).unwrap_or(false),
        key: key.to_owned(),
        secret,
        scopes,
    })
}

fn parse(text: &str) -> Option<Vec<Entry>> {
    let doc: Value = serde_json::from_str(text).ok()?;
    if doc.get("version")?.as_f64() != Some(1.0)
        || doc.get("$schema").is_some_and(|v| !v.is_string())
    {
        return None;
    }
    doc.get("vars")?.as_array()?.iter().map(variable).collect()
}

/// A legacy plaintext writer needs an unambiguous source declaration.
pub(in crate::config::environment) fn plain_declaration(text: &str, key: &str) -> Option<bool> {
    let entries = parse(text)?;
    let mut matches = entries.iter().filter(|entry| entry.key == key);
    match matches.next() {
        Some(entry) if entry.secret || matches.next().is_some() => None,
        entry => Some(entry.is_some()),
    }
}

pub(super) fn verify_store(ctx: &Context, store: &journal::Store) -> Outcome<()> {
    let config = legacy::read(&ctx.project.project_dir)
        .and_then(Result::ok)
        .ok_or_else(refuse)?;
    if &store::paths(ctx, &config["controlPlane"]["secrets"])? != store {
        return Err(refuse());
    }
    Ok(())
}
pub(super) fn overlays(dir: &Path, default: Option<&str>) -> Outcome<Vec<String>> {
    let mut names = vec![];
    for item in fs::read_dir(dir).map_err(|_| refuse())? {
        let item = item.map_err(|_| refuse())?;
        let name = item.file_name();
        let Some(name) = name
            .to_str()
            .ok_or(Failure::Transfer)?
            .strip_prefix(".env.")
        else {
            continue;
        };
        if name.trim() != name || name.is_empty() {
            return Err(Failure::Transfer);
        }
        if item.file_type().map_err(|_| refuse())?.is_file() {
            names.push(name.to_owned())
        }
    }
    if let Some(name) = default
        && !names.iter().any(|n| n == name)
    {
        names.push(name.into())
    }
    names.sort_by(|a, b| output::locale_cmp(a, b));
    Ok(names)
}

fn dotenv(
    plan: &mut Plan,
    dir: &Path,
    vars: &[Entry],
    overlays: &[String],
) -> Outcome<dotenv::Files> {
    read_dotenv(dir, vars, overlays, |path| plan.read(path))
}

fn read_dotenv(
    dir: &Path,
    vars: &[Entry],
    overlays: &[String],
    mut read: impl FnMut(&Path) -> Outcome<Option<Zeroizing<String>>>,
) -> Outcome<dotenv::Files> {
    let mut files = dotenv::Files::new();
    for file in
        std::iter::once(".env".to_owned()).chain(overlays.iter().map(|s| format!(".env.{s}")))
    {
        let path = dir.join(&file);
        if path.is_symlink() {
            let name = serde_json::to_string(&file).map_err(|_| refuse())?;
            return Err(invalid(format!(
                "{name} is a symlink, and this migration must not pull another file's values into this project's env layers. Replace the link with a regular file, or remove it, then retry."
            )));
        }
        let raw = read(&path)?.unwrap_or_default();
        let mut values = crate::legacy_env::parse(&raw).ok_or(Failure::Transfer)?;
        values.retain(|key, _| vars.iter().any(|v| v.key == *key));
        files.insert(file, values);
    }
    Ok(files)
}
fn layers(
    plan: &mut Plan,
    ctx: &Context,
    vars: &[Entry],
    files: &dotenv::Files,
    store: &store::Entries,
) -> Outcome<()> {
    let dir = &ctx.project.project_dir;
    for file in files.keys() {
        let overlay = file.strip_prefix(".env.");
        let name = overlay.unwrap_or("default");
        let mut local = yaml::Document::read(name, None).ok_or(Failure::Transfer)?;
        let path = dir.join(format!("hack.env.{name}.yaml"));
        let candidate = plan.sealed.get(&path).map(|v| v.as_str());
        let mut shared = yaml::Document::read(name, candidate).ok_or(Failure::Transfer)?;
        let mut slots = BTreeSet::new();
        let mut keys = BTreeSet::new();
        let mut encrypted = BTreeSet::new();
        for entry in vars {
            let Some(value) = store.value(files, file, entry) else {
                continue;
            };
            if overlay.is_some() && store.value(files, ".env", entry) == Some(value) {
                continue;
            }
            for scope in &entry.scopes {
                if !layers::scope_name(scope) {
                    return Err(refuse());
                }
                if entry.secret {
                    let key = store.key().ok_or_else(refuse)?;
                    let cell = shared
                        .encrypted(key, name, scope, &entry.key, value)
                        .ok_or_else(refuse)?;
                    slots.insert((scope.as_str(), entry.key.as_str()));
                    encrypted.insert(entry.key.clone());
                    shared.change(scope, &entry.key, Some(cell), false);
                } else {
                    keys.insert(entry.key.clone());
                    local.change(
                        scope,
                        &entry.key,
                        Some(yaml::Cell::Plain(value.into())),
                        false,
                    );
                }
            }
        }
        if overlay.is_some() && keys.is_empty() && encrypted.is_empty() {
            continue;
        }
        if overlay.is_some()
            && (resolve::overlay(name).flatten().as_deref() != Some(name)
                || name == "local"
                || name.ends_with(".local"))
        {
            return Err(Failure::Transfer);
        }
        if !keys.is_empty() {
            let path = dir.join(overlay.map_or_else(
                || "hack.env.local.yaml".to_owned(),
                |s| format!("hack.env.{s}.local.yaml"),
            ));
            if ctx.tracked(&path) {
                return Err(Failure::Closed(CONSENT));
            }
            let text = local.encode();
            if !local.matches(&text) {
                return Err(Failure::Transfer);
            }
            plan.add(&path, Kind::LocalLayer, keys.into_iter().collect(), text)?;
        }
        if shared
            .entries()
            .any(|(scope, key, _)| !slots.contains(&(scope, key)))
        {
            return Err(refuse());
        }
        let text = shared.encode();
        if !shared.matches(&text) || !shared.opens(store.key(), name, None) {
            return Err(Failure::Transfer);
        }
        plan.add(
            &dir.join(format!("hack.env.{name}.yaml")),
            Kind::Layer,
            encrypted.into_iter().collect(),
            text,
        )?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) enum Mode {
    EditorPreview,
    Implicit,
    Explicit { repair: bool, existing: bool },
}

fn service_interpolation(entry: &Entry, compose: &str) -> bool {
    !entry.scopes.iter().any(|s| s == "global")
        && (entry.key.starts_with("COMPOSE_")
            || compose
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .any(|s| s == entry.key))
}

pub(super) fn prepare(ctx: &Context, writes_local: bool, mode: Mode) -> Outcome<Plan> {
    populate(ctx, writes_local, mode, Plan::default())
}
pub(super) fn populate(
    ctx: &Context,
    writes_local: bool,
    mode: Mode,
    mut plan: Plan,
) -> Outcome<Plan> {
    let save = !matches!(mode, Mode::EditorPreview);
    let repair = matches!(mode, Mode::Explicit { repair: true, .. });
    let existing = matches!(mode, Mode::Explicit { existing: true, .. });

    let dir = &ctx.project.project_dir;
    let raw = plan
        .read(&dir.join("hack.env.json"))?
        .ok_or(Failure::Transfer)?;
    let vars = parse(&raw).ok_or_else(|| match mode {
        Mode::Explicit { .. } => Failure::Invalid("Refusing to migrate the legacy env config: hack.env.json can't be read or parsed as an env contract, so the migration can't tell which values to keep. Correct it, or remove it if this project doesn't use a contract, then retry. No migration files were changed; values omitted.".into()),
        _ => Failure::Closed("Fix the legacy env contract before saving env changes."),
    })?;
    let json = dir.join("hack.config.json");
    let raw = plan.read(&json)?;
    let config = if let Some(text) = raw.as_deref() {
        serde_json::from_str::<Value>(text).map_err(|_| Failure::Transfer)?
    } else {
        plan.read(&dir.join("hack.toml"))?;
        legacy::read(dir)
            .and_then(Result::ok)
            .ok_or(Failure::Transfer)?
    };
    let initial = legacy_default(&config);
    let mut names = overlays(dir, initial.as_deref())?;
    let store = if save {
        if !inputs::absent(&dir.join(".env.state.json"))
            || !settings::var("HACK_GLOBAL_CONFIG_PATH").is_some_and(|v| v.is_empty())
        {
            return Err(Failure::Transfer);
        }
        let global = plan.read(&ctx.home.join("hack.config.json"))?;
        if let Some(global) = global
            && serde_json::from_str::<Value>(&global)
                .map_err(|_| Failure::Transfer)?
                .pointer("/controlPlane/secrets")
                .is_some()
        {
            return Err(Failure::Transfer);
        }
        store::Entries::prepare(ctx, &mut plan, &config, &vars, &mut names, !existing)?
    } else {
        store::Entries::default()
    };
    let files = dotenv(&mut plan, dir, &vars, &names)?;
    let compose = plan
        .read(&dir.join("docker-compose.yml"))?
        .ok_or(Failure::Transfer)?;
    let prepared = compose::contract(&compose, &files, initial)?;
    let refs = prepared.references;
    plan.deferred = !repair && !refs.is_empty();
    if repair && let Some(text) = prepared.text {
        plan.add(&dir.join("docker-compose.yml"), Kind::Compose, vec![], text)?
    }
    if let Some(text) = raw
        && let Some(text) = normalize::project(&text)?
    {
        plan.add(&json, Kind::Config, vec![], text)?;
    }
    if existing {
        // The shared base is an input even when only local layers exist.
        plan.read_layer(ctx, &dir.join("hack.env.default.yaml"))?;
        for file in files.keys() {
            let name = file.strip_prefix(".env.").unwrap_or("default");
            let local = if name == "default" {
                "hack.env.local.yaml".to_owned()
            } else {
                format!("hack.env.{name}.local.yaml")
            };
            for path in [dir.join(format!("hack.env.{name}.yaml")), dir.join(local)] {
                if !inputs::absent(&path) {
                    plan.read_layer(ctx, &path)?;
                }
            }
            if repair && !refs.is_empty() {
                delivery::preserves(ctx, &vars, &files, &store, file)
                    .map_err(|_| Failure::Closed(delivery::CHANGED))?;
            }
        }
    } else if save
        || config.pointer("/controlPlane/secrets/storePlaintextInBackend")
            != Some(&Value::Bool(true))
    {
        layers(&mut plan, ctx, &vars, &files, &store)?;
    }
    let path = dir.join(".gitignore");
    let before = plan.read(&path)?;
    if writes_local || plan.writes.iter().any(|w| w.kind == Kind::LocalLayer) {
        let text = write::merged(before.as_deref().map(String::as_str)).ok_or(Failure::Transfer)?;
        plan.add(&path, Kind::Ignore, vec![], text)?;
    }
    if save {
        if vars.iter().any(|v| {
            !v.secret
                && std::env::var_os(&v.key).is_some_and(|s| !s.is_empty())
                && store.value(&files, ".env", v).is_none()
        }) {
            return Err(Failure::Transfer);
        }
        for file in files.keys() {
            let path = dir.join(file);
            let Some(raw) = plan.read(&path)? else {
                continue;
            };
            let label = path
                .strip_prefix(&ctx.project.project_root)
                .ok()
                .and_then(|s| s.to_str())
                .ok_or_else(refuse)?;
            if let Some(reason) = retained(&vars, &files, &store, file, &raw, &compose)? {
                plan.retained.push(format!("Kept {label}: {reason}"));
            } else if repair || !refs.contains(file) {
                plan.removable.push(path)
            } else if file == ".env" {
                plan.retained.push(format!("Kept {label}: Compose still names it as env_file. Run `hack doctor --migrate-env-config` to remove that reference."));
            }
        }
        plan.removable.push(dir.join("hack.env.json"));
    }
    plan.overlay_names = names;
    Ok(plan)
}

fn retained(
    vars: &[Entry],
    files: &dotenv::Files,
    store: &store::Entries,
    file: &str,
    raw: &str,
    compose: &str,
) -> Outcome<Option<String>> {
    let values = crate::legacy_env::parse(raw).ok_or(Failure::Transfer)?;
    let mut lost = BTreeSet::new();
    let mut interpolated = BTreeSet::new();
    for (key, value) in &values {
        if !layers::variable(key) {
            return Err(Failure::Transfer);
        }
        let entry = vars.iter().find(|e| e.key == *key);
        match entry {
            Some(e)
                if !e.secret
                    && !value.is_empty()
                    && store.value(files, file, e) == Some(value.as_str()) =>
            {
                if file == ".env" && service_interpolation(e, compose) {
                    interpolated.insert(key.as_str());
                }
            }
            _ => {
                lost.insert(key.as_str());
            }
        }
    }
    if !lost.is_empty() {
        return Ok(Some(format!(
            "keys not preserved in env layers: {} (values omitted).",
            lost.into_iter().collect::<Vec<_>>().join(", ")
        )));
    }
    if !interpolated.is_empty() {
        let (one, it) = if interpolated.len() == 1 {
            ("that key", "it")
        } else {
            ("those keys", "them")
        };
        let names = interpolated.into_iter().collect::<Vec<_>>().join(", ");
        return Ok(Some(format!(
            "Compose interpolates {names}, which the env layers now set only for a service, and service values don't reach interpolation (values omitted). To remove the file, set {one} without --service or export {it} in your shell."
        )));
    }
    Ok(None)
}

/// Use the same declared variable and overlay rules as migration. Do not
/// admit an overlay for a different project sharing this store.
pub(crate) fn snapshot_overlays(dir: &Path, global: &Path, fields: Vec<String>) -> Vec<String> {
    let read = |path: &Path| {
        settings::read_regular(path, 1024 * 1024)
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
    };
    let Some(vars) = read(&dir.join("hack.env.json")).and_then(|text| parse(&text)) else {
        return vec![];
    };
    let settings = super::super::backend::legacy_settings(
        read(global).as_deref(),
        read(&dir.join("hack.config.json")).as_deref(),
    );
    let portable = settings.is_some_and(|s| s["storePlaintextInBackend"].as_bool() == Some(true));
    let mut names = vec![];
    for field in &fields {
        let Some((name, key)) = field.strip_prefix("env.").and_then(|s| s.rsplit_once('.')) else {
            continue;
        };
        if !vars.iter().any(|v| v.key == key && (v.secret || portable)) {
            continue;
        }
        // Discovery returns only the file list if any store-only name
        // would cause the migration preview to refuse the selection.
        if matches!(name, "local" | "default")
            || !name.split('-').all(|word| {
                !word.is_empty()
                    && word
                        .bytes()
                        .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
            })
        {
            return vec![];
        }
        names.push(name.to_owned());
    }
    names.sort_by(|a, b| output::locale_cmp(a, b));
    names.dedup();
    names
}
