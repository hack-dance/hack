//! Gather inventory without executing scripts, opening lockfiles or looking
//! inside any of the discovered env files or toolchain pins. Scan the tree
//! once for all four groups. Keep the same pattern priority and result caps.
use super::CONTENT;
use crate::{
    config::init::discovery::packages::{self, Package},
    inputs,
};
use globset::{GlobBuilder, GlobSetBuilder};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    path::Path,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Rules {
    managers: Vec<(String, String)>,
    manifests: Vec<(String, String)>,
    extensions: Vec<(String, String)>,
    pins: Vec<String>,
    pin_keys: Vec<String>,
    env_files: Vec<String>,
    ignore: Vec<String>,
    docker: Vec<String>,
    db: Vec<String>,
    compose: Vec<String>,
    runtime: Vec<String>,
    limit: usize,
    runtime_limit: usize,
}

impl Rules {
    fn ignored(&self, path: &Path) -> bool {
        path.iter()
            .any(|part| self.ignore.iter().any(|s| part == s.trim_end_matches('/')))
    }

    fn scan(&self, root: &Path) -> Option<[Vec<String>; 4]> {
        let mut patterns = GlobSetBuilder::new();
        let mut groups = vec![];
        for (group, globs) in [&self.docker, &self.db, &self.compose, &self.runtime]
            .into_iter()
            .enumerate()
        {
            for pattern in globs {
                patterns.add(
                    GlobBuilder::new(pattern)
                        .literal_separator(true)
                        .build()
                        .ok()?,
                );
                groups.push(group);
            }
        }
        let set = patterns.build().ok()?;
        // Glob scans emit a directory's files before popping its children
        // off a stack. Preserve that order at the cap, independent of the
        // lexical sort used to display the selected paths.
        let mut hits: [BTreeSet<(usize, usize, String)>; 4] = Default::default();
        let mut dirs = vec![root.to_owned()];
        let mut ordinal = 0;
        while let Some(dir) = dirs.pop() {
            for item in std::fs::read_dir(dir).ok()? {
                let file = item.ok()?;
                if file.file_name().as_encoded_bytes().starts_with(b".") {
                    continue;
                }
                let kind = file.file_type().ok()?;
                if kind.is_dir() && !self.ignored(Path::new(&file.file_name())) {
                    dirs.push(file.path());
                }
                if !kind.is_file() {
                    continue;
                }
                let path = file.path();
                let relative = path.strip_prefix(root).ok()?;
                let mut matched = [false; 4];
                for index in set.matches(relative) {
                    let group = groups[index];
                    if std::mem::replace(&mut matched[group], true) {
                        continue;
                    }
                    let entries = &mut hits[group];
                    let limit = if group == 3 {
                        self.runtime_limit
                    } else {
                        self.limit
                    };
                    ordinal += 1;
                    entries.insert((index, ordinal, relative.to_str()?.to_owned()));
                    if entries.len() > limit {
                        entries.pop_last();
                    }
                }
            }
        }
        Some(hits.map(|entries| {
            let mut paths = entries
                .into_iter()
                .map(|(_, _, name)| name)
                .collect::<Vec<_>>();
            paths.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            paths
        }))
    }

    fn runtimes<'a>(&'a self, paths: &'a [String]) -> Option<BTreeMap<&'a str, Vec<&'a str>>> {
        let mut by_name = BTreeMap::new();
        for path in paths {
            let name = path.rsplit('/').next()?;
            let (_, runtime) = self
                .manifests
                .iter()
                .find(|(file, _)| name == file)
                .or_else(|| self.extensions.iter().find(|(ext, _)| name.ends_with(ext)))?;
            by_name
                .entry(runtime.as_str())
                .or_insert_with(Vec::new)
                .push(path.as_str());
        }
        Some(by_name)
    }
}

#[derive(Default)]
struct Locks {
    root: Vec<String>,
    nested: Vec<String>,
    conflicts: Vec<String>,
}
fn locks(root: &Path, packages: &[Package], rules: &Rules) -> Locks {
    let mut seen = BTreeSet::new();
    let mut result = Locks::default();
    let dirs = packages
        .iter()
        .map(|p| &p.dir)
        .filter(|dir| !rules.ignored(dir))
        .collect::<BTreeSet<_>>();
    for dir in dirs {
        for (file, manager) in &rules.managers {
            if !root.join(dir).join(file).exists() {
                continue;
            }
            seen.insert(manager.clone());
            if dir == Path::new(".") {
                result.root.push(file.clone());
            } else {
                result.nested.push(dir.join(file).display().to_string());
            }
        }
    }
    if seen.len() > 1 {
        result.conflicts = seen.into_iter().collect();
    }
    result
}

fn compose_file(root: &Path, path: String) -> Option<String> {
    let Some(text) = inputs::document(&root.join(&path))? else {
        return Some(path);
    };
    let value = serde_yaml_ng::from_str::<Value>(&text).ok();
    let Some(services) = value
        .as_ref()
        .and_then(|v| v["services"].as_object())
        .filter(|s| !s.is_empty())
    else {
        return Some(path);
    };
    let mut names = services.keys().map(String::as_str).collect::<Vec<_>>();
    names.sort();
    Some(format!("{path} (services: {})", names.join(", ")))
}

fn setup(script: &str, command: &str) -> bool {
    let name = script.to_ascii_lowercase();
    let cmd = command.to_ascii_lowercase();
    name == "db"
        || name.starts_with("db:")
        || name.starts_with("db-")
        || ["migrate", "migration", "seed"]
            .iter()
            .any(|s| name.contains(s))
        || ["prisma", "drizzle", "typeorm", "knex", "flyway"]
            .iter()
            .any(|s| name.contains(s) || cmd.contains(s))
        || cmd.contains("alembic")
}

fn script(pkg: &Package, key: &str, command: &str) -> String {
    let dir = if pkg.dir == Path::new(".") {
        "root".into()
    } else {
        pkg.dir.display().to_string()
    };
    let label = pkg
        .name
        .as_ref()
        .filter(|n| !n.is_empty())
        .map(|s| format!(" ({s})"))
        .unwrap_or_default();
    format!("- {dir}{label}: {key} -> {command}")
}
fn field(out: &mut String, label: &str, values: &[String]) {
    let content = if values.is_empty() {
        "none detected".to_owned()
    } else {
        values.join(", ")
    };
    writeln!(out, "- {label}: {content}").unwrap();
}

pub(super) fn render(root: &Path, project: Option<&str>) -> Option<String> {
    let rules = &CONTENT.inventory;
    let (pkgs, patterns) = packages::workspace(root)?;
    let candidates = packages::candidates(&pkgs)?;
    let mut signals = vec![];
    for name in ["turbo.json", "lerna.json"] {
        if root.join(name).exists() {
            signals.push(name.to_owned());
        }
    }
    if !patterns.is_empty() {
        signals.push("workspaces".to_owned());
    }
    let kind = if pkgs.len() > 1 && !patterns.is_empty() {
        "monorepo"
    } else {
        "single"
    };
    let config = project
        .map(|p| format!("{p} (compose: {p}/docker-compose.yml)"))
        .unwrap_or_else(|| "not found".into());
    let mut out = format!(
        "Repo context:\n- Root: {}\n- Hack config: {config}\n- Packages: {} ({kind})\n",
        root.display(),
        pkgs.len()
    );
    if !patterns.is_empty() {
        field(&mut out, "Workspaces", &patterns);
    }
    if !signals.is_empty() {
        field(&mut out, "Signals", &signals);
    }
    let locks = locks(root, &pkgs, rules);
    let [docker, db, mut compose, runtimes] = rules.scan(root)?;
    let ecosystems = rules.runtimes(&runtimes)?;
    let present = |files: &[String]| {
        files
            .iter()
            .filter(|p| root.join(p).exists())
            .cloned()
            .collect::<Vec<_>>()
    };
    let mut pins = present(&rules.pins);
    let package = inputs::document(&root.join("package.json"))?;
    if let Some(json) = package
        .as_ref()
        .and_then(|p| serde_json::from_str::<Value>(p).ok())
    {
        pins.extend(
            rules
                .pin_keys
                .iter()
                .filter(|k| json.get(*k).is_some())
                .map(|k| format!("package.json#{k}")),
        );
    }
    if let Some(dir) = project {
        compose.insert(0, format!("{dir}/docker-compose.yml"));
    }
    let compose = compose
        .into_iter()
        .map(|path| compose_file(root, path))
        .collect::<Option<Vec<_>>>()?;
    out.push_str("\nDetected files:\n");
    field(&mut out, "Package managers", &locks.root);
    field(&mut out, "Nested lockfiles", &locks.nested);
    field(&mut out, "Package manager conflicts", &locks.conflicts);
    field(
        &mut out,
        "Non-JS runtimes",
        &ecosystems
            .iter()
            .map(|(name, paths)| format!("{name} ({})", paths.join(", ")))
            .collect::<Vec<_>>(),
    );
    field(&mut out, "Runtime pins", &pins);
    field(&mut out, "Env files", &present(&rules.env_files));
    field(&mut out, "Compose files", &compose);
    field(&mut out, "Dockerfiles", &docker);
    field(&mut out, "DB signals", &db);
    out.push_str("\nDev scripts (service candidates):\n");
    if candidates.is_empty() {
        out.push_str("- none detected\n");
    }
    for candidate in &candidates {
        writeln!(
            out,
            "{}",
            script(candidate.pkg, candidate.script, candidate.command)
        )
        .unwrap();
    }
    out.push_str("\nSetup scripts (migrations/seeds/etc):\n");
    let mut any = false;
    for pkg in &pkgs {
        for (key, value) in &pkg.scripts {
            if let Some(cmd) = value.as_str()
                && setup(key, cmd)
            {
                writeln!(out, "{}", script(pkg, key, cmd)).unwrap();
                any = true;
            }
        }
    }
    if !any {
        out.push_str("- none detected\n");
    }
    let mut capped = vec![];
    if docker.len() >= rules.limit {
        capped.push("Dockerfiles");
    }
    if db.len() >= rules.limit {
        capped.push("DB signals");
    }
    if runtimes.len() >= rules.runtime_limit {
        capped.push("non-JS manifests");
    }

    out.push_str(
        "\nDiscovery limitations (check these gaps yourself and report the ones that remain):\n",
    );
    out.push_str("- Inventory reads file names and manifest keys only; env files, secrets, lockfile contents, and pin values were not read.\n");
    out.push_str("- Lockfiles were checked at the repo root and in discovered workspace package directories; non-JS manifests at the root and up to two directory levels below it.\n");
    if package.is_none() {
        out.push_str("- No root package.json: JavaScript workspace, script, and service discovery found nothing at the root.\n");
    }
    if !locks.conflicts.is_empty() {
        writeln!(out,"- Lockfiles from more than one package manager ({}): confirm which one CI uses; do not delete or regenerate another manager's lockfile to resolve it.",locks.conflicts.join(", ")).unwrap();
    }
    if !locks.nested.is_empty() {
        out.push_str("- Nested lockfiles mean those packages may install separately from the workspace root; confirm how each one installs before sharing a dependency volume.\n");
    }
    if !ecosystems.is_empty() {
        writeln!(out,"- Service candidates and setup scripts come from package.json scripts only; entrypoints, ports, and setup steps for {} were not inferred.",ecosystems.keys().copied().collect::<Vec<_>>().join(", ")).unwrap();
    }
    if !capped.is_empty() {
        writeln!(
            out,
            "- Scan results were capped for {}; more matches may exist.",
            capped.join(", ")
        )
        .unwrap();
    }
    out.push_str(
        "\nResolve these questions from the repo first; ask only for unresolved blockers:\n",
    );
    out.push_str("- Which service should be exposed on DEV_HOST?\n- Are there extra services (db/cache/queue) that must be included?\n- Which env vars/secrets are required for dev?\n- Any one-time setup steps before running the app?");
    if candidates.is_empty() {
        out.push_str("\n- Which command starts the main app locally?");
    }
    if !locks.conflicts.is_empty() {
        out.push_str("\n- Which package manager and lockfile does CI install with?");
    }
    if !ecosystems.is_empty() {
        out.push_str(
            "\n- Which commands build and start the non-JS services, and which ports do they use?",
        );
    }
    Some(out)
}
