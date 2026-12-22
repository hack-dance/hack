//! Batch import into one worktree-local layer. Resolve compatibility,
//! target identity and permissions before reading a single input byte.
mod parse;
use super::{
    write::{Destination, Write},
    yaml::Document,
    *,
};

#[derive(Serialize)]
struct Report<'a> {
    file: &'a Path,
    local: bool,
    scope: &'a str,
    secret: bool,
    changed: bool,
    created_key: bool,
    added: Vec<String>,
    updated: Vec<String>,
    unchanged: Vec<String>,
}

impl Report<'_> {
    fn print(&self, json: bool) -> io::Result<ExitCode> {
        if json {
            output::json(self)?
        } else {
            let verb = if self.changed {
                "Hydrated"
            } else {
                "No changes needed in"
            };
            output::text(&format!(
                "{verb} {} • worktree-local override • scope={} • {} added, {} updated, {} unchanged{}",
                self.file.display(),
                self.scope,
                self.added.len(),
                self.updated.len(),
                self.unchanged.len(),
                if self.created_key {
                    " • generated project env key"
                } else {
                    ""
                }
            ))?;
        }
        Ok(ExitCode::SUCCESS)
    }
}

fn import(
    plan: Write<'_>,
    mut doc: Document,
    scope: &str,
    mut entries: parse::Entries,
    json: bool,
    signal: &AtomicUsize,
) -> io::Result<ExitCode> {
    let mut result = Report {
        file: &plan.path,
        local: true,
        scope,
        secret: plan.encrypting(),
        changed: false,
        created_key: plan.created_key(),
        added: vec![],
        updated: vec![],
        unchanged: vec![],
    };
    entries.sort_by(|a, b| output::locale_cmp(&a.0, &b.0));
    for (key, value) in entries {
        if !result.secret && matches!(doc.previous(scope, &key), Some(yaml::Cell::Secure(_))) {
            return output::closed(
                json,
                "Refusing to hydrate without --secret: an imported key is stored as a secret in the machine-local env layer, and a plain import would replace its ciphertext with plaintext. Re-run with --secret, or first remove that key with `hack env unset <key> --local` if it should be stored as plain text. No env layer was changed.",
            );
        }
        let Some(stored) = plan.store(&mut doc, scope, &key, value) else {
            return output::closed(
                json,
                "Could not encrypt the imported env values. No env layer was changed.",
            );
        };
        let bucket = match doc.previous(scope, &key) {
            None => &mut result.added,
            Some(prior) if prior == &stored => {
                result.unchanged.push(key);
                continue;
            }
            Some(_) => &mut result.updated,
        };
        doc.change(scope, &key, Some(stored), false);
        bucket.push(key);
    }
    result.changed = !result.added.is_empty() || !result.updated.is_empty();
    let next = doc.encode();
    if !doc.matches(&next) {
        return output::closed(
            json,
            "Could not encode the env layer without changing a value. Nothing was stored.",
        );
    }
    // Even unchanged imports recheck the original file under both locks.
    // Publishing its exact text avoids rewriting a hand-edited layer.
    let publish = if result.changed {
        &next
    } else {
        plan.before.text.as_deref().unwrap_or(&next)
    };
    if let Err(error) = plan.publish(publish, signal) {
        if let Some(exit) = bundle::interrupted(signal) {
            return Ok(exit);
        }
        if error.kind() == io::ErrorKind::AlreadyExists {
            return output::closed(
                json,
                "Refusing to hydrate: another `hack env hydrate` is writing this project's machine-local env layer. Retry when it finishes. No env layer was changed.",
            );
        }
        if error.kind() == io::ErrorKind::InvalidData {
            return output::closed(
                json,
                "Refusing to hydrate: the machine-local env layer changed while hydration was preparing it. Re-run hydration. No env layer was changed.",
            );
        }
        return output::failure(
            json,
            "E_PATH_CONFLICT",
            "Could not confirm the env layer update. Inspect the selected layer before retrying.",
        );
    }
    result.print(json)
}

pub fn hydrate(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&[
        "path",
        "project",
        "no-interactive",
        "env",
        "service",
        "format",
        "secret",
        "key-env",
        "key-file",
        "file",
        "json",
    ]) {
        return None;
    }
    let json = cmd.flag("json");
    let object = match settings::trim(cmd.value("format").unwrap_or_default()) {
        "" | "env" => false,
        "json" => true,
        _ => {
            return Some(output::closed(
                json,
                &parse::refusal(r#"Invalid --format value. Expected "env" or "json"."#),
            ));
        }
    };
    let scope = cmd
        .value("service")
        .map(settings::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("global");
    if !layers::scope_name(scope) {
        return Some(output::usage(json, &cmd.path, mutate::SCOPE));
    }
    let layer = match cmd.value("env") {
        None => None,
        Some(raw) => resolve::overlay(raw)?,
    };
    let file = match layer.as_deref() {
        None => "hack.env.local.yaml".to_owned(),
        Some("local") => return None,
        Some(name) => format!("hack.env.{name}.local.yaml"),
    };
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    let result = (|| {
        let selected = Selection::read(cmd, signal)?;
        let source = parse::Source::select(cmd.value("file"))?;

        if layer.is_none() && legacy_local(&selected.project.root, signal)? {
            return None;
        }
        if selected.authored
            && let Some(error) = bundle::check(exe, json, signal)
        {
            return Some(error);
        }
        super::migration::automatic::run(
            cmd,
            signal,
            selected,
            || parse::read(&source, object, signal).map_err(|error| output::closed(json, &error)),
            |selected, early| {
                let mut plan = Write::prepare(cmd, selected, &file, Destination::Local, signal)?;
                if plan.before.readonly()
                    || !inputs::absent(
                        &plan.selected.project.dir.join(".internal/env-hydrate.lock"),
                    )
                {
                    return None;
                }
                let name = layer.as_deref().unwrap_or("default");
                let original = plan.before.text.as_deref();
                let doc = if plan.encrypting() {
                    Document::read(name, original)?
                } else {
                    Document::read_plain_edit(name, original)?
                };
                let authority = authority::Authority::prepare(cmd, &plan, &doc, None, signal)?;
                // No dispatch or retry after this point, even on a lost lock or signal.
                let entries = early.map_or_else(|| parse::read(&source, object, signal), Ok);
                if let Some(exit) = bundle::interrupted(signal) {
                    return Some(Ok(exit));
                }
                Some(match entries {
                    Ok(entries) => match authority.and_then(|p| p.finish(&plan, signal)) {
                        Err(e) => e.report(true, json),
                        Ok(owner) => {
                            plan.authority = owner;
                            import(plan, doc, scope, entries, json, signal)
                        }
                    },
                    Err(error) => output::closed(json, &error),
                })
            },
        )
    })();
    bundle::interrupted(signal).map(Ok).or(result)
}
