//! Decode the compiler's JSON pointers in diagnostic order. Only managed
//! variable names and source locations are added to the public report.
use super::*;

#[derive(Serialize)]
pub(super) struct Reference<'a> {
    kind: &'static str,
    workload: Option<String>,
    variable: Option<String>,
    env_ref: Option<String>,
    pointer: &'a str,
    line: usize,
    column: usize,
    document: String,
}

impl Reference<'_> {
    pub(super) fn line(&self) -> String {
        let key = self
            .env_ref
            .as_ref()
            .or(self.variable.as_ref())
            .map(String::as_str)
            .unwrap_or(self.pointer);
        let location = format!("{} {}:{}", self.document, self.line, self.column);
        let target = if let Some(name) = &self.workload {
            let alias = self
                .variable
                .as_deref()
                .filter(|v| *v != key)
                .map_or(String::new(), |v| format!(" as {v}"));
            format!("{} {name} expects {key}{alias}", self.kind)
        } else {
            format!("{} expects {key}", self.pointer)
        };
        format!("{target}, which isn't set ({location}). Set it with hack env set {key}.")
    }
}

pub(super) fn describe<'a>(
    plan: &Plan,
    diagnostics: &'a [ResolveDiagnostic],
) -> io::Result<Vec<Reference<'a>>> {
    let mut missing = diagnostics
        .iter()
        .filter(|d| d.diagnostic.code == "missing_env_reference")
        .peekable();
    if missing.peek().is_none() {
        return Ok(Vec::new());
    }
    let plan = serde_json::to_value(plan)?;
    missing
        .map(|record| {
            let d = &record.diagnostic;
            let segments = d
                .pointer
                .split('/')
                .skip(1)
                .map(|s| s.replace("~1", "/").replace("~0", "~"))
                .collect::<Vec<_>>();
            let (kind, workload) = match &segments[..] {
                [section, name, field, _] if field == "environment" && section == "services" => {
                    ("service", Some(name.clone()))
                }
                [section, name, field, _] if field == "environment" && section == "jobs" => {
                    ("job", Some(name.clone()))
                }
                _ => ("other", None),
            };
            Ok(Reference {
                kind,
                workload,
                variable: segments.last().cloned(),
                env_ref: plan
                    .pointer(&d.pointer)
                    .and_then(|v| v.get("env_ref")?.as_str())
                    .map(str::to_owned),
                pointer: &d.pointer,
                line: d.line,
                column: d.column,
                document: symbol(record.document)?,
            })
        })
        .collect()
}
