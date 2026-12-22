//! Describe backing services without emitting connection values.
use super::{Discovery, inputs, packages::Package};
use indexmap::IndexMap;
use std::path::Path;
use zeroize::Zeroizing;

type Evidence = IndexMap<&'static str, Vec<String>>;
fn suggest(kind: &str) -> String {
    let (service, target) = match kind {
        "postgres" | "mysql" | "mongodb" => (format!("{kind} service + volume"), "instance"),
        "temporal" => ("temporal dev-server service".into(), "instance"),
        "kafka" => ("kafka (or redpanda) service".into(), "broker"),
        "rabbitmq" => ("rabbitmq service".into(), "broker"),
        _ => ("redis service".into(), "instance"),
    };
    format!("add a {service}, or point env at an existing {target}")
}

fn identify(dep: &str) -> Option<&'static str> {
    Some(match dep {
        "pg" | "postgres" => "postgres",
        "mysql2" => "mysql",
        "ioredis" | "redis" | "bullmq" => "redis",
        "kafkajs" => "kafka",
        "amqplib" => "rabbitmq",
        "mongodb" | "mongoose" => "mongodb",
        s if s.starts_with("@temporalio/") => "temporal",
        _ => return None,
    })
}

fn variable(key: &str) -> Option<&'static str> {
    if !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return None;
    }
    if key == "DATABASE_URL" || key.starts_with("POSTGRES_") {
        return Some("postgres");
    }
    if key == "REDIS" {
        return Some("redis");
    }
    [
        ("MYSQL_", "mysql"),
        ("REDIS_", "redis"),
        ("TEMPORAL_", "temporal"),
        ("MONGO", "mongodb"),
        ("KAFKA_", "kafka"),
        ("AMQP", "rabbitmq"),
        ("RABBIT", "rabbitmq"),
    ]
    .into_iter()
    .find_map(|(prefix, kind)| key.starts_with(prefix).then_some(kind))
}

fn prisma(directory: &Path) -> Option<&'static str> {
    let path = directory.join("prisma/schema.prisma");
    let data = Zeroizing::new(inputs::document(&path)??);
    let lower = data.to_ascii_lowercase();
    let source = lower.split("provider").skip(1).find_map(|s| {
        s.trim_start()
            .strip_prefix('=')?
            .trim_start()
            .strip_prefix('"')?
            .split_once('"')
            .map(|(v, _)| v)
            .filter(|s| s.bytes().all(|b| b.is_ascii_alphabetic()))
    })?;
    match source {
        "postgresql" | "postgres" => Some("postgres"),
        "mysql" => Some("mysql"),
        "mongodb" => Some("mongodb"),
        _ => None,
    }
}

fn inspect(root: &Path, pkg: &Package, observed: &mut Evidence) -> Option<()> {
    let dir = root.join(&pkg.dir);
    let rel = pkg.dir.to_str()?;
    let name = if rel == "." {
        root.file_name()?.to_str()?
    } else {
        pkg.dir.file_name()?.to_str()?
    };
    let mut add = |kind, note| {
        let notes = observed.entry(kind).or_default();
        if !notes.contains(&note) {
            notes.push(note)
        }
    };
    for dep in &pkg.dependencies {
        if let Some(kind) = identify(dep) {
            if dep.chars().any(char::is_control) {
                return None;
            }
            add(kind, format!("dependency \"{dep}\" in {rel}"));
        }
        if matches!(dep.as_str(), "prisma" | "@prisma/client")
            && let Some(kind) = prisma(&dir)
        {
            add(kind, format!("prisma schema provider in {rel}"));
        }
    }
    for file in [".env", ".env.example", ".env.local.example"] {
        let path = dir.join(file);
        if inputs::absent(&path) {
            continue;
        }
        let text = Zeroizing::new(inputs::document(&path)??);
        for line in text.lines() {
            if let Some((raw, _)) = line.split_once('=')
                && let Some(kind) = variable(raw.trim())
            {
                let key = raw.trim();
                add(kind, format!("{key} in {file} ({name})"));
            }
        }
    }
    Some(())
}

pub(super) fn collect(
    root: &Path,
    packages: &[Package],
    native: bool,
    report: &mut Discovery,
) -> Option<()> {
    let mut observed = Evidence::new();
    for package in packages {
        inspect(root, package, &mut observed)?;
    }
    let mut compose = Vec::new();
    for file in super::super::scan::COMPOSE {
        let path = root.join(file);
        if !inputs::absent(&path) {
            let path_text = path.to_str()?;
            report.warnings.push(format!("existing compose found at {path_text} — treat it as ground truth for backing services and images"));
            if compose.is_empty() {
                report.header.push(
                    "An existing compose file was found in this repo — treat it as ground".into(),
                );
                report.header.push(
                    "truth for backing-service images/config rather than re-deriving them:".into(),
                );
            }
            report.header.push(format!("- {path_text}"));
            compose.push(Zeroizing::new(inputs::document(&path)??.to_lowercase()));
        }
    }
    if observed.is_empty() {
        return Some(());
    }
    if !report.header.is_empty() {
        report.header.push(String::new());
    }
    report.header.push(
        "hack-init discovery: possible backing services were detected but not scaffolded.".into(),
    );
    report
        .header
        .push("Review and add services manually, or point env vars at existing instances.".into());
    for (kind, notes) in observed {
        let other = match kind {
            "mysql" => "mariadb",
            "kafka" => "redpanda",
            "mongodb" => "mongo",
            s => s,
        };
        let existing = compose
            .iter()
            .any(|value| value.contains(kind) || value.contains(other));
        let suffix = if existing {
            " (already containerized elsewhere)"
        } else {
            ""
        };
        let suggestion = suggest(kind);
        report
            .header
            .push(format!("- {kind}{suffix}: {suggestion}"));
        if native {
            report.warnings.push(format!(
                "backing service \"{kind}\" detected{suffix} — {suggestion} (evidence: {})",
                notes.join(", ")
            ))
        }
    }
    Some(())
}
