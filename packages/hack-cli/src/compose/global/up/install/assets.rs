//! Fresh global assets use the same renderers as the reference. Preserve
//! other documents and recheck every selected input before each publication.
use super::*;
use crate::{project::registration, saved::Directory};
use std::{collections::BTreeMap, ffi::CString, net::IpAddr, path::Path};

use crate::compose::global::ASSETS;
const CADDY: &str = "caddy/docker-compose.yml";
const LOGS: &str = "logging/docker-compose.yml";
const CORE: &str = "caddy/Corefile";

pub(super) struct Templates {
    pub logging: bool,
    logging_only: bool,
    bind: String,
    data: &'static Value,
}

fn bind(input: &str) -> Option<String> {
    let s = input.trim();
    let ip = s
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(s);
    let ip = ip.to_ascii_lowercase();
    match ip.parse::<IpAddr>().ok()? {
        IpAddr::V4(_) => Some(format!("{ip}:")),
        IpAddr::V6(_) => Some(format!("[{ip}]:")),
    }
}

impl Templates {
    pub fn new(doc: &Value, logging: bool) -> Option<Self> {
        let bind = match doc.pointer("/proxy/bind_address") {
            Some(value) => bind(value.as_str()?)?,
            None => String::new(),
        };
        Some(Self {
            logging,
            logging_only: false,
            bind,
            data: &ASSETS,
        })
    }
    pub fn render(&self, fixed: bool, fast: bool) -> Option<BTreeMap<PathBuf, String>> {
        let variant = &self.data[if fixed { "fixed" } else { "dynamic" }];
        let mut files = BTreeMap::new();
        let source = variant["compose"][usize::from(fast)]
            .as_str()?
            .replace("BIND:", &self.bind);
        files.insert(CADDY.into(), source);
        files.insert(CORE.into(), variant["corefile"].as_str()?.to_owned());
        for (name, value) in self.data["schemas"].as_object()? {
            files.insert(Path::new("schemas").join(name), value.as_str()?.to_owned());
        }
        if self.logging {
            let logging = &self.data["logging"];
            files.insert(
                LOGS.into(),
                logging["compose"][usize::from(fast)].as_str()?.to_owned(),
            );
            for (name, value) in logging["files"].as_object()? {
                files.insert(Path::new("logging").join(name), value.as_str()?.to_owned());
            }
        }
        if self.logging_only {
            files.retain(|p, _| p.starts_with("logging"));
        }
        Some(files)
    }

    fn recognizes(&self, name: &Path, text: &str) -> bool {
        // A new explicit address can replace a previous Hack rendering. The
        // port is only a hint for rendering it again. Both ports and the rest
        // of the file must match byte for byte. Without a setting, a bound
        // proxy still needs migration before we can write anything.
        let bind = if name == Path::new(CADDY) && !self.bind.is_empty() {
            super::super::bind::published(text)
                .and_then(bind)
                .unwrap_or_default()
        } else {
            self.bind.clone()
        };
        let previous = Self { bind, ..*self };
        [false, true].into_iter().any(|fixed| {
            [false, true].into_iter().any(|fast| {
                previous
                    .render(fixed, fast)
                    .is_some_and(|files| files.get(name).is_some_and(|source| source == text))
            })
        })
    }
}

const MARKER: &str = ".global-install-version";
pub(in crate::compose::global::up) struct Files {
    root: PathBuf,
    directories: BTreeMap<PathBuf, Option<Directory>>,
    prior: BTreeMap<PathBuf, Prior>,
    pub(super) templates: Templates,
    logging_absent: bool,
}
fn read(path: &Path) -> Option<Prior> {
    if inputs::absent(path) {
        Some(Prior {
            text: None,
            meta: None,
        })
    } else {
        Prior::read(path)
    }
}
fn changed() -> io::Error {
    io::Error::other(
        "The selected global installation files changed. Inspect the home before retrying.",
    )
}
impl Files {
    pub fn read(root: &Path) -> Option<Self> {
        let config = settings::absolute(&settings::config_path()?)?;
        if config != root.join("hack.config.json") {
            return None;
        }
        let before = read(&config)?;
        let doc: Value = serde_json::from_str(before.text.as_deref().unwrap_or("{}")).ok()?;
        doc.as_object()?;
        match inputs::global_domain(None)?.as_deref() {
            None | Some("hack" | "hack.gy" | "hack.local") => (),
            _ => return None,
        }
        let templates = Templates::new(&doc, observe::logging_enabled(root)?)?;
        let files = Self::capture(root, templates, &[config.clone(), root.join(MARKER)])?;
        if files.prior.get(&config) != Some(&before) {
            return None;
        }
        Some(files)
    }

    pub fn logging(root: &Path) -> Option<Self> {
        let mut templates = Templates::new(&Value::Null, true)?;
        templates.logging_only = true;
        Self::capture(root, templates, &[])
    }

    pub fn saved(&mut self, config: &Path, prior: Prior) -> Result<(), Problem> {
        *self.prior.get_mut(config).ok_or_else(Problem::changed)? = prior;
        self.current().then_some(()).ok_or_else(Problem::changed)
    }

    fn capture(root: &Path, templates: Templates, extra: &[PathBuf]) -> Option<Self> {
        let mut dirs = BTreeMap::new();
        let mut prior = BTreeMap::new();
        let select = templates.render(true, true)?;
        let mut paths = select.keys().map(|p| root.join(p)).collect::<Vec<_>>();
        paths.extend_from_slice(extra);
        for path in paths {
            for dir in path.ancestors().skip(1).take_while(|p| p.starts_with(root)) {
                if !dirs.contains_key(dir) {
                    let held = if inputs::absent(dir) {
                        None
                    } else {
                        Some(Directory::hold(dir, false)?)
                    };
                    dirs.insert(dir.to_owned(), held);
                }
            }
            prior.insert(path.clone(), read(&path)?);
        }

        for (name, source) in &select {
            let Some(text) = prior.get(&root.join(name))?.text.as_ref() else {
                continue;
            };
            if text != source && !templates.recognizes(name, text) {
                return None;
            }
        }
        let files = Self {
            root: root.to_owned(),
            logging_absent: !templates.logging && inputs::absent(&root.join("logging")),
            directories: dirs,
            prior,
            templates,
        };
        files.current().then_some(files)
    }
    pub fn current(&self) -> bool {
        self.directories.iter().all(|(p, d)| match d {
            Some(h) => h.check().is_some(),
            None => inputs::absent(p),
        }) && self
            .prior
            .iter()
            .all(|(p, old)| read(p).as_ref() == Some(old))
            && (!self.logging_absent || inputs::absent(&self.root.join("logging")))
            && local(&self.root)
    }
    pub(super) fn ensure_home(&mut self, signal: &AtomicUsize) -> io::Result<()> {
        self.ensure_directory(self.root.clone(), signal)
    }

    pub fn ensure(&mut self, signal: &AtomicUsize) -> io::Result<()> {
        for path in self.directories.keys().cloned().collect::<Vec<_>>() {
            self.ensure_directory(path, signal)?;
        }
        Ok(())
    }

    fn ensure_directory(&mut self, path: PathBuf, signal: &AtomicUsize) -> io::Result<()> {
        if interrupted_exit(signal).is_some() || !self.current() {
            return Err(changed());
        }
        if self.directories.get(&path).ok_or_else(changed)?.is_some() {
            return Ok(());
        }
        let parent =
            Directory::hold(path.parent().ok_or_else(changed)?, false).ok_or_else(changed)?;
        let dir = parent
            .claim_child(
                path.file_name()
                    .and_then(|s| s.to_str())
                    .ok_or_else(changed)?,
            )
            .flatten()
            .ok_or_else(changed)?;
        // Grafana mounts this directory itself, unlike the individual
        // configuration files. Make only the newly created mount readable.
        let dir = if path == self.root.join("logging/grafana/dashboards") {
            dir.container_directory().ok_or_else(changed)?
        } else {
            dir
        };
        self.directories.insert(path, Some(dir));
        Ok(())
    }
    pub fn write(&mut self, fixed: bool, fast: bool, valid: &dyn Fn() -> bool) -> io::Result<()> {
        for (name, desired) in self.templates.render(fixed, fast).ok_or_else(changed)? {
            let path = self.root.join(&name);
            let prior = &self.prior[&path];
            let check = || {
                if valid() && self.current() {
                    Ok(())
                } else {
                    Err(changed())
                }
            };
            check()?;
            let same = prior.text.as_ref() == Some(&desired);
            let public = name == Path::new(CORE)
                || name.starts_with("logging")
                    && name != Path::new(LOGS)
                    && name != Path::new("logging/alloy.alloy");
            if same && (!public || !prior.perms().is_some_and(|(mode, _)| mode & 4 == 0)) {
                continue;
            }
            if prior.readonly()
                || (!same
                    && prior.text.is_some()
                    && name != Path::new(CADDY)
                    && name != Path::new(LOGS))
            {
                return Err(changed());
            }
            let dir = self.directories[path.parent().ok_or_else(changed)?]
                .as_ref()
                .ok_or_else(changed)?;
            let filename = CString::new(path.file_name().ok_or_else(changed)?.as_encoded_bytes())?;
            if public {
                dir.publish_container_config(
                    &filename,
                    desired.as_bytes(),
                    prior.text.is_none(),
                    check,
                )?;
            } else {
                dir.publish_project(&filename, desired.as_bytes(), prior.perms(), check)?;
            }
            dir.sync()?;
            let after = Prior::read(&path).ok_or_else(changed)?;
            if after.text.as_ref() != Some(&desired) {
                return Err(changed());
            }
            self.prior.insert(path, after);
        }
        Ok(())
    }
    pub fn record(&self, signal: &AtomicUsize) -> io::Result<()> {
        let file = self.root.join(MARKER);
        let dir = registration::directory(&self.root, false).ok_or_else(changed)?;
        let check = || {
            if self.current() && interrupted_exit(signal).is_none() {
                Ok(())
            } else {
                Err(changed())
            }
        };
        check()?;
        let before = &self.prior[&file];
        let version = format!("{}\n", crate::cli::VERSION);
        if before.text.as_ref() == Some(&version) {
            return Ok(());
        }
        if before.readonly() {
            return Err(changed());
        }
        dir.publish_secret(
            c".global-install-version",
            version.as_bytes(),
            before.text.is_none(),
            check,
        )?;
        dir.sync()
    }
}
