//! Reuse the overrides a running Compose container was created with.
//! Selection is read-only. If a generated file needs regeneration the
//! lifecycle owner must take the command before a Docker process starts.
use super::super::managed::matches_services;
use super::Selection;
use crate::inputs;
use sha2::{Digest, Sha256};
use std::{borrow::Cow, collections::HashSet, path::PathBuf};

#[derive(Default, PartialEq)]
pub(super) struct Files {
    pub extra: Vec<PathBuf>,
    // Even a stale env document matters: its references must be blanked.
    pub references: Option<String>,
    digests: Vec<[u8; 32]>,
}

/// The generated internal file shares one host map between services.
/// For the service-name check only, elide this exact back-reference so
/// a large map is never expanded per service. Docker receives the original
/// path and the revalidation digest still covers every byte.
fn internal_services(text: &str) -> Option<Cow<'_, str>> {
    if !text.contains(['&', '*']) {
        return Some(Cow::Borrowed(text));
    }
    let mut anchor = false;
    let mut shared = false;
    let mut mapping = false;
    let mut result = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        match line {
            "      &extra_hosts\n" if mapping && !anchor => anchor = true,
            "      *extra_hosts\n" if mapping && anchor => {
                shared = true;
                result.push_str("      {}\n");
            }
            _ if line.contains(['&', '*']) => return None,
            _ => result.push_str(line),
        }
        mapping = line == "    extra_hosts:\n";
    }
    shared.then_some(Cow::Owned(result))
}

impl Files {
    pub fn read(selection: &Selection, modern: bool, has_values: bool) -> Option<Self> {
        let dir = &selection.project.dir;
        let services: HashSet<_> = selection
            .compose
            .services
            .iter()
            .map(String::as_str)
            .collect();
        let mut files = Self::default();
        let branch = selection.instance.branch.as_deref();
        let overrides = dir.join(".branch");
        let branch_file = branch.map(|slug| overrides.join(format!("compose.{slug}.override.yml")));
        let runtime = match branch {
            Some(slug) => overrides.join(format!("compose.{slug}.runtime.override.yml")),
            None => dir.join(".internal/compose.runtime.override.yml"),
        };
        let store = super::super::foreground::internal_store(dir, branch)?;
        let internal = if inputs::absent(&store) {
            dir.join(".internal/compose.override.yml")
        } else {
            store
        };
        for path in branch_file.into_iter().chain([internal.clone(), runtime]) {
            if inputs::absent(&path) {
                continue;
            }
            let text = inputs::document(&path)??;
            let check = if path == internal {
                internal_services(&text)?
            } else {
                Cow::Borrowed(text.as_str())
            };
            if !matches_services(&check, &services)? {
                return None;
            }
            files.digests.push(Sha256::digest(text.as_bytes()).into());
            files.extra.push(path);
        }
        let env = dir.join(".internal/compose.env.override.yml");
        if modern && !inputs::absent(&env) {
            let text = inputs::document(&env)??;
            if has_values && matches_services(&text, &services)? {
                files.extra.push(env);
            }
            files.references = Some(text);
        }
        Some(files)
    }
}
