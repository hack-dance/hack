//! Automatic pruning is narrower than an explicit projects prune. Only
//! missing roots strictly beneath a temp directory are eligible. A private
//! HOME and HACK_HOME often live together in a disposable sandbox.
use crate::settings;
use std::path::{Path, PathBuf};

pub(super) struct Temp {
    roots: Vec<PathBuf>,
    protected: Vec<PathBuf>,
}

fn variants(path: &Path) -> Option<Vec<PathBuf>> {
    let path = settings::absolute(path)?;
    let mut result = vec![path.clone()];
    for parent in path.ancestors() {
        if let Ok(real) = parent.canonicalize() {
            let joined = real.join(path.strip_prefix(parent).ok()?);
            if joined != path {
                result.push(joined);
            }
            break;
        }
    }
    Some(result)
}

fn candidate(path: &Path, homes: &[PathBuf]) -> bool {
    !matches!(
        path.to_str(),
        None | Some(
            "/" | "/Users"
                | "/home"
                | "/var"
                | "/private"
                | "/private/var"
                | "/Volumes"
                | "/mnt"
                | "/opt"
                | "/usr"
                | "/etc"
                | "/System"
                | "/srv"
                | "/root"
        )
    ) && !homes.iter().any(|home| home.starts_with(path))
}

impl Temp {
    pub fn read(hack: &Path) -> Option<Self> {
        let mut roots = vec![
            "/tmp",
            "/private/tmp",
            "/var/tmp",
            "/private/var/tmp",
            "/var/folders",
            "/private/var/folders",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect::<Vec<_>>();
        let home = PathBuf::from(settings::var("HOME")?);
        if !home.is_absolute() {
            return None;
        }
        let homes = variants(&home)?;
        let hacks = variants(hack)?;
        let tmp = ["TMPDIR", "TMP", "TEMP"]
            .into_iter()
            .filter_map(std::env::var_os)
            .find(|p| !p.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        let dynamic = variants(&tmp)?;
        if dynamic.iter().all(|p| candidate(p, &homes)) {
            roots.extend(dynamic);
        }
        let mut protected = homes.clone();
        protected.extend(hacks.clone());
        for home in &homes {
            for hack in &hacks {
                if let Some(parent) = home.ancestors().find(|parent| hack.starts_with(parent)) {
                    protected.extend(variants(parent)?);
                }
            }
        }
        protected.retain(|path| {
            roots.iter().any(|root| path.starts_with(root))
                && !roots.iter().any(|root| root.starts_with(path))
        });
        Some(Self { roots, protected })
    }
    pub fn dead(&self, path: &Path) -> Option<bool> {
        if !path.is_absolute() || settings::absolute(path)? != path {
            return None;
        }
        if !self.roots.iter().any(|r| path != r && path.starts_with(r))
            || !path.metadata().is_err_and(|e| {
                matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                )
            })
        {
            return Some(false);
        }
        Some(
            !variants(path)?
                .iter()
                .any(|dir| self.protected.iter().any(|root| dir.starts_with(root))),
        )
    }
}
