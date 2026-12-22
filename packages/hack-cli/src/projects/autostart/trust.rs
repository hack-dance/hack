//! Autostart never borrows the interactive shell's search path or Docker
//! settings. Reject unsafe selection before the first engine probe.
mod paths;
pub(super) mod policy;
pub(crate) use paths::Tree;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    env, fs,
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
};

pub(super) fn service_path(home: &Path) -> Option<String> {
    if !home.is_absolute() {
        return None;
    }
    let mut dirs = vec![PathBuf::from("/usr/local/bin")];
    if cfg!(target_os = "macos") {
        dirs.push("/opt/homebrew/bin".into())
    }
    dirs.extend(["/usr/bin", "/bin", "/usr/sbin", "/sbin"].map(PathBuf::from));
    if cfg!(target_os = "linux") {
        dirs.push(home.join(".local/bin"))
    }
    dirs.extend([".bun/bin", ".hack/bin", ".docker/bin"].map(|name| home.join(name)));
    env::join_paths(dirs).ok()?.into_string().ok()
}

fn programs(home: &Path, exe: &Path, signal: &AtomicUsize) -> Option<()> {
    let mut tree = Tree::new(signal, true);
    tree.programs(&service_path(home)?)?;
    tree.executable(exe)?;
    tree.finish()
}

const PLUGINS: [&str; 4] = [
    "/usr/local/lib/docker/cli-plugins",
    "/usr/local/libexec/docker/cli-plugins",
    "/usr/lib/docker/cli-plugins",
    "/usr/libexec/docker/cli-plugins",
];

#[derive(Default)]
struct Budget {
    count: usize,
    dirs: BTreeSet<PathBuf>,
}

impl Budget {
    fn visit(&mut self, tree: &mut Tree<'_>, path: &Path, depth: u32) -> Option<()> {
        self.count += 1;
        if self.count > 4096 || depth > 16 {
            return None;
        }
        let entry = tree.path(path)?;
        if !entry.complete || entry.info.is_file() {
            return Some(());
        }
        if !entry.info.is_dir() || !tree.tight(&entry.info) || !self.dirs.insert(entry.path.clone())
        {
            return None;
        }
        for input in fs::read_dir(entry.path).ok()? {
            self.visit(tree, &input.ok()?.path(), depth + 1)?;
        }
        Some(())
    }
}
fn document(tree: &mut Tree<'_>, path: &Path) -> Option<Value> {
    let file = tree.path(path)?;
    if !file.complete || !file.info.is_file() {
        return None;
    }
    let bytes = crate::settings::read_regular(&file.path, 1024 * 1024).ok()?;
    let data: Value = serde_json::from_slice(&bytes).ok()?;
    data.is_object().then_some(data)
}

fn docker(home: &Path, signal: &AtomicUsize, plugins: &[&str], default: &str) -> Option<()> {
    let mut tree = Tree::new(signal, true);
    let mut budget = Budget::default();
    let root = home.join(".docker");
    let config = root.join("config.json");
    for name in ["config.json", "contexts", "cli-plugins"] {
        budget.visit(&mut tree, &root.join(name), 0)?;
    }
    for dir in plugins {
        budget.visit(&mut tree, Path::new(dir), 0)?;
    }
    let mut endpoint = default.to_owned();
    if tree.path(&config)?.complete {
        let cfg = document(&mut tree, &config)?;
        if cfg.get("cliPluginsExtraDirs").is_some() {
            return None;
        }
        if let Some(raw) = cfg.get("currentContext") {
            let name = raw.as_str()?;
            if !matches!(name, "" | "default") {
                let hash = format!(
                    "{:x}",
                    hack_runtime_core::Hex(Sha256::digest(name.as_bytes()))
                );
                let metadata = document(
                    &mut tree,
                    &root.join("contexts/meta").join(hash).join("meta.json"),
                )?;
                endpoint = metadata["Endpoints"]["docker"]["Host"].as_str()?.to_owned();
            }
        }
    }
    tree.socket(Path::new(endpoint.strip_prefix("unix://")?))?;
    tree.finish()
}

pub(super) fn refusal(home: &Path, signal: &AtomicUsize) -> Option<&'static str> {
    if env::current_exe()
        .ok()
        .and_then(|exe| programs(home, &exe, signal))
        .is_none()
    {
        return Some("executable_path_untrusted");
    }
    docker(home, signal, &PLUGINS, "unix:///var/run/docker.sock")
        .is_none()
        .then_some("docker_config_untrusted")
}

pub(super) fn boot(signal: &AtomicUsize) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        crate::saved::login_boot(signal)
    }
    #[cfg(target_os = "macos")]
    {
        let path = Path::new("/usr/sbin/sysctl");
        let mut tree = Tree::new(signal, false);
        tree.executable(path)?;
        tree.finish()?;
        let mut command = std::process::Command::new(path);
        command.env_clear().args(["-n", "kern.boottime"]);
        let data =
            crate::process::Task::inspect(&mut command, signal, std::time::Duration::from_secs(2))?;
        parse_boot(std::str::from_utf8(&data).ok()?)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = signal;
        None
    }
}
#[cfg(any(test, target_os = "macos"))]
fn parse_boot(text: &str) -> Option<String> {
    let fields = text.split_once("sec = ")?.1;
    let (sec, rest) = fields.split_once(", usec = ")?;
    let us = rest.split(|c: char| !c.is_ascii_digit()).next()?;
    (!sec.is_empty() && sec.bytes().all(|b| b.is_ascii_digit()) && !us.is_empty())
        .then(|| format!("{sec}:{us}"))
}

pub(super) fn certificate(file: &Path, signal: &AtomicUsize) -> Option<()> {
    let mut tree = Tree::new(signal, false);
    let entry = tree.path(file)?;
    if !entry.complete
        || !entry.info.is_file()
        || entry.path != file
        || std::os::unix::fs::MetadataExt::mode(&entry.info) & 4 == 0
        || entry.info.len() > 1024 * 1024
    {
        return None;
    }
    tree.finish()?;
    let text = crate::inputs::document(file)??;
    let end = "-----END CERTIFICATE-----";
    let mut count = 0;
    let mut rest = text.trim();
    while let Some((cert, tail)) = rest.split_once(end) {
        count += 1;
        if count > 512 || !crate::native::https::valid_public_ca(format!("{cert}{end}").as_bytes())
        {
            return None;
        }
        rest = tail.trim();
    }
    (count > 0 && rest.is_empty()).then_some(())
}

#[cfg(test)]
mod tests;
