//! Inventory and protect values in their owning checkout. Unlike execution,
//! protection visits every matching entry, including shadowed scopes, without
//! writing inherited files. No value is part of the report.
use super::{
    authority::Authority,
    write::{Destination, Prior, Write},
    yaml::{Cell, Document},
    *,
};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    key: String,
    scope: String,
    file_path: PathBuf,
    environment: Option<String>,
    local: bool,
}
#[derive(Serialize)]
struct Report {
    operation: &'static str,
    entries: Vec<Entry>,
}
impl Report {
    fn print(&self, json: bool) -> io::Result<ExitCode> {
        if json {
            output::json(self)?;
        } else if self.entries.is_empty() {
            output::text("No matching plaintext entries.")?;
        } else {
            for entry in &self.entries {
                output::text(&format!(
                    "{}\t{}\t{}\t{}",
                    entry.key,
                    entry.scope,
                    entry.environment.as_deref().unwrap_or("default"),
                    entry.file_path.display()
                ))?;
            }
        }
        Ok(ExitCode::SUCCESS)
    }
}

struct Layer {
    file: String,
    env: Option<String>,
    local: bool,
    doc: Document,
    before: Prior,
    entries: Vec<Entry>,
}

impl Layer {
    fn read(dir: &Path, file: &str, legacy: bool) -> Option<Self> {
        let stem = file.strip_prefix("hack.env.")?.strip_suffix(".yaml")?;
        let (label, local) = if stem == "local" && !legacy {
            ("default", true)
        } else if let Some(name) = stem.strip_suffix(".local") {
            (name, true)
        } else {
            (stem, false)
        };
        let env = resolve::overlay(label)?;
        if env.as_deref().unwrap_or("default") != label {
            return None;
        }
        let before = Prior::read(&dir.join(file))?;
        let doc = Document::read(label, Some(before.text.as_deref()?))?;
        Some(Self {
            file: file.to_owned(),
            env,
            local,
            doc,
            before,
            entries: vec![],
        })
    }

    fn inspect(&mut self, dir: &Path, targets: &mut [Target<'_>], service: Option<&str>) {
        for (scope, key, cell) in self.doc.entries() {
            let mut selected = targets.is_empty() && service.is_none_or(|s| s == scope);
            for target in targets.iter_mut() {
                if target.key == key && target.scope.is_none_or(|s| s == scope) {
                    target.found = true;
                    selected = true;
                }
            }
            if selected && matches!(cell, Cell::Plain(_)) {
                self.entries.push(Entry {
                    key: key.to_owned(),
                    scope: scope.to_owned(),
                    file_path: dir.join(&self.file),
                    environment: self.env.clone(),
                    local: self.local,
                });
            }
        }
        self.entries.sort_by(|a, b| {
            output::locale_cmp(&a.scope, &b.scope).then_with(|| output::locale_cmp(&a.key, &b.key))
        });
    }

    fn plan<'a>(
        &self,
        cmd: &'a Invocation,
        selection: &Selection,
        signal: &AtomicUsize,
    ) -> Option<Write<'a>> {
        let current = Selection::read(cmd, signal)?;
        if current != *selection || self.before.readonly() {
            return None;
        }
        let place = if self.local {
            Destination::Local
        } else {
            Destination::Shared
        };
        let plan = Write::prepare(cmd, current, &self.file, place, signal)?;
        (plan.before == self.before).then_some(plan)
    }

    fn encode(&mut self, owner: &Authority) -> Option<String> {
        for entry in &self.entries {
            let (scope, key) = (&entry.scope, &entry.key);
            let Cell::Plain(value) = self.doc.previous(scope, key)? else {
                return None;
            };
            let value = value.clone();
            let stored = owner.store(&mut self.doc, scope, key, value)?;
            self.doc.change(scope, key, Some(stored), false);
        }
        let next = self.doc.encode();
        self.doc.matches(&next).then_some(next)
    }
}

struct Target<'a> {
    scope: Option<&'a str>,
    key: &'a str,
    found: bool,
}

fn files(dir: &Path) -> Option<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir).ok()? {
        let name = entry.ok()?.file_name().into_string().ok()?;
        if name.starts_with("hack.env.") && name.ends_with(".yaml") {
            names.push(name);
        }
    }
    names.sort_by(|a, b| output::locale_cmp(a, b));
    Some(names)
}

fn unchanged(dir: &Path, layers: &[Layer]) -> Option<()> {
    if !files(dir)?.iter().eq(layers.iter().map(|l| &l.file))
        || layers
            .iter()
            .any(|l| Prior::read(&dir.join(&l.file)).as_ref() != Some(&l.before))
    {
        return None;
    }
    Some(())
}

fn commit(
    cmd: &Invocation,
    selection: &Selection,
    layers: &mut [Layer],
    signal: &AtomicUsize,
) -> Option<Result<(), authority::Refusal>> {
    let root = &selection.project.root;
    let dir = &selection.project.dir;
    let reader = keys::Request::default().resolve(root, signal)?;
    if reader.is_none() && layers.iter().any(|l| l.doc.has_secrets()) {
        return Some(Err(authority::Refusal::AlreadyEncrypted));
    }
    for layer in layers.iter() {
        let label = layer.doc.label(layer.local);
        if !layer
            .doc
            .opens(reader.as_ref().map(keys::Key::text), &label, None)
        {
            return None;
        }
        if !layer.entries.is_empty() {
            layer.plan(cmd, selection, signal)?;
        }
    }
    let current = || {
        selection.unchanged()?;
        unchanged(dir, layers)?;
        Some(())
    };
    current()?;
    let key = if authority::install_required(root, reader.as_ref(), signal)? {
        let job = match keys::Install::prepare(root, reader, signal)? {
            Ok(job) => job,
            Err(e) => return Some(Err(e)),
        };
        match job.apply(signal, current) {
            Ok((key, _)) => key,
            Err(e) => return Some(Err(e)),
        }
    } else {
        reader?
    };
    // Even a failed first layer may have published an encryption key. Never
    // transfer this invocation after the key or any layer could have changed.
    let result = (|| {
        let mut updates = Vec::new();
        for (index, layer) in layers.iter_mut().enumerate() {
            if layer.entries.is_empty() {
                continue;
            }
            let label = layer.doc.label(layer.local);
            let owner = Authority::protect(root, label, &key, signal)?;
            let next = layer.encode(&owner)?;
            updates.push((index, owner, next));
        }
        unchanged(dir, layers)?;
        for (index, owner, text) in updates {
            let mut plan = layers[index].plan(cmd, selection, signal)?;
            plan.authority = Some(owner);
            plan.publish(&text, signal).ok()?;
        }
        Some(())
    })();
    Some(result.ok_or(authority::Refusal::Protection))
}

pub fn protect(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&[
        "path",
        "project",
        "env",
        "service",
        "json",
        "no-interactive",
        "@keys",
    ]) {
        return None;
    }
    let json = cmd.flag("json");
    let filter = match cmd.value("env") {
        Some(raw) => Some(resolve::overlay(raw)?),
        None => None,
    };
    let service = cmd.value("service").map(settings::trim);
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    let result = (|| {
        let selection = Selection::read(cmd, signal)?;
        if selection.authored
            && let Some(e) = bundle::check(exe, json, signal)
        {
            return Some(e);
        }
        if !mutate::modern(&selection)? {
            return Some(output::usage(
                json,
                &cmd.path,
                "This command requires YAML env layers. Run hack doctor --migrate-env-config first.",
            ));
        }
        let mut targets = vec![];
        for raw in cmd.values("@keys") {
            let (scope, key) = match mutate::target(cmd, raw) {
                Ok(pair) => pair,
                Err(message) => return Some(output::closed(json, message)),
            };
            targets.push(Target {
                key,
                scope: (service.is_some() || raw.contains('.')).then_some(scope),
                found: false,
            });
        }
        let inventory = targets.is_empty();

        let legacy = legacy_local(&selection.project.root, signal)?;
        let dir = &selection.project.dir;
        let mut layers = vec![];
        for file in files(dir)? {
            let mut layer = Layer::read(dir, &file, legacy)?;
            if filter.as_ref().is_none_or(|wanted| *wanted == layer.env) {
                if inventory
                    && service.is_some_and(|s| !layers::scope_name(s))
                    && layer
                        .doc
                        .entries()
                        .any(|(_, _, c)| matches!(c, Cell::Plain(_)))
                {
                    return Some(output::closed(json, mutate::SCOPE));
                }
                layer.inspect(dir, &mut targets, service);
            }
            layers.push(layer);
        }
        if targets.iter().any(|t| !t.found) {
            return Some(output::closed(
                json,
                "One or more requested env keys do not exist in the selected layers. Run hack env protect to inspect plaintext names, then retry (values omitted).",
            ));
        }
        selection.unchanged()?;
        if !inventory
            && layers.iter().any(|layer| !layer.entries.is_empty())
            && let Err(err) = commit(cmd, &selection, &mut layers, signal)?
        {
            return Some(err.report(false, json));
        }
        let report = Report {
            operation: if inventory { "inventory" } else { "protect" },
            entries: layers.into_iter().flat_map(|l| l.entries).collect(),
        };
        Some(report.print(json))
    })();
    bundle::interrupted(signal).map(Ok).or(result)
}
