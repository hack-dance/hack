//! A checkout can retain its original .env after someone else migrated the
//! project. Only global values from the base selection protect that input.
//! The selected overlay and service affect the export, never this comparison.
use super::*;

pub(super) fn reconcile(
    selected: &Selection,
    text: &str,
    signal: &AtomicUsize,
) -> Option<Result<Layers, String>> {
    let root = &selected.project.root;
    let (mut base, _) = Layers::inspect_project(root, selected.primary.as_deref(), None, signal)?;
    if base.has_references() {
        return None;
    }
    unlock(selected, &mut base, signal)?;
    let mut missing = crate::legacy_env::parse(text)?;
    let malformed = missing
        .keys()
        .filter(|name| !layers::variable(name))
        .count();
    missing.retain(|name, _| layers::variable(name));
    base.visit_values(base.winning("global", false)?, |_, key, value| {
        let value = Zeroizing::new(value);
        if missing.get(key) == Some(&value) {
            missing.swap_remove(key);
        }
        Some(())
    })?;
    if missing.is_empty() && malformed == 0 {
        // Keep ambiguous Compose syntax with the migration owner.
        (migration::ambiguous_lines(text) == 0).then_some(())?;
        return Some(Ok(base));
    }

    let mut reasons = Vec::new();
    if !missing.is_empty() {
        let mut keys = missing.into_keys().collect::<Vec<_>>();
        keys.sort_by(|a, b| output::locale_cmp(a, b));
        reasons.push(format!("sets {}", keys.join(", ")));
    }
    if malformed != 0 {
        let noun = if malformed == 1 { "entry" } else { "entries" };
        reasons.push(format!("has {malformed} malformed {noun} (not shown, because a malformed line may contain a value)"));
    }
    Some(Err(format!(
        "Refusing to materialize: this checkout {} in its legacy .hack/.env files, and the env layers don't deliver those values, so they could be lost. Run `hack doctor --migrate-env-config` first, or remove what you don't need.",
        reasons.join("; ")
    )))
}
