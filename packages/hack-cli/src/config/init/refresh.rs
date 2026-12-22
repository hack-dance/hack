//! Interactive Compose initialization replaces only the chosen scaffold files.
//! Preserve the directory and all other entries, including local environment
//! and runtime state. Check the originals from before the prompt, then the
//! files already written, before publishing the next file and registration.
use super::{Plan, registration};
use crate::{
    config::environment::managed_ignore,
    inputs::{Prior, update::Update},
    output,
    saved::Directory,
};
use std::{path::Path, sync::atomic::AtomicUsize};

const NAMES: [&str; 5] = [
    ".gitignore",
    "hack.config.json",
    "docker-compose.yml",
    "README.md",
    "hack.env.default.yaml",
];
pub(super) struct Scaffold {
    dir: Directory,
    files: Vec<Prior>,
}
impl Scaffold {
    pub fn read(target: &Path) -> Option<Self> {
        let dir = Directory::hold(target, false)?;
        let files = NAMES
            .iter()
            .map(|name| Prior::read(&target.join(name)))
            .collect::<Option<_>>()?;
        dir.check()?;
        Some(Self { dir, files })
    }

    fn check(&self) -> Option<()> {
        self.dir.check()?;
        for (name, file) in NAMES.iter().zip(&self.files) {
            if &Prior::read(&self.dir.path().join(name))? != file {
                return None;
            }
        }
        self.dir.check()
    }

    pub fn refresh(
        mut self,
        plan: &Plan,
        config: String,
        compose: String,
        signal: &AtomicUsize,
        stable: impl Fn() -> Option<()>,
    ) -> Option<()> {
        let root = self.dir.path().parent()?;
        let home = registration::home()?;
        self.check()?;
        stable()?;
        let registry = registration::directory(&home, true)?;
        let mut edit = registration::Edit::begin(&home, &registry)?;
        edit.prepare(root, self.dir.path(), &serde_json::from_str(&config).ok()?)?;
        let outputs = [
            managed_ignore(self.files[0].text.as_deref())?,
            config,
            compose,
            plan.readme(),
            include_str!("environment.in").into(),
        ];
        for (i, (file, expected)) in self.files.iter().zip(&outputs).enumerate() {
            if file.readonly() && file.text.as_ref() != Some(expected) {
                if i != 0 {
                    return None;
                }
                output::diagnostic(crate::config::environment::IGNORE_READ_ONLY);
            }
        }
        for (i, (name, text)) in NAMES.iter().zip(outputs).enumerate() {
            if self.files[i].readonly() {
                continue;
            }
            let path = self.dir.path().join(name);
            let update = Update::read(&path)?;
            update
                .publish(&text, signal, || {
                    edit.current()?;
                    stable()?;
                    self.check()
                })
                .ok()?;
            let installed = Prior::read(&path)?;
            if installed.text.as_ref() != Some(&text) {
                return None;
            }
            self.files[i] = installed;
        }
        edit.publish(|| stable().is_some() && self.check().is_some())
            .ok()?;
        registry.sync().ok()
    }
}
