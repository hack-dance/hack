//! Warn once before Compose can send machine-local files to a builder.
//! Never inherit a terminal for the inspection, relay its output, or write
//! the resolved config to disk. The warning is advisory, as in the CLI's
//! original Compose backend. The caller checks freshness after this read.
mod ignore;
use super::target::Selection;
use crate::{inputs, output, private_files, process::Task, settings};
use ignore::Ignore;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicUsize,
    time::Duration,
};

fn hack_directory(context: &Path, base: &Path) -> Option<PathBuf> {
    let dir = if base.ends_with(".hack") && base.starts_with(context) {
        base.to_owned()
    } else if context.ends_with(".hack") {
        context.to_owned()
    } else {
        context.join(".hack")
    };
    dir.is_dir().then_some(dir)
}

pub(super) fn possible(selection: &Selection) -> bool {
    let base = &selection.project.dir;
    selection.yaml["services"]
        .as_mapping()
        .into_iter()
        .flat_map(|s| s.values())
        .filter_map(|s| s.get("build"))
        .any(|build| {
            let source = build
                .get("context")
                .unwrap_or(build)
                .as_str()
                .unwrap_or(".");
            source.contains('$')
                || settings::absolute(&base.join(source))
                    .and_then(|path| hack_directory(&path, base))
                    .is_some()
        })
}

fn private_names(policy: &private_files::Rules) -> Ignore {
    let mut names = policy.hack_dir_ignore.clone();
    names.extend(policy.generated_state_dirs.iter().cloned());
    names.push(policy.private_staging_dir.clone());
    Ignore::parse(&names.join("\n"))
}

#[derive(Deserialize)]
struct Service {
    build: Option<Value>,
}
#[derive(Deserialize)]
struct Config {
    services: indexmap::IndexMap<String, Service>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Finding<'a> {
    service: &'a str,
    ignore_file: PathBuf,
    lines: Vec<String>,
    has_exceptions: bool,
}

fn finding<'a>(
    service: &'a str,
    build: &Value,
    base: &Path,
    policy: &private_files::Rules,
    names: &Ignore,
) -> Option<Finding<'a>> {
    let raw = Path::new(build.get("context")?.as_str()?);
    if !raw.is_absolute() {
        return None;
    }
    let context = settings::absolute(raw)?;
    let hack = hack_directory(&context, base)?;
    let file = build
        .get("dockerfile")
        .and_then(Value::as_str)
        .unwrap_or("Dockerfile");
    let mut specific = settings::absolute(&context.join(file))?
        .as_os_str()
        .to_owned();
    specific.push(".dockerignore");
    let specific = PathBuf::from(specific);
    let ignore_file = if build.get("dockerfile_inline").is_none() && specific.is_file() {
        specific
    } else {
        context.join(".dockerignore")
    };
    let rules = Ignore::parse(&inputs::document(&ignore_file).flatten().unwrap_or_default());
    let mut paths: Vec<_> = fs::read_dir(&hack)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            names.excludes(&name).then(|| e.path())
        })
        .collect();
    let checkout = hack.parent()?;
    if checkout.starts_with(&context) {
        for key in [&policy.env_key, &policy.private_staging_dir] {
            let path = checkout.join(key);
            if path.exists() {
                paths.push(path)
            }
        }
    }
    let mut lines = Vec::new();
    let mut has_exceptions = false;
    for path in paths {
        let member = path.strip_prefix(&context).ok()?.to_str()?;
        let exception = rules.exception(member);
        has_exceptions |= exception;
        if member
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" /_.-".contains(&b))
            && (exception || !rules.excludes(member))
        {
            lines.push(format!("/{member}"));
        }
    }
    lines.sort_unstable();
    (!lines.is_empty()).then_some(Finding {
        service,
        ignore_file,
        lines,
        has_exceptions,
    })
}

// Program captures argv at preparation time. Append the scope there,
// before it constructs the execve child.
pub(super) fn arguments<'a>(requested: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec!["config", "--format=json", "--no-env-resolution"];
    args.extend_from_slice(requested);
    args
}
pub(super) fn warn(
    selection: &Selection,
    mut command: Command,
    requested: &[&str],
    no_deps: bool,
    machine: bool,
    signal: &AtomicUsize,
) {
    let Ok(read) = Task::capture_bounded(
        &mut command,
        &[],
        signal,
        Duration::from_secs(3),
        2 * 1024 * 1024,
        4096,
    ) else {
        return;
    };
    if !read.status.success() {
        return;
    }
    let Ok(config) = serde_json::from_slice::<Config>(&read.stdout) else {
        return;
    };
    let policy = private_files::load();
    let names = private_names(&policy);
    let findings: Vec<_> = config
        .services
        .iter()
        .filter(|(name, _)| !no_deps || requested.is_empty() || requested.contains(&name.as_str()))
        .filter(|(name, _)| selection.compose.services.contains(name))
        .filter_map(|(name, s)| {
            finding(
                name,
                s.build.as_ref()?,
                &selection.project.dir,
                &policy,
                &names,
            )
        })
        .collect();
    if findings.is_empty() {
        return;
    }
    let mut message="Compose can send Hack's machine-local files to the builder. Add these lines to the effective Docker ignore files.".to_owned();
    if findings.iter().any(|item| item.has_exceptions) {
        message.push_str(" A ! exception can re-include a private path. Remove or narrow it, or add the suggested lines after it.");
    }
    if machine {
        #[derive(Serialize)]
        struct Warning<'a> {
            level: &'static str,
            code: &'static str,
            message: String,
            findings: Vec<Finding<'a>>,
        }
        if let Ok(warning) = serde_json::to_string(&Warning {
            level: "warning",
            code: "compose_build_private_files",
            message,
            findings,
        }) {
            output::diagnostic(&warning);
        }
    } else {
        output::diagnostic(&format!("WARNING: {message}"));
        for item in findings {
            output::diagnostic(&format!(
                "{}\n{}\n{}",
                Value::from(item.service),
                Value::from(item.ignore_file.to_string_lossy().as_ref()),
                item.lines.join("\n")
            ));
        }
    }
}
