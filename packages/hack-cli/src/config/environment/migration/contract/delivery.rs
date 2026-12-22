//! Verify the same keys and service scopes as the declared legacy inputs.
//! A cleanup candidate list in a journal is not evidence of delivery.
use super::*;
use journal::{FileState, Journal};
use snapshot::Snapshot;

fn original_config(ctx: &Context, j: &Journal, snapshot: &Snapshot) -> Outcome<Value> {
    let dir = &ctx.project.project_dir;
    let source = j
        .sources
        .iter()
        .find(|s| s.path == dir.join("hack.config.json"))
        .ok_or_else(refuse)?;
    if let Some(bytes) = snapshot.original(source)? {
        return serde_json::from_slice(&bytes).map_err(|_| refuse());
    }
    let toml = dir.join("hack.toml");
    if !inputs::absent(&toml) && !j.sources.contains(&FileState::read(&toml)?) {
        return Err(refuse());
    }
    legacy::read(dir).and_then(Result::ok).ok_or_else(refuse)
}

pub(in super::super) fn check(ctx: &Context, j: &Journal, snapshot: &Snapshot) -> Outcome<()> {
    let dir = &ctx.project.project_dir;
    let mut plan = Plan::default();
    let raw = plan.read(&dir.join("hack.env.json"))?.ok_or_else(refuse)?;
    let vars = parse(&raw).ok_or_else(refuse)?;
    let config = original_config(ctx, j, snapshot)?;
    let default = legacy_default(&config);
    let mut names = overlays(dir, default.as_deref())?;
    let store = store::Entries::prepare(ctx, &mut plan, &config, &vars, &mut names, false)?;
    if plan.store != j.store
        || names != j.overlay_names
        || plan.writes.iter().any(|w| w.kind == Kind::Key)
    {
        return Err(refuse());
    }
    let files = dotenv(&mut plan, dir, &vars, &names)?;
    let path = dir.join("docker-compose.yml");
    let compose = plan.read(&path)?.ok_or_else(refuse)?;
    let checked = compose::contract(&compose, &files, default)?;
    if !checked.references.is_empty() {
        return Err(refuse());
    }
    let scheduled = &j.removable;
    let mut clean = Vec::new();
    for file in files.keys() {
        let path = dir.join(file);
        preserves(ctx, &vars, &files, &store, file)?;
        if let Some(text) = plan.read(&path)?
            && retained(&vars, &files, &store, file, &text, &compose)?.is_none()
        {
            clean.push(path)
        }
    }
    clean.push(dir.join("hack.env.json"));
    if scheduled.iter().any(|path| !clean.contains(path)) {
        return Err(refuse());
    }
    for source in plan.sources.values() {
        if !j.sources.iter().any(|s| s.path == source.path)
            || &FileState::read(&source.path)? != source
        {
            return Err(refuse());
        }
    }
    Ok(())
}

pub(super) const CHANGED: &str = "Refusing legacy env cleanup: source inventory or current delivery changed. No removals were confirmed. Keep the remaining legacy copies and existing keys. Once YAML layers exist, rerunning migration may not import changed legacy values. Reconcile chosen values with hack env set KEY --value-stdin (use --local for machine-local values, add --secret for secrets and preserve --env/--service), check delivery, then remove only copies confirmed obsolete. Values omitted.";

pub(super) fn preserves(
    ctx: &Context,
    vars: &[Entry],
    files: &dotenv::Files,
    store: &store::Entries,
    file: &str,
) -> Outcome<()> {
    let overlay = file.strip_prefix(".env.");
    let (mut current, _) =
        layers::Layers::load(&ctx.project.project_root, None, overlay, ctx.signal)
            .ok_or_else(refuse)?;
    current
        .unlock(
            &ctx.project.project_root,
            vars.iter()
                .flat_map(|v| v.scopes.iter().map(String::as_str)),
            false,
            ctx.signal,
        )
        .ok_or_else(refuse)?;
    let mut resolved = BTreeMap::new();
    for entry in vars {
        let Some(expected) = store.value(files, file, entry) else {
            if !entry.secret && std::env::var_os(&entry.key).is_some_and(|v| !v.is_empty()) {
                return Err(refuse());
            }
            continue;
        };
        for scope in &entry.scopes {
            if !resolved.contains_key(scope) {
                resolved.insert(scope, current.values(scope, false).ok_or_else(refuse)?);
            }
            if resolved[scope].get(&entry.key).map(|s| s.as_str()) != Some(expected) {
                return Err(refuse());
            }
        }
    }
    current.recheck(ctx.signal).ok_or_else(refuse)?;
    Ok(())
}
