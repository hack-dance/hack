//! The registry supplies display history. Only Git membership allows
//! a checkout to supply services, route settings or automatic copies.
use super::{
    BranchSelection, Checkout, Copy, Hosts, copies, input, legacy, ordinary, ordinary_inputs,
};
use crate::{inputs::absent, project::Project, projects::copies::select, worktree};
use indexmap::IndexMap;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    rc::Rc,
    sync::atomic::{AtomicUsize, Ordering},
};

#[derive(PartialEq)]
pub(in crate::projects) struct Peer {
    pub root: PathBuf,
    pub location: Value,
    pub services: Vec<String>,
    pub defs: IndexMap<String, crate::projects::live::state::Definition>,
    pub sites: Hosts,
    pub url: Option<String>,
    pub dev_host: Option<String>,
    pub branch_base: Option<String>,
    pub registration: Option<String>,
    pub mappings: Vec<String>,
}

fn base(name: String, own: Option<&Checkout>) -> Copy {
    Copy {
        branch: None,
        name,
        reported: None,
        recorded: false,
        compose: own.and_then(|c| c.compose.clone()),
        url: own.and_then(|c| c.url.clone()),
        peer: None,
    }
}

fn automatic_enabled(config: &Value) -> Option<bool> {
    match config
        .get("worktree")
        .and_then(|w| w.get("auto_branch").or_else(|| w.get("autoBranch")))
    {
        Some(value) => value.as_bool(),
        None => Some(true),
    }
}

// A linked worktree can itself be the only registered checkout. Treating it
// as Git's primary would either decline the entire inventory or send a
// supposedly unqualified main command to the automatic branch. Never
// discover siblings or borrow the primary's runtime in this case.
pub(super) fn standalone(
    root: &Path,
    config: &Value,
    signal: &AtomicUsize,
) -> Option<BranchSelection> {
    if root.canonicalize().ok()? != root || worktree::enclosing(root)? != Some(root) {
        return None;
    }
    let link = worktree::linked(root, signal)??;
    if !automatic_enabled(config)? {
        return link
            .unchanged(root, signal)
            .then_some(BranchSelection::Main);
    }
    if let Some(slug) = link.branch(root, signal) {
        return Some(BranchSelection::Automatic(slug));
    }
    // A detached HEAD or a slug collision does not invalidate the other
    // registrations. Still require the original membership and identity.
    link.unchanged(root, signal)
        .then_some(BranchSelection::Unresolved)
}

fn read(
    root: &Path,
    branch: Option<&str>,
    trees: &[select::Tree],
    remaining: &mut usize,
) -> Option<(Checkout, Vec<String>)> {
    let dir = root.join(".hack");
    let mut item = Checkout {
        compose: Some("hack".into()),
        ..Default::default()
    };
    let name = branch.unwrap_or(root.file_name()?.to_str()?).to_owned();
    if absent(&dir) {
        item.copies.push(base(name, None));
        return Some((item, Vec::new()));
    }
    if !absent(&root.join(".dev"))
        || !absent(&dir.join("hack.project.json"))
        || !absent(&dir.join(".internal/native-authored-runs"))
    {
        return None;
    }
    let project = Project::exact(root, &dir)?;
    ordinary_inputs(root, &dir, true)?;
    let config = match input(&dir.join("hack.config.json"), remaining)? {
        Some(text) => hack_config_compiler::read_document(text.as_bytes()).ok()?,
        None => json!({}),
    };
    if !config.is_object() || config.get("schema_version").is_some() || !ordinary(&config, false) {
        return None;
    }
    let auto = automatic_enabled(&config)?;
    let usage = legacy(&project, &config, &mut item, remaining)?;
    item.services.as_ref()?;
    let automatic = match branch {
        Some(current) if auto && current.is_ascii() => {
            Some((select::automatic(current, trees)?, name.clone()))
        }
        Some(_) if auto => return None,
        _ => None,
    };
    let base_copy = automatic.is_none();
    item.copies = copies(&item, usage, automatic)?;
    if base_copy {
        item.copies.push(base(name, (!auto).then_some(&item)));
    }
    // Read display names inside the same Git and project checks as
    // the Compose definition. A stale registration never opens a store.
    let mappings = crate::projects::live::recorded::branches(&dir, false, remaining)?;
    project.unchanged().then_some((item, mappings))
}

pub(super) fn append(
    primary: &Path,
    checkout: &mut Checkout,
    remaining: &mut usize,
    signal: &AtomicUsize,
) -> Option<()> {
    if !primary.join(".git").symlink_metadata().ok()?.is_dir()
        || primary.canonicalize().ok()? != primary
    {
        return None;
    }
    let trees = select::trees(primary, signal);
    if trees.first()?.path != primary {
        return None;
    }
    // Registered checkouts keep their order. A verified extra checkout is
    // visible for this observation only, never inserted in the registry.
    let mut paths = IndexMap::new();
    for entry in &checkout.worktrees {
        let root = Path::new(&entry.path);
        if root == primary
            || paths
                .insert(
                    root,
                    (entry.branch.as_deref(), entry.branch.as_deref(), false),
                )
                .is_some()
        {
            return None;
        }
    }
    for tree in trees.iter().skip(1) {
        if !tree
            .path
            .join(".git")
            .symlink_metadata()
            .is_ok_and(|m| m.is_file())
        {
            continue;
        }
        let prior = paths.entry(tree.path.as_path()).or_insert((
            tree.branch.as_deref(),
            tree.branch.as_deref(),
            false,
        ));
        if prior.2 || tree.path == primary {
            return None;
        }
        prior.0 = tree.branch.as_deref();
        prior.2 = true;
    }
    for (root, (branch, registered, verified)) in paths {
        if signal.load(Ordering::Relaxed) != 0 {
            return None;
        }
        let (mut current, mappings) = if verified {
            let link = worktree::linked(root, signal)??;
            if link.primary != primary {
                return None;
            }
            let result = read(root, branch, &trees, remaining)?;
            link.unchanged(root, signal).then_some(result)?
        } else {
            // A missing or replaced worktree contributes only a remembered name.
            let name = branch.unwrap_or(root.file_name()?.to_str()?).to_owned();
            (
                Checkout {
                    copies: vec![base(name, None)],
                    ..Default::default()
                },
                Vec::new(),
            )
        };
        let location = json!({"root":root,"project_dir":root.join(".hack"),"kind":"worktree"});
        let peer = Rc::new(Peer {
            root: root.to_owned(),
            location,
            services: current.services.take().unwrap_or_default(),
            defs: current.defs,
            sites: current.sites,
            url: current.url,
            dev_host: current.dev_host,
            branch_base: current.branch_base,
            registration: registered.map(str::to_owned),
            mappings,
        });
        for mut copy in current.copies {
            *remaining = remaining.checked_sub(copy.name.len() + root.as_os_str().len())?;
            copy.peer = Some(Rc::clone(&peer));
            checkout.copies.push(copy);
        }
    }
    (select::trees(primary, signal) == trees).then_some(())
}
