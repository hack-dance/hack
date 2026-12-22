//! Reuse the runtime's literal-rule grammar and explain why a negated
//! child cannot re-enable an entire ignored parent.
use super::*;
use hack_runtime_core::provider::hot_reload::{MAX_SKIP_RULES, SkipSetting};
use std::collections::BTreeSet;

const NAME: &str = ".hack/hot-reload-ignore";
const LIMIT: usize = 64 * 1024;
const DEFAULT: &[&str] = &[
    ".git",
    "node_modules",
    ".next",
    ".turbo",
    ".vite",
    ".nuxt",
    ".svelte-kit",
    ".parcel-cache",
    ".cache",
    ".bun",
    ".DS_Store",
];

struct Rule<'a> {
    line: usize,
    raw: &'a str,
    name: &'a str,
    prefix: bool,
    negated: bool,
}

impl<'a> Rule<'a> {
    fn parse(raw: &'a str, line: usize) -> Option<Self> {
        if raw.contains(',') {
            return None;
        }
        SkipSetting::parse(Some(raw)).ok()??;
        let path = raw.strip_prefix('!').unwrap_or(raw);
        let plain = path
            .strip_prefix('/')
            .or_else(|| path.strip_prefix("./"))
            .unwrap_or(path);
        let name = plain.strip_suffix('/').unwrap_or(plain);
        Some(Self {
            line,
            raw,
            name,
            prefix: plain != path || name.contains('/'),
            negated: path != raw,
        })
    }
    fn blocked(&self, all: &[Rule<'_>]) -> Option<&str> {
        if !self.negated {
            return None;
        }
        for (pos, _) in self.name.match_indices('/') {
            let parent = &self.name[..pos];
            let leaf = parent.rsplit('/').next()?;
            let ignored = all
                .iter()
                .rev()
                .find(|r| r.name == if r.prefix { parent } else { leaf })
                .map_or_else(|| DEFAULT.contains(&leaf), |r| !r.negated);
            if ignored {
                return Some(parent);
            }
        }
        None
    }
}

fn preview(lines: &[usize]) -> String {
    let mut out = lines
        .iter()
        .take(5)
        .map(usize::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    if lines.len() > 5 {
        out.push_str(", ...");
    }
    out
}

fn parse(text: &str) -> Vec<String> {
    let mut extra = 0;
    let mut invalid = vec![];
    let mut comments = vec![];
    let mut rules = vec![];
    for (i, line) in text.lines().enumerate() {
        let raw = settings::trim(line);
        if raw.is_empty() || raw.starts_with('#') {
            continue;
        }
        if raw
            .match_indices('#')
            .any(|(n, _)| raw[..n].ends_with(char::is_whitespace))
        {
            comments.push(i + 1);
        } else if let Some(rule) = Rule::parse(raw, i + 1) {
            if rules.len() < MAX_SKIP_RULES {
                rules.push(rule);
            } else {
                extra += 1;
            }
        } else {
            invalid.push(i + 1);
        }
    }
    let mut warnings = vec![];
    if !comments.is_empty() {
        warnings.push(format!("{NAME} skipped {} line(s) with inline # comments (line(s) {}; put # comments on their own line).",comments.len(),preview(&comments)));
    }
    if !invalid.is_empty() {
        warnings.push(format!("{NAME} skipped {} invalid rule(s) (line(s) {}; use literal folder names or share-relative paths with optional leading ! and no wildcards or ..).",invalid.len(),preview(&invalid)));
    }
    if extra > 0 {
        warnings.push(format!("{NAME} has more than {MAX_SKIP_RULES} rules; {extra} extra rule(s) after the first {MAX_SKIP_RULES} were ignored."));
    }
    for rule in &rules {
        if let Some(parent) = rule.blocked(&rules) {
            let slash = if parent.contains('/') || DEFAULT.contains(&parent) {
                ""
            } else {
                "/"
            };
            warnings.push(format!("{NAME} line {} (\"{}\") has no effect because parent directory \"{parent}\" is ignored; negate the parent first (for example \"!{slash}{parent}\").",rule.line,rule.raw));
        }
    }
    warnings
}

fn inspect_root(root: &Path) -> Vec<String> {
    let Ok(dir) = root.join(".hack").symlink_metadata() else {
        return vec![];
    };
    if dir.is_symlink() {
        return vec![format!("{NAME} was ignored because .hack is a symlink.")];
    }
    if !dir.is_dir() {
        return vec![];
    }
    let path = root.join(NAME);
    let unreadable = || vec![format!("{NAME} could not be read and was ignored.")];
    match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return vec![],
        Err(_) => return unreadable(),
        Ok(m) if !m.is_file() => {
            return vec![format!(
                "{NAME} was ignored because it is a symlink or not a regular file."
            )];
        }
        Ok(m) if m.len() > LIMIT as u64 => {
            return vec![format!(
                "{NAME} was ignored because it exceeds the 64 KiB size limit."
            )];
        }
        _ => {}
    }
    let Ok(bytes) = settings::read_regular(&path, LIMIT) else {
        return unreadable();
    };
    match std::str::from_utf8(&bytes) {
        Ok(text) => parse(text),
        Err(_) => vec![format!("{NAME} was ignored because it is not valid UTF-8.")],
    }
}

pub(super) fn inspect(pool: &Value, root: &Path) -> Vec<String> {
    let shares = std::iter::once(&pool["project_share"]).chain(
        pool["additional_project_shares"]
            .as_array()
            .into_iter()
            .flatten(),
    );
    let roots = shares
        .filter_map(|s| s["project"].as_str())
        .filter(|s| !s.chars().any(char::is_control))
        .map(Path::new)
        .filter(|path| path.is_absolute())
        .chain(std::iter::once(root));
    let mut seen = BTreeSet::new();
    let mut warnings = vec![];
    for dir in roots {
        if !seen.insert(dir) {
            continue;
        }
        for warning in inspect_root(dir) {
            warnings.push(if dir == root {
                warning
            } else {
                format!("[{}] {warning}", dir.display())
            });
        }
    }
    warnings
}
