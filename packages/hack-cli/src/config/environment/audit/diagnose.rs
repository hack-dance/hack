//! Inventory selection follows the same default, overlay, Git and primary
//! checkout rules as execution. Only counts and variable names can leave
//! the layer reader.
use super::super::{collect_names, compose_primary, editor_local};
use super::*;
use crate::{inputs, output, project::Project};
use std::{collections::BTreeSet, path::PathBuf};

struct Layer {
    path: PathBuf,
    inherited: bool,
    overlay: Option<String>,
    local: bool,
}

fn list(dir: &Path, inherited: bool, signal: &AtomicUsize, out: &mut Vec<Layer>) -> Option<()> {
    let mut names = BTreeSet::new();
    collect_names(dir, inherited, &mut names)?;
    let root = dir.parent()?;
    let tracked = editor_local(root, signal)?;
    let base = if tracked { "default.local" } else { "local" };
    if tracked {
        names.insert("local".into());
    }
    let mut add = |layer: &str, overlay: Option<&str>, local: bool| {
        let path = dir.join(format!("hack.env.{layer}.yaml"));
        if !inputs::absent(&path) {
            out.push(Layer {
                path,
                inherited,
                overlay: overlay.map(str::to_owned),
                local,
            });
        }
    };
    if !inherited {
        add("default", None, false);
    }
    add(base, None, true);
    for name in names {
        if !inherited {
            add(&name, Some(&name), false);
        }
        add(&format!("{name}.local"), Some(&name), true);
    }
    Some(())
}

fn recovery(layer: &Layer, counts: &Counts) -> String {
    let mut labels = vec![];
    for (scope, name) in &counts.unopened {
        let mut options = Vec::new();
        if scope != "global" {
            options.push(format!("--service {scope}"));
        }
        if let Some(env) = &layer.overlay {
            options.push(format!("--env {env}"));
        }
        if layer.local {
            options.push("--local".to_owned());
        }
        labels.push(if options.is_empty() {
            name.clone()
        } else {
            format!("{name} ({})", options.join(" "))
        });
    }
    let mut names = labels.join(", ");
    let more = counts.secrets - counts.open - labels.len();
    if more > 0 {
        names.push_str(&format!(" and {more} more"));
    }
    format!(
        "Secrets that do not open: {names}. To recover, read each of their values with the key that encrypted them, remove each with hack env unset <name> (with the options shown; unset needs no key), then store it again with hack env set <name> --secret."
    )
}

pub(crate) fn layer_problems(
    project: &Project,
    config: &serde_json::Value,
    signal: &AtomicUsize,
) -> Option<Vec<String>> {
    let primary = compose_primary(project, config, signal)?;
    let mut layers = vec![];
    list(&project.dir, false, signal, &mut layers)?;
    if let Some(root) = &primary {
        list(&root.join(".hack"), true, signal, &mut layers)?;
    }
    let mut failures = Vec::new();
    let mut issues = Vec::new();
    let key = std::cell::OnceCell::new();
    for layer in layers {
        let shown = settings::display_path(&project.root, &layer.path);
        let suffix = if layer.inherited {
            " (in the primary checkout, which this worktree inherits)"
        } else {
            ""
        };
        let key = key.get_or_init(|| {
            keys::Request::for_read(&project.root)
                .resolve(&project.root, signal)
                .flatten()
        });
        let checked = layer
            .path
            .canonicalize()
            .ok()
            .filter(|p| p == &layer.path)
            .and_then(|p| inspect(&p, key.as_ref(), signal));
        let Some(counts) = checked else {
            failures.push(format!("The env layer {shown}{suffix} exists but could not be read or parsed, so its secrets were not checked. Make it a readable, valid env file inside the project (no link leading outside it), then re-run hack doctor."));
            continue;
        };
        if counts.open == counts.secrets {
            continue;
        }
        let path = if layer.inherited {
            format!(
                "{shown} (in the primary checkout, which this worktree inherits; run the hack env steps below there. If this worktree's project env key differs from the primary's, the \"worktree keys\" check reports it: keep one key first, since values re-entered in the primary would still not open here)"
            )
        } else {
            shown
        };
        let n = counts.secrets;
        let open = counts.open;
        let message = if key.is_none() {
            format!(
                "{path} holds {n} secret(s), but no project env key is available here. Copy .hack.secret.key (mode 600, untracked) from a checkout that has it, or set HACK_ENV_SECRET_KEY to the same key. A new key cannot open these values."
            )
        } else if open == 0 {
            format!(
                "None of the {n} secret(s) in {path} open under this checkout's project env key (a different key encrypted them). Restore the matching .hack.secret.key."
            )
        } else {
            let recovery = recovery(&layer, &counts);
            format!(
                "{path} holds secrets under more than one key: {open} of {n} open under the current project env key. This happens when a secret was added with a new key while another key was in use, and hack env set refuses to add to such a layer until it uses one key. {recovery} Values are never shown here."
            )
        };
        issues.push(output::label(&message));
    }
    if !project.unchanged() || compose_primary(project, config, signal)? != primary {
        return None;
    }
    failures.extend(issues);
    Some(failures)
}
