//! Assess a whole editor request before acquiring a writer or changing a file.
mod decode;
mod publish;
mod stage;

use super::*;
use decode::{Change, Edit, Patch};
use environment::editor as batch;
use zeroize::Zeroizing;

const LIMIT: usize = 512 * 1024;
const CHANGED: &str = "Changed outside Hack. Reload before saving.";
const INVALID: &str = "E_CONFIG_INVALID";
const CONFLICT: &str = "E_CONFLICT";
const READ_ONLY: &str = "E_LAYER_READ_ONLY";

fn public(name: &str) -> &str {
    if privacy::private(name) {
        "[redacted]"
    } else {
        name
    }
}
fn issue(id: &str, path: &[&str], line: Option<usize>, code: &str, message: &str) -> Value {
    let path = path.iter().map(|name| public(name)).collect::<Vec<_>>();
    json!({"layer":public(id),"path":path,"line":line,"code":code,"message":message})
}
pub(super) fn invalid(id: &str, path: &[&str], line: Option<usize>, message: &str) -> Value {
    issue(id, path, line, INVALID, message)
}

struct Prepared<'a> {
    layer: &'a Layer,
    text: Option<Zeroizing<String>>,
    source: bool,
    baseline: Option<Zeroizing<String>>,
    env: Vec<batch::Change>,
}

impl Prepared<'_> {
    fn before(&self) -> Option<&str> {
        self.baseline
            .as_deref()
            .map(String::as_str)
            .or_else(|| self.layer.contents())
    }
    fn batch(&self, inherits: bool) -> batch::Batch<'_> {
        batch::Batch {
            overlay: self.layer.overlay.as_deref(),
            local: self.layer.owner == "local",
            inherits,
            before: self.before(),
            changes: &self.env,
        }
    }
    fn edit(&mut self, edit: &Edit) -> Option<Result<(), Value>> {
        let id = &self.layer.id;
        let project = self.layer.kind == "project";
        let raw = self.text.as_deref().map(String::as_str);
        let updated = match edit {
            Edit::Project { path, value } => {
                field::change(raw.unwrap_or("{}\n"), path, value).map(Zeroizing::new)
            }
            Edit::Source { text } => {
                if self.layer.kind == "env" {
                    return Some(Err(issue(
                        id,
                        &[],
                        None,
                        READ_ONLY,
                        "Edit values in Env layers.",
                    )));
                }
                if project {
                    if let Some(reason) = syntax::issue(text) {
                        return Some(Err(reason));
                    }
                } else if let Some(line) = service::invalid_line(text) {
                    return Some(Err(issue(
                        id,
                        &[],
                        Some(line),
                        "E_CONFIG_PARSE",
                        "Expected valid Compose YAML.",
                    )));
                }
                let prior = raw.unwrap_or(if project { "{}" } else { "services: {}" });
                let restored = source::restore(prior, text, project);
                self.source = restored.is_some();
                restored.ok_or_else(|| {
                    invalid(
                        id,
                        &[],
                        None,
                        "Keep private fields in place or open the file in your editor.",
                    )
                })
            }
            Edit::Env {
                scope,
                key,
                value,
                secret,
            } => {
                let path = ["values", scope, key];
                if !environment::layers::scope_name(scope) {
                    return Some(Err(invalid(id, &path, None, "Choose a valid env scope.")));
                }
                if !*secret
                    && value
                        .as_str()
                        .is_some_and(|value| privacy::private(value) || privacy::sensitive(key))
                {
                    return Some(Err(invalid(id, &path, None, "Set this value as a secret.")));
                }
                self.env.push(batch::Change {
                    scope: scope.clone(),
                    key: key.clone(),
                    value: value.as_str().map(|s| Zeroizing::new(s.to_owned())),
                    secret: *secret,
                });
                return Some(Ok(()));
            }
            Edit::Service {
                service,
                field,
                value,
            } => form::change(raw?, service, field, value)?,
            Edit::Route {
                service,
                sites,
                port,
            } => form::route(raw?, service, sites, port)?,
        };
        Some(updated.map(|value| self.text = Some(value)))
    }
}

#[derive(Default)]
struct Assessment<'a> {
    files: IndexMap<String, Prepared<'a>>,
    issues: Vec<Value>,
    previews: serde_json::Map<String, Value>,
    projected: Option<Snapshot>,
    writer: Option<batch::Writer>,
    migration: Option<environment::migration::implicit::Preview>,
}
impl<'a> Assessment<'a> {
    fn code(&self) -> Option<&'static str> {
        if self.issues.is_empty() {
            return None;
        }
        Some(
            [CONFLICT, READ_ONLY]
                .into_iter()
                .find(|code| self.issues.iter().any(|i| i["code"] == *code))
                .unwrap_or(INVALID),
        )
    }
    fn prepare(&mut self, saved: &'a Snapshot, patch: &Patch, change: &Change) -> Option<()> {
        let id = &change.layer;
        let layer = saved.layers.iter().find(|l| l.id == *id);
        let mixed = patch.changes.iter().any(|other| {
            !std::ptr::eq(change, other)
                && other.layer == *id
                && (matches!(change.edit, Edit::Source { .. })
                    || matches!(other.edit, Edit::Source { .. }))
        });
        let problem = if let Some(layer) = layer.filter(|l| l.writable && !l.legacy()) {
            if !patch.base.contains_key(id) {
                issue(
                    id,
                    &[],
                    None,
                    CONFLICT,
                    "Include the layer's base revision.",
                )
            } else if mixed {
                invalid(
                    id,
                    &[],
                    None,
                    "Use one Source replacement or structured changes for this file.",
                )
            } else if !change.edit.matches(layer.kind) {
                invalid(id, &[], None, "This change belongs in a different layer.")
            } else {
                let file = self.files.entry(id.clone()).or_insert_with(|| Prepared {
                    layer,
                    text: layer.text.clone(),
                    source: false,
                    baseline: None,
                    env: vec![],
                });
                return match file.edit(&change.edit)? {
                    Ok(()) => Some(()),
                    Err(problem) => {
                        self.issues.push(problem);
                        Some(())
                    }
                };
            }
        } else {
            issue(id, &[], None, READ_ONLY, "This layer is read-only.")
        };
        self.issues.push(problem);
        Some(())
    }

    fn assess(
        saved: &'a Snapshot,
        patch: &Patch,
        cmd: &Invocation,
        signal: &AtomicUsize,
    ) -> Option<Self> {
        let mut plan = Self::default();
        for (id, base) in &patch.base {
            if !saved
                .layers
                .iter()
                .any(|l| l.id == *id && l.revision == *base)
            {
                plan.issues.push(issue(id, &[], None, CONFLICT, CHANGED));
            }
        }
        if !plan.issues.is_empty() {
            return Some(plan);
        }
        for change in &patch.changes {
            plan.prepare(saved, patch, change)?;
        }
        if plan.code() == Some(CONFLICT) {
            return Some(plan);
        }
        for (id, file) in &plan.files {
            if file.text.as_ref().is_some_and(|t| t.len() > LIMIT) {
                plan.issues.push(invalid(
                    id,
                    &[],
                    None,
                    "The updated file exceeds the 512 KiB limit.",
                ));
            }
        }
        if plan
            .files
            .values()
            .any(|file| file.text.as_ref().is_some_and(|t| t.len() > LIMIT))
        {
            return Some(plan);
        }
        let legacy::Family::Compose(project) = selected(cmd, signal)? else {
            return None;
        };
        if project != saved.project {
            return None;
        }
        let proposed = plan
            .files
            .get("1")
            .and_then(|f| f.text.as_deref())
            .map(String::as_str);
        let mut next = Snapshot::read(cmd, project, signal, proposed)?;
        if !stage::stage(&mut plan, saved, &next, patch, cmd, signal)? {
            return Some(plan);
        }
        let proposed = plan
            .files
            .get("1")
            .and_then(|f| f.text.as_deref())
            .map(String::as_str);
        if let Some(m) = &plan.migration
            && let Some(text) = m.output(&saved.layers[0].file)
        {
            let legacy::Family::Compose(current) = selected(cmd, signal)? else {
                return None;
            };
            if current != saved.project {
                return None;
            }
            next = Snapshot::read(cmd, current, signal, Some(proposed.unwrap_or(text)))?;
        }
        if proposed.is_some() || plan.migration.is_some() {
            if let Some(reason) = overlay_conflict(saved, &next, plan.migration.as_ref())? {
                plan.issues
                    .push(invalid("1", &["env", "defaultOverlay"], None, reason));
                return Some(plan);
            }
            if let Some(text) = proposed
                && plan.files["1"].source
            {
                field::validate(text, &mut plan.issues);
            }
        }
        let mut encrypt = false;
        for (id, file) in plan.files.iter_mut().filter(|(_, f)| !f.env.is_empty()) {
            if file.layer.owner == "local" {
                worktree::untracked(&next.project.root, &file.layer.file, signal)?;
            }
            encrypt |= file.env.iter().any(batch::Change::encrypts);
            file.text = file.batch(next.primary.is_some()).render(None)?;
            if file.text.as_ref().is_some_and(|t| t.len() > LIMIT) {
                plan.issues.push(invalid(
                    id,
                    &[],
                    None,
                    "The updated file exceeds the 512 KiB limit.",
                ));
            }
        }
        if plan
            .files
            .values()
            .any(|f| f.text.as_ref().is_some_and(|t| t.len() > LIMIT))
        {
            return Some(plan);
        }
        if encrypt && cmd.path == "config apply" && plan.issues.is_empty() {
            let root = &next.project.root;
            let writer = if let Some(text) = plan
                .migration
                .as_ref()
                .and_then(|m| m.output(&root.join(".hack.secret.key")))
            {
                batch::Writer::planned(root, text)?
            } else {
                batch::Writer::prepare(root, signal)?
            };
            for file in plan.files.values() {
                file.batch(next.primary.is_some()).opens(&writer)?;
            }
            plan.writer = Some(writer);
        }
        for layer in &mut next.layers {
            if let Some(file) = plan
                .files
                .get(&layer.id)
                .filter(|file| file.layer.file == layer.file)
            {
                layer.text.clone_from(&file.text);
            }
        }
        let view = next.view()?;
        for layer in view["layers"].as_array()? {
            let id = layer["id"].as_str()?;
            if plan.files.contains_key(id) && layer["kind"] != "env" {
                plan.previews.insert(id.to_owned(), layer["source"].clone());
            }
        }
        plan.issues
            .extend(view["issues"].as_array()?.iter().cloned());
        plan.projected = Some(next);
        Some(plan)
    }
}

fn overlay_conflict(
    before: &Snapshot,
    after: &Snapshot,
    migration: Option<&environment::migration::implicit::Preview>,
) -> Option<Option<&'static str>> {
    let protected = protected_overlays(&Snapshot::project_value(&before.layers[0])?);
    if protected.is_empty() {
        return Some(None);
    }
    let next = Snapshot::project_value(&after.layers[0])?;
    let remaining = protected_overlays(&next);
    let has_value = |name: &str| {
        let mut pending = vec![&next];
        while let Some(cell) = pending.pop() {
            match cell {
                Value::Array(list) => pending.extend(list.iter()),
                Value::Object(map) => pending.extend(map.values()),
                Value::String(s) if slug(s).as_deref() == Some(name) => return true,
                _ => {}
            }
        }
        false
    };
    for name in protected.difference(&remaining) {
        if has_value(name) {
            return Some(Some(
                "Remove the remaining private overlay reference before replacing this setting.",
            ));
        }
        let legacy = before.project.dir.join(format!(".env.{name}"));
        if legacy.file_name()?.len() <= 255 && !inputs::absent(&legacy) {
            return Some(Some(
                "Move or rename the env layer with a private filename before replacing this setting.",
            ));
        }
        if let Some(m) = migration
            && [".yaml", ".local.yaml"].iter().any(|suffix| {
                m.output(&before.project.dir.join(format!("hack.env.{name}{suffix}")))
                    .is_some()
            })
        {
            return Some(Some(
                "Migration would expose a private overlay name. Resolve the conflicting project setting or legacy env input before retrying.",
            ));
        }
        if migration.is_none()
            && !batch::modern(&before.project.dir, after.primary.as_deref())?
            && !inputs::absent(&before.project.dir.join("hack.env.json"))
        {
            let contract: Value = serde_json::from_str(&inputs::document(
                &before.project.dir.join("hack.env.json"),
            )??)
            .ok()?;
            let config = Snapshot::project_value(&after.layers[0])?;
            if config
                .pointer("/controlPlane/secrets/storePlaintextInBackend")
                .and_then(Value::as_bool)
                == Some(true)
                || contract
                    .get("vars")?
                    .as_array()?
                    .iter()
                    .any(|var| var["source"] == "keychain")
            {
                return Some(Some(
                    "The legacy secret store may contain this overlay. Migrate the legacy env before replacing this setting.",
                ));
            }
        }
        if resolve::overlay(name).flatten().is_none() {
            continue;
        }
        for root in [
            Some(&before.project.root),
            before.primary.as_ref(),
            after.primary.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            for suffix in [".yaml", ".local.yaml"] {
                let path = root.join(".hack").join(format!("hack.env.{name}{suffix}"));
                if !inputs::absent(&path) && path.file_name()?.len() <= 255 {
                    return Some(Some(
                        "Move or rename the env layer with a private filename before replacing this setting.",
                    ));
                }
            }
        }
    }
    Some(None)
}

const BAD: &str = "Expected a config patch with base revisions and a changes array.";

/// Read exactly one bounded request, even when stdin is a socket. A console
/// or closed descriptor is an empty patch, never a request for a prompt.
fn request(signal: &AtomicUsize) -> Result<Zeroizing<Vec<u8>>, &'static str> {
    use environment::input::{Error, bytes};
    use std::os::{fd::AsFd, unix::fs::FileTypeExt};
    let input = io::stdin().lock();
    let fd = input.as_fd().try_clone_to_owned().map_err(|_| BAD)?;
    let kind = std::fs::File::from(fd)
        .metadata()
        .map_err(|_| BAD)?
        .file_type();
    if !kind.is_file() && !kind.is_fifo() && !kind.is_socket() {
        return Err(BAD);
    }
    bytes(&input, LIMIT * 4, None, signal).map_err(|error| match error {
        Error::TooLarge => "Config patch exceeds the 2 MiB limit.",
        _ => BAD,
    })
}

/// The legacy owner receives the original request only for an unsupported
/// *read-only preflight*. A save or an uncertain save never reaches here.
fn transfer(exe: &Path, input: &[u8], signal: &AtomicUsize) -> io::Result<ExitCode> {
    use std::{io::Write, time::Duration};
    if let Some(status) = crate::process::interrupted_exit(signal) {
        return Ok(status);
    }
    let Ok(mut tool) = crate::launcher::compatibility_command(
        exe,
        &std::env::args_os().skip(1).collect::<Vec<_>>(),
    ) else {
        return output::failure(
            true,
            INVALID,
            "Could not read or update the selected config.",
        );
    };
    match crate::process::Task::capture(&mut tool, input, signal, Duration::from_secs(300)) {
        Ok(report) => {
            io::stdout().lock().write_all(&report.stdout)?;
            io::stderr().lock().write_all(&report.stderr)?;
            Ok(ExitCode::from(report.status.code().unwrap_or(1) as u8))
        }
        Err(_) => match crate::process::interrupted_exit(signal) {
            Some(status) => Ok(status),
            None => output::failure(
                true,
                INVALID,
                "Could not confirm the selected config. Reload before saving.",
            ),
        },
    }
}

pub(crate) fn run(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    let save = cmd.path == "config apply";
    if !cmd.flag("json") {
        let message = if save {
            "Use hack config apply --json with a patch on stdin."
        } else {
            "--stdin requires --json."
        };
        return Some(output::usage(false, &cmd.path, message));
    }
    if !save
        && ["file", "profile", "domain"]
            .iter()
            .any(|key| cmd.value(key).is_some())
    {
        return Some(output::usage(
            true,
            &cmd.path,
            "--stdin checks a Compose config patch and cannot be combined with --file, --profile or --domain.",
        ));
    }
    if !cmd.only(&["json", "stdin", "path", "branch", "env", "no-interactive"]) {
        return None;
    }
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    let raw = match request(signal) {
        Ok(input) => input,
        Err(message) => {
            return Some(match crate::process::interrupted_exit(signal) {
                Some(status) => Ok(status),
                None => output::failure(true, "E_USAGE", message),
            });
        }
    };
    let Some(patch) = Patch::read(&raw) else {
        return Some(output::failure(true, "E_USAGE", BAD));
    };
    Some(process(cmd, exe, &raw, &patch, signal, save))
}

fn process(
    cmd: &Invocation,
    exe: &Path,
    raw: &[u8],
    patch: &Patch,
    signal: &AtomicUsize,
    save: bool,
) -> io::Result<ExitCode> {
    let project = match selected(cmd, signal) {
        Some(legacy::Family::Compose(project)) => project,
        Some(legacy::Family::Native) => return inputs::legacy_only(true),
        Some(legacy::Family::Conflict) => return inputs::conflict(true),
        _ => {
            return output::failure(
                true,
                CONFLICT,
                "The selected checkout is no longer available. Reload before saving.",
            );
        }
    };
    let Some(saved) = Snapshot::capture(cmd, project, signal) else {
        return read_error(cmd, signal).unwrap_or_else(|| transfer(exe, raw, signal));
    };
    let Some(mut plan) = Assessment::assess(&saved, patch, cmd, signal) else {
        return transfer(exe, raw, signal);
    };
    if let Some(status) = crate::process::interrupted_exit(signal) {
        return Ok(status);
    }
    if !save {
        if saved.current(cmd, signal).is_none() {
            return output::failure(true, CONFLICT, CHANGED);
        }
        return output::result(json!({"schema":SCHEMA,"valid":plan.issues.is_empty(),"issues":plan.issues,"previews":plan.previews})).map(|()|ExitCode::SUCCESS);
    }
    if let Some(code) = plan.code() {
        return output::with_detail(
            true,
            code,
            "Config could not be saved.",
            json!({"issues":plan.issues}),
        );
    }
    publish::save(&saved, &mut plan, patch, cmd, signal)
}
