//! Saved branch mappings describe checkouts, even when no VM is running.
//! They do not authorize commands. Live reads still go through the scoped
//! native store, which verifies ownership, run identity and transport.
use super::{Identity, Project};
use crate::{
    inputs::absent,
    project,
    saved::{Directory, Record},
};
use serde::Serialize;
#[derive(serde::Deserialize)]
struct Mapping {
    scope: Scope,
}
#[derive(serde::Deserialize)]
struct Scope {
    branch: String,
}
use sha2::{Digest, Sha256};
use std::path::Path;

#[derive(Serialize)]
pub(in crate::projects) struct Recorded {
    pub(super) branch: String,
    backend: &'static str,
    state: &'static str,
    store: &'static str,
    #[serde(flatten)]
    pub(super) identity: Identity,
}

fn digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(in crate::projects) fn branches(
    dir: &Path,
    authored: bool,
    remaining: &mut usize,
) -> Option<Vec<String>> {
    let path = dir.join(if authored {
        ".internal/native-authored-runs"
    } else {
        ".internal/native-runs"
    });
    if absent(&path) {
        return Some(Vec::new());
    }
    let internal = Directory::hold(&dir.join(".internal"), false)?;
    let held = Directory::hold(&path, true)?;
    // The base filename identifies an unqualified instance. An offline
    // listing has no reason to open that project's private run.
    let base = format!("{:x}.json", hack_runtime_core::Hex(Sha256::digest(b"null")));
    let mut keys = Vec::new();
    for f in std::fs::read_dir(&path).ok()? {
        let f = f.ok()?;
        let kind = f.file_type().ok()?;
        let name = f.file_name();
        let name = name.to_str()?;
        // Legacy owner diagnostics are opaque. Do not open their contents.
        if kind.is_dir()
            && name
                .strip_prefix("failed-start-")
                .is_some_and(crate::saved::direct::valid_boot)
        {
            continue;
        }
        // A killed command can leave the empty directory of a lock that it never took.
        if kind.is_dir()
            && name
                .strip_suffix(".pending")
                .is_some_and(crate::saved::direct::valid_boot)
            && std::fs::read_dir(f.path()).ok()?.next().is_none()
        {
            continue;
        }
        if !kind.is_file() {
            return None;
        }
        if name == base
            || name == ".gitignore"
            || name.strip_suffix(".down-hooks.json").is_some_and(digest)
        {
            continue;
        }
        let key = name.strip_suffix(".json").filter(|key| digest(key))?;
        *remaining = remaining.checked_sub(name.len())?;
        keys.push(key.to_owned());
    }
    // The reference orders by filename, not by display name.
    keys.sort_unstable();
    let mut branches = Vec::new();
    for key in keys {
        let file = Record::read(&path.join(format!("{key}.json")), *remaining)?;
        *remaining = remaining.checked_sub(file.contents().len())?;
        let data: Mapping = serde_json::from_slice(file.contents()).ok()?;
        let slug = data.scope.branch;
        let valid = if authored {
            !slug.is_empty() && slug.len() <= 256 && !slug.chars().any(char::is_control)
        } else {
            project::slug(&slug).as_deref() == Some(slug.as_str())
        };
        if !valid {
            return None;
        }
        let expected = hack_runtime_core::Hex(Sha256::digest(serde_json::to_vec(&slug).ok()?));
        if key != format!("{expected:x}") {
            return None;
        }
        branches.push(slug);
        file.unchanged()?;
    }
    held.check()?;
    internal.check()?;
    Some(branches)
}

pub(in crate::projects) fn read(p: &mut Project, remaining: &mut usize) -> Option<()> {
    if !p.checkout.present {
        return Some(());
    }
    let dir = Path::new(p.row["projectDir"].as_str()?);
    let authored = p.checkout.native;
    if authored && !absent(&dir.join(".internal/native-runs")) {
        return None;
    }
    let mut rows = records(
        p,
        branches(dir, authored, remaining)?,
        None,
        None,
        remaining,
    )?;
    // All copies of one checkout share a peer. Match the registration
    // order, then newly discovered worktrees, and emit each store once.
    let mut seen = std::collections::HashSet::new();
    for peer in p
        .checkout
        .copies
        .iter()
        .filter_map(|copy| copy.peer.as_deref())
    {
        if !peer.mappings.is_empty() && seen.insert(&peer.root) {
            rows.extend(records(
                p,
                peer.mappings.iter().cloned(),
                None,
                Some(peer),
                remaining,
            )?);
        }
    }
    for tree in p.checkout.worktrees.iter().filter(|_| authored) {
        let root = Path::new(&tree.path);
        let linked = root.join(".hack");
        if absent(&linked) {
            continue;
        }
        // Read saved names only from the named checkout. Never resolve
        // an alias or use the registered Git branch as runtime identity.
        let held = Directory::hold(&linked, false)?;
        if !absent(&linked.join(".internal/native-runs")) {
            return None;
        }
        rows.extend(records(
            p,
            branches(&linked, true, remaining)?,
            Some(root),
            None,
            remaining,
        )?);
        held.check()?;
    }
    p.live.recorded = rows;
    Some(())
}

fn records(
    p: &Project,
    names: impl IntoIterator<Item = String>,
    authored_root: Option<&Path>,
    peer: Option<&super::Peer>,
    remaining: &mut usize,
) -> Option<Vec<Recorded>> {
    let authored = p.checkout.native;
    let mut rows = Vec::new();
    for branch in names {
        let hosts = peer
            .map_or(&p.checkout.sites, |t| &t.sites)
            .values()
            .try_fold(0usize, |n, h| n.checked_add(h.len()))?;
        if hosts.checked_mul(branch.len())? > *remaining {
            return None;
        }
        let mut identity = Identity::for_owner(p, &branch, true, Default::default(), peer)?;
        if let Some(root) = authored_root {
            identity.checkout = Some(super::CheckoutIdentity {
                root: root.into(),
                project_dir: root.join(".hack"),
                kind: "worktree",
            });
        }
        let entry = Recorded {
            identity,
            branch,
            backend: "native",
            state: "recorded",
            store: if authored { "authored" } else { "runtime" },
        };
        *remaining = remaining.checked_sub(serde_json::to_vec(&entry).ok()?.len())?;
        rows.push(entry);
    }
    Some(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::saved::direct::{
        Store,
        tests::{fixture, sample},
    };
    use std::{fs, os::unix::fs::symlink};
    #[test]
    fn live_authored_branch_keeps_exact_records_and_slugged_public_fields() {
        use super::super::{Checkout, CheckoutIdentity, Engines, instance, project_branch};
        use crate::native::direct::listing::Observation;
        use serde_json::json;
        let row =
            json!({"id":"lab","name":"lab","repoRoot":"/primary","projectDir":"/primary/.hack"});
        let engines = Engines {
            environment: Some("native"),
            global: None,
            scoped: None,
        };
        for (raw, matched) in [("QA/web", true), ("qa-web", false)] {
            let mut p = Project {
                row: &row,
                name: "lab".into(),
                checkout: Checkout {
                    present: true,
                    native: true,
                    ..Default::default()
                },
                live: Default::default(),
            };
            let branch = "QA/web";
            let mut identity =
                Identity::for_owner(&p, branch, true, Default::default(), None).unwrap();
            identity.checkout = Some(CheckoutIdentity {
                root: "/linked".into(),
                project_dir: "/linked/.hack".into(),
                kind: "worktree",
            });
            p.live.recorded.push(Recorded {
                branch: branch.into(),
                backend: "native",
                state: "recorded",
                store: "authored",
                identity,
            });
            assert_eq!(instance(&p, "qa-web", raw), raw);
            p.live.observation = Some(Observation::NotStarted);
            let mut projects = vec![p];
            project_branch(&mut projects, "qa-web", raw, true, &engines, true).unwrap();
            let selected = &projects[0];
            assert_eq!(selected.checkout.compose.as_deref(), Some("lab--qa-web"));
            assert_eq!(selected.live.recorded.len(), usize::from(matched));
            assert_eq!(selected.checkout.hosts.is_some(), matched);
            assert!(selected.live.native_branch);
            assert!(matches!(
                selected.live.observation,
                Some(Observation::NotStarted)
            ));
        }
    }

    #[test]
    fn authored_branch_names_are_exact_and_separate_from_compose_slugs() {
        let (_f, p, _h) = fixture();
        let dir = p.dir.join(".internal/native-authored-runs");
        fs::create_dir_all(&dir).unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let key = format!(
            "{:x}",
            hack_runtime_core::Hex(Sha256::digest(br#""feature/QA""#))
        );
        let path = dir.join(format!("{key}.json"));
        fs::write(&path, br#"{"scope":{"branch":"feature/QA"}}"#).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(branches(&p.dir, true, &mut 4096).unwrap(), ["feature/QA"]);
        assert_eq!(branches(&p.dir, false, &mut 4096).unwrap().len(), 0);
        fs::write(&path, br#"{"scope":{"branch":"feature-qa"}}"#).unwrap();
        assert!(branches(&p.dir, true, &mut 4096).is_none());
    }
    #[test]
    fn saved_branches_use_digest_order_and_ignore_shutdown_journals() {
        let (_f, p, h) = fixture();
        let files = p.dir.join(".internal/native-runs");
        let mut expected = Vec::new();
        for branch in [None, Some("feature-2"), Some("staging"), Some("other")] {
            let mut store = Store::open(&p, &h, branch, true).unwrap();
            store.save(sample(&store)).unwrap();
            let key = format!(
                "{:x}",
                hack_runtime_core::Hex(Sha256::digest(serde_json::to_vec(&branch).unwrap()))
            );
            let journal = files.join(format!("{key}.down-hooks.json"));
            fs::write(journal, b"{}").unwrap();
            if let Some(name) = branch {
                expected.push((key, name.to_owned()));
            }
        }
        expected.sort();
        fs::create_dir(files.join(format!("failed-start-{}", crate::process::uuid().unwrap())))
            .unwrap();
        // A killed command can leave a private directory, but never one with contents.
        let pending = files.join(format!("{}.pending", crate::process::uuid().unwrap()));
        fs::create_dir(&pending).unwrap();
        let read = || branches(&p.dir, false, &mut 1_000_000);
        assert_eq!(
            read().unwrap(),
            expected
                .into_iter()
                .map(|(_, name)| name)
                .collect::<Vec<_>>()
        );
        assert!(branches(&p.dir, false, &mut 12).is_none());
        fs::write(pending.join("x"), "x").unwrap();
        assert!(read().is_none());
        fs::remove_dir_all(&pending).unwrap();
        fs::create_dir(files.join("other.pending")).unwrap();
        assert!(read().is_none());
        fs::remove_dir(files.join("other.pending")).unwrap();
        assert!(read().is_some());
        let bad = files.join(format!("{}.json", "a".repeat(64)));
        symlink(files.join(".gitignore"), bad).unwrap();
        assert!(read().is_none());
    }
}
