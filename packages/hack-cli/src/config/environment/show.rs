//! Resolve names and metadata first. Only explicit plaintext requests load
//! winning values. Secrets require a single-key read or a terminal reveal.
mod legacy;
mod list;
mod plain;
pub(super) use plain::{visit_plain, visit_scalars};

use super::{
    Overlay, Selection, bundle, inputs, keys,
    layers::{self, Layers, Winner},
    resolve,
};
use crate::{cli::Invocation, output, process::QuitSignals, settings};
use indexmap::IndexMap;
use serde::Serialize;
use std::{
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::atomic::AtomicUsize,
};

struct Request<'a> {
    scope: &'a str,
    key: Option<&'a str>,
    requested: Option<Option<String>>,
    target: &'a str,
    source: keys::Request,
    disclosure: plain::Disclosure<'a>,
}

impl<'a> Request<'a> {
    fn parse(cmd: &'a Invocation) -> Option<Self> {
        if !cmd.only(&[
            "path",
            "project",
            "env",
            "service",
            "target",
            "json",
            "plaintext-values",
            "show-values",
            "show-secrets",
            "key-env",
            "key-file",
            "no-interactive",
            "@key",
        ]) {
            return None;
        }
        if cmd.path == "env explain"
            && (cmd.value("key-file").is_some() || cmd.value("key-env").is_some())
        {
            return None;
        }
        let requested = match cmd.value("env") {
            Some(s) => Some(resolve::overlay(s)?),
            None => None,
        };
        let service = cmd.value("service").map(settings::trim);
        let target = match cmd.value("target").map(settings::trim) {
            Some("compose") => "compose",
            Some("" | "host") | None => "host",
            _ => return None,
        };
        let mut scope = service.filter(|s| !s.is_empty()).unwrap_or("global");
        let key = if cmd.path == "env explain" {
            let raw = settings::trim(cmd.value("@key")?);
            let key = match raw.rsplit_once('.') {
                Some((s, k)) if service.is_none() => {
                    scope = settings::trim(s);
                    settings::trim(k)
                }
                Some(_) => return None,
                None => raw,
            };
            layers::variable(key).then_some(Some(key))?
        } else {
            None
        };
        layers::scope_name(scope).then_some(Self {
            scope,
            key,
            requested,
            target,
            source: keys::Request::parse(cmd)?,
            disclosure: plain::Disclosure::parse(cmd)?,
        })
    }
}

struct Report<'a> {
    materialized: IndexMap<String, zeroize::Zeroizing<String>>,
    project: &'a Selection,
    request: &'a Request<'a>,
    effective: Option<&'a str>,
    overlay_exists: bool,
    overlays: Vec<Overlay>,
    scopes: Vec<&'a str>,
    unknown: Vec<&'a str>,
    files: Vec<&'a Path>,
    probe: Option<keys::Probe>,
    vars: IndexMap<&'a str, Winner<'a>>,
}

#[derive(Serialize)]
struct External<'a> {
    provider: &'a str,
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    reference: Option<&'a str>,
}

impl<'a> Report<'a> {
    fn build(
        project: &'a Selection,
        request: &'a Request,
        layers: &'a Layers,
        overlay_exists: bool,
        default: &'a Path,
        signal: &AtomicUsize,
        json: bool,
    ) -> Option<Self> {
        if !project.authored && layers.files().is_empty() {
            return None;
        }
        let mut files = vec![default];
        files.extend(
            layers
                .files()
                .iter()
                .map(PathBuf::as_path)
                .filter(|p| *p != default),
        );
        if files.iter().any(|p| p.to_str().is_none()) {
            return None;
        }
        let scope = request.scope;
        let names = layers
            .scopes()
            .map(String::as_str)
            .chain(["global"])
            .collect::<BTreeSet<_>>();
        let declared = names.contains(scope) || project.services.contains(scope);
        let (overlays, host) = if request.key.is_some() {
            (
                Vec::new(),
                request.target == "host" && !project.services.contains("host"),
            )
        } else {
            if !declared {
                return None;
            }

            (
                if json {
                    project.overlays(signal)?
                } else {
                    Vec::new()
                },
                false,
            )
        };
        let mut materialized = IndexMap::new();
        if request.key.is_none()
            && json
            && let Some(document) = inputs::document(&project.project.dir.join(".env"))?
        {
            materialized = crate::legacy_env::parse(&zeroize::Zeroizing::new(document))?;
            if materialized.keys().any(|key| !layers::variable(key)) {
                return None;
            }
            materialized.sort_keys();
            if !matches!(request.disclosure, plain::Disclosure::Terminal) {
                for value in materialized.values_mut() {
                    zeroize::Zeroize::zeroize(value);
                }
            }
        }
        let vars = if declared {
            layers.winning(scope, host)?
        } else {
            IndexMap::new()
        };
        let mut scopes: Vec<_> = names.into_iter().collect();
        scopes.sort_by(|a, b| crate::output::locale_cmp(a, b));
        let unknown = scopes
            .iter()
            .copied()
            .filter(|s| !matches!(*s, "global" | "host") && !project.services.contains(*s))
            .collect();
        let effective = request
            .requested
            .as_ref()
            .unwrap_or(&project.overlay)
            .as_deref();
        let probe = if request.key.is_some() {
            None
        } else {
            Some(request.source.probe(&project.project.root, signal)?)
        };
        layers.recheck(signal)?;
        project.unchanged()?;
        Some(Self {
            project,
            request,
            effective,
            overlay_exists,
            overlays,
            materialized,
            scopes,
            unknown,
            files,
            probe,
            vars,
        })
    }

    fn explain(&self, key: &str, json: bool) -> io::Result<()> {
        #[derive(Serialize)]
        struct Explanation<'a> {
            key: &'a str,
            available: bool,
            secret: bool,
            kind: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            external: Option<External<'a>>,
            format: &'a str,
            environment: Option<&'a str>,
            requested_scope: &'a str,
            effective_scope: Option<&'a str>,
            target: &'a str,
            delivered_to: &'a [&'a str],
            source: Option<String>,
            precedence: &'a [&'a Path],
        }
        let winner = self.vars.get(key);
        let doc = Explanation {
            key,
            available: winner.is_some(),
            secret: winner.is_some_and(|w| w.secret),
            kind: winner.map(|w| {
                if w.reference.is_some() {
                    "external"
                } else if w.secret {
                    "encrypted"
                } else {
                    "plain"
                }
            }),
            external: winner.and_then(|w| w.reference).map(|r| External {
                provider: super::reference::provider(r).unwrap_or_default(),
                reference: Some(r),
            }),
            format: "project_env_config_v1",
            environment: self.effective,
            requested_scope: self.request.scope,
            effective_scope: winner.map(|w| w.scope),
            target: self.request.target,
            delivered_to: match (winner, self.request.target) {
                (None, _) => &[],
                (Some(_), "host") => &["host", "lifecycle"],
                _ => &["compose"],
            },
            source: winner.map(|w| format!("{}:{}", w.scope, w.path.display())),
            precedence: &self.files,
        };
        if json {
            return output::json(doc);
        }
        let delivery = if doc.delivered_to.is_empty() {
            "none".into()
        } else {
            doc.delivered_to.join(",")
        };
        let files = self.paths(" -> ");
        let reference = winner
            .and_then(|w| w.reference)
            .map(|r| format!("\nreference\t{r}"))
            .unwrap_or_default();
        output::text(&format!(
            "key\t{key}\navailable\t{}\nsecret\t{}\nkind\t{}{reference}\nenvironment\t{}\nrequested_scope\t{}\neffective_scope\t{}\ntarget\t{}\ndelivered_to\t{delivery}\nsource\t{}\nprecedence\t{files}",
            if doc.available { "yes" } else { "no" },
            if doc.secret { "yes" } else { "no" },
            doc.kind.unwrap_or("none"),
            doc.environment.unwrap_or("base"),
            doc.requested_scope,
            doc.effective_scope.unwrap_or("none"),
            doc.target,
            doc.source.as_deref().unwrap_or("none")
        ))
    }

    fn paths(&self, sep: &str) -> String {
        self.files
            .iter()
            .map(|p| p.to_string_lossy())
            .collect::<Vec<_>>()
            .join(sep)
    }

    fn print(&self, machine: bool, values: &plain::Values) -> io::Result<()> {
        if let Some(key) = self.request.key {
            super::perms::warn(&self.project.home, &self.project.project.dir);
            return self.explain(key, machine);
        }
        if machine {
            return self.list_json(values);
        }
        let unknown = if self.unknown.is_empty() {
            "none".into()
        } else {
            self.unknown.join(", ")
        };
        let probe = self.probe.as_ref().ok_or(io::ErrorKind::InvalidData)?;
        let mut body = zeroize::Zeroizing::new(format!(
            "\nEnv config\nenv_selection   {}\nselected_scope  {}\nfiles           {}\nproject_key     {}\nkey_source      {}\nunknown_scopes  {unknown}\n\nResolved env vars\n",
            self.effective.unwrap_or("default (base only)"),
            self.request.scope,
            self.paths(", "),
            probe.state,
            probe.source.describe()
        ));
        for (key, var) in &self.vars {
            body.push_str(&format!(
                "{key}\t{}\tset\t{}",
                var.scope,
                var.path.display()
            ));
            if matches!(self.request.disclosure, plain::Disclosure::Terminal) {
                body.push('\t');
                if let Some(reference) = var.reference {
                    body.push_str(&format!(
                        "<external:{}>",
                        super::reference::provider(reference).unwrap_or_default()
                    ));
                } else {
                    body.push_str(values.get(*key).ok_or(io::ErrorKind::InvalidData)?);
                }
            }
            body.push('\n');
        }
        output::text(&body)
    }
}

pub fn inspect(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    if cmd.path == "env get"
        && (keys::Request::parse(cmd).is_none()
            || cmd.value("@key").is_some_and(|key| !layers::variable(key)))
    {
        return Some(plain::refused());
    }
    let mut request = Request::parse(cmd)?;
    let machine = cmd.flag("json");

    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    let prepared = Selection::resolve(cmd, signal);
    if let Some(exit) = bundle::interrupted(signal) {
        return Some(Ok(exit));
    }
    let selected = match prepared? {
        Ok(p) => p,
        Err(_) if cmd.path == "env get" => return Some(plain::refused()),
        Err(failure) => return Some(failure.report(machine)),
    };
    // Keep the same discovery scope for the report, initial unlock and
    // final single-value read. An explicit override always wins.
    if matches!(request.source, keys::Request::Discover) {
        request.source = keys::Request::for_read(&selected.project.root);
    }
    let reveal = matches!(request.disclosure, plain::Disclosure::Terminal);
    if reveal && !crate::prompt::available(cmd)? {
        return Some(output::usage(
            machine,
            &cmd.path,
            "Revealing env values requires --show-values in an interactive terminal. Use hack env get KEY for an explicit single-value read.",
        ));
    }
    if cmd.flag("plaintext-values") && !machine {
        return Some(output::usage(
            false,
            &cmd.path,
            "--plaintext-values requires --json. It never includes secret values; use hack env get KEY for one explicit value.",
        ));
    }
    let effective = request
        .requested
        .as_ref()
        .unwrap_or(&selected.overlay)
        .as_deref();
    let default = selected.project.dir.join("hack.env.default.yaml");
    let inspect = if selected.authored {
        Layers::inspect_checked
    } else {
        Layers::inspect_compose_checked
    };
    let loaded = inspect(
        &selected.project.root,
        selected.primary.as_deref(),
        effective,
        signal,
    );
    if let Some(exit) = bundle::interrupted(signal) {
        return Some(Ok(exit));
    }
    let (mut layers, exists) = match loaded {
        Ok(layers) => layers,
        Err(error) => {
            let message = error.message()?;
            return Some(if cmd.path == "env get" {
                plain::refused()
            } else {
                output::closed(machine, &message)
            });
        }
    };
    if !selected.authored
        && layers.files().is_empty()
        && !matches!(request.disclosure, plain::Disclosure::One(_))
        && !super::mutate::modern(&selected)?
    {
        let result = super::migration::ContractReport::read(&selected, effective, signal)?;
        if let Some(exit) = bundle::interrupted(signal) {
            return Some(Ok(exit));
        }
        let report = match result {
            Ok(report) => report,
            Err(message) => return Some(output::closed(machine, message)),
        };
        if layers.recheck(signal).is_none()
            || selected.unchanged().is_none()
            || super::mutate::modern(&selected) != Some(false)
        {
            return Some(output::closed(
                machine,
                "The selected environment changed during inspection. Run the command again.",
            ));
        }
        if reveal && !crate::prompt::available(cmd).unwrap_or(false) {
            return Some(plain::refused());
        }
        return Some(legacy::render(
            &selected,
            &request,
            &report,
            effective,
            cmd.value("service").is_some(),
            machine,
        ));
    }

    if cmd.path == "env list"
        && request.scope != "global"
        && !selected.services.contains(request.scope)
        && !layers.scopes().any(|s| s == request.scope)
    {
        let scopes = selected
            .services
            .iter()
            .chain(layers.scopes())
            .cloned()
            .collect();
        return Some(output::closed(
            machine,
            &super::materialize::unknown(&scopes),
        ));
    }

    if reveal || request.key.is_some() {
        layers.unlock_with(
            &selected.project.root,
            selected
                .services
                .iter()
                .map(String::as_str)
                .chain(std::iter::once(request.scope)),
            !selected.services.contains("host"),
            signal,
            &request.source,
        )?;
    }
    if let plain::Disclosure::One(key) = request.disclosure {
        if !selected.authored && layers.files().is_empty() && !super::mutate::modern(&selected)? {
            let legacy = super::migration::Legacy::read(&selected, effective, signal, Some(key))?;
            layers.recheck(signal)?;
            selected.unchanged()?;
            legacy.check()?;
            if let Some(exit) = bundle::interrupted(signal) {
                return Some(Ok(exit));
            }
            return Some(plain::single(legacy.one(request.scope)));
        }
        return plain::get(
            key,
            request.scope,
            &selected,
            &layers,
            exe,
            signal,
            &request.source,
        );
    }
    let report = Report::build(
        &selected, &request, &layers, exists, &default, signal, machine,
    );
    if let Some(exit) = bundle::interrupted(signal) {
        return Some(Ok(exit));
    }
    let report = report?;
    if selected.authored
        && let Some(failure) = bundle::check(exe, machine, signal)
    {
        return Some(failure);
    }
    let values = match request.disclosure {
        plain::Disclosure::Terminal => plain::reveal(&layers, &report.vars)?,
        plain::Disclosure::List => plain::read(&layers, &report.vars)?,
        _ => plain::Values::default(),
    };
    if let Some(exit) = bundle::interrupted(signal) {
        return Some(Ok(exit));
    }
    if !values.is_empty() {
        layers.recheck(signal)?;
        selected.unchanged()?;
    }
    if reveal && !crate::prompt::available(cmd).unwrap_or(false) {
        return Some(plain::refused());
    }
    Some(report.print(machine, &values).map(|()| ExitCode::SUCCESS))
}
