//! A bounded, read-only legacy preview. The public result contains field
//! names and decisions only. A partial mapping never becomes a candidate.
mod acquire;
pub(crate) mod adoption;
mod mapping;
mod network;
mod parser;
mod readiness;
mod resources;
mod routes;
mod storage;
#[cfg(test)]
mod tests;
mod workload;

use crate::{cli::Invocation, output, process::QuitSignals, settings};
use hack_config_compiler::{CompileResult, compile};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Write},
    path::Path,
    process::ExitCode,
    sync::atomic::{AtomicUsize, Ordering},
};
use zeroize::Zeroizing;

const CONFIG: &str = "config";
const COMPOSE: &str = "compose";
const UNSAFE: &str = "unsafe_changed_or_unavailable_input";
const STORAGE_HELP: &str = "To keep dev_host and named volumes together, Hack needs a matching Compose route it can retain. Keep your existing files and volumes.";
const STORAGE: &str = "dev_host_with_storage_requires_retained_route";

fn pointer(parent: &str, key: &str) -> String {
    format!("{parent}/{}", key.replace('~', "~0").replace('/', "~1"))
}
fn name(s: &str) -> bool {
    s.split('-').all(|p| {
        !p.is_empty()
            && p.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    })
}
fn only(v: &Value, keys: &[&str]) -> bool {
    v.as_object()
        .is_some_and(|m| m.keys().all(|k| keys.contains(&k.as_str())))
}
fn static_text(v: &Value) -> Option<&str> {
    v.as_str()
        .filter(|s| !s.is_empty() && !s.contains(['$', '\0']))
}

#[derive(Debug, Clone, Serialize)]
struct Field {
    document: &'static str,
    pointer: String,
    line: usize,
    column: usize,
    status: &'static str,
    code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<String>,
}
impl Field {
    fn refusal(document: &'static str, pointer: &str, code: &'static str) -> Self {
        Self {
            document,
            pointer: pointer.into(),
            line: 1,
            column: 1,
            status: "refused",
            code,
            target: None,
        }
    }
    fn print(&self, out: &mut impl Write) -> io::Result<()> {
        let path = if self.pointer.is_empty() {
            "/"
        } else {
            &self.pointer
        };
        writeln!(
            out,
            "{} {} ({}:{}): {} {}",
            self.document,
            json!(path),
            self.line,
            self.column,
            self.status,
            self.code
        )
    }
    fn advice(&self) -> Option<&'static str> {
        Some(match self.code {
            STORAGE => STORAGE_HELP,
            "isolated_ingress_unsupported" => {
                "Keep the Compose file to preserve its isolated ingress network. A route alone cannot preserve isolation."
            }
            "http_probe_contract_unsupported" => {
                "Keep healthcheck.x-hack-http in the Compose file. Converting it would lose the HTTP startup timing."
            }
            "native_application_pending" => match self.pointer.as_str() {
                "/internal" => {
                    "Keep internal DNS and TLS settings in hack.config.json. Native config does not apply them yet."
                }
                "/logs" => {
                    "Keep log backend and cleanup settings in hack.config.json. Native config does not apply them yet."
                }
                _ => "Keep this setting in the existing project until native config applies it.",
            },
            "unsupported_network_policy" => {
                "Keep the network declaration. Check whether the service uses an external network or custom driver options."
            }
            "one_shot_label_contract_unsupported" => {
                "Review the service labels, matching dev host, upstream, TLS and network attachments. Keep custom labels in Compose."
            }
            _ => return None,
        })
    }
}

/// Index by pointer to keep ordinary field operations logarithmic. A
/// subtree match includes children at a segment boundary, never siblings
/// whose key merely has the same prefix.
#[derive(Default)]
struct Fields(BTreeMap<&'static str, BTreeMap<String, Vec<Field>>>);
impl Fields {
    fn position(&self, path: &str) -> Option<(usize, usize)> {
        let field = self.0.get(COMPOSE)?.get(path)?.first()?;
        Some((field.line, field.column))
    }
    fn add(&mut self, field: Field) {
        self.0
            .entry(field.document)
            .or_default()
            .entry(field.pointer.clone())
            .or_default()
            .push(field);
    }
    fn visit(
        &mut self,
        doc: &'static str,
        path: &str,
        nested: bool,
        mut edit: impl FnMut(&mut Field),
    ) -> bool {
        let map = self.0.entry(doc).or_default();
        let mut found = false;
        if let Some(items) = map.get_mut(path) {
            for f in items {
                found = true;
                edit(f);
            }
        }
        if nested {
            let start = format!("{path}/");
            for (_, items) in map
                .range_mut(start.clone()..)
                .take_while(|(k, _)| k.starts_with(&start))
            {
                for f in items {
                    found = true;
                    edit(f);
                }
            }
        }
        found
    }
    fn mark(
        &mut self,
        doc: &'static str,
        path: &str,
        target: &str,
        code: &'static str,
        nested: bool,
    ) {
        self.visit(doc, path, nested, |f| {
            f.status = if code == "exact" {
                "exact"
            } else {
                "normalized"
            };
            f.code = code;
            f.target = Some(target.to_owned());
        });
    }
    fn exact(&mut self, doc: &'static str, path: &str, target: &str) {
        self.mark(doc, path, target, "exact", false);
    }
    fn refuse(&mut self, doc: &'static str, path: &str, code: &'static str) {
        self.reject(doc, path, code, false);
    }
    fn reject(&mut self, doc: &'static str, path: &str, code: &'static str, nested: bool) {
        if !self.visit(doc, path, nested, |f| {
            f.status = "refused";
            f.code = code;
        }) {
            self.add(Field::refusal(doc, path, code));
        }
    }
    fn sorted(self) -> Vec<Field> {
        let mut fields = self
            .0
            .into_values()
            .flat_map(BTreeMap::into_values)
            .flatten()
            .collect::<Vec<_>>();
        fields.sort_by(|a, b| {
            output::locale_cmp(a.document, b.document)
                .then_with(|| output::locale_cmp(&a.pointer, &b.pointer))
        });
        fields
    }
}

#[derive(Serialize)]
struct Report {
    report_version: u8,
    complete: bool,
    adoption: &'static str,
    fields: Vec<Field>,
}
impl Report {
    fn new(fields: Vec<Field>, candidate: bool) -> Self {
        Self {
            report_version: 1,
            complete: candidate && fields.iter().all(|f| f.status != "refused"),
            adoption: "not_performed",
            fields,
        }
    }
    fn failed(code: &'static str) -> Self {
        Self::new(vec![Field::refusal(CONFIG, "", code)], false)
    }
    fn print(self, machine: bool) -> io::Result<ExitCode> {
        if machine {
            output::json(&self)?;
        } else {
            let mut out = io::stdout().lock();
            writeln!(
                out,
                "Native import preview {}; no inputs or resources changed.",
                if self.complete { "complete" } else { "refused" }
            )?;
            let mut hints = Vec::new();
            for f in &self.fields {
                f.print(&mut out)?;
                if let Some(h) = f.advice()
                    && !hints.contains(&h)
                {
                    hints.push(h);
                }
            }
            for hint in &hints {
                writeln!(out, "- {hint}")?;
            }
            if self.complete || !hints.is_empty() {
                writeln!(
                    out,
                    "Import previews files only. Use hack config adopt --dry-run on the Compose backend to check existing resources."
                )?;
            }
        }
        Ok(if self.complete {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        })
    }
}
fn compiled(candidate: &Value) -> bool {
    let bytes = Zeroizing::new(serde_json::to_vec(candidate).expect("JSON input"));
    matches!(compile(&bytes, &[]), CompileResult::Success { .. })
}
fn preview(root: &Path, signal: &AtomicUsize) -> Report {
    let sources = match acquire::Sources::read(root) {
        Ok(s) => s,
        Err(code) => return Report::failed(code),
    };
    let (mut result, candidate) = mapping::convert(&sources.config.text, &sources.compose.text);
    if let Some(candidate) = candidate
        && !compiled(&candidate)
    {
        result.complete = false;
        result
            .fields
            .push(Field::refusal(CONFIG, "", "candidate_compiler_refused"));
        result.fields.sort_by(|a, b| {
            output::locale_cmp(a.document, b.document)
                .then_with(|| output::locale_cmp(&a.pointer, &b.pointer))
        });
    }
    if signal.load(Ordering::Acquire) != 0 || !sources.fresh(root) {
        return Report::failed(UNSAFE);
    }
    result
}
pub(crate) fn run(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&["dry-run", "path", "json", "no-interactive"]) {
        return None;
    }
    if !cmd.flag("dry-run") {
        return Some(output::usage(
            cmd.flag("json"),
            &cmd.path,
            "config import requires --dry-run; adoption and draft export are unavailable.",
        ));
    }
    // The embedded compiler cannot substitute for an explicitly selected
    // adapter. Resolve this before opening the checkout.
    if std::env::var_os("HACK_CONFIG_COMPILER_BINARY").is_some() {
        return None;
    }
    let signals = QuitSignals::listen().ok()?;
    let root = settings::absolute(Path::new(cmd.value("path").unwrap_or(".")))?;
    let report = preview(&root, &signals.status);
    if let Some(exit) = super::bundle::interrupted(&signals.status) {
        return Some(Ok(exit));
    }
    Some(report.print(cmd.flag("json")))
}
