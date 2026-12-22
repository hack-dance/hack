//! Installation and access to the checkout are separate choices. Neither
//! prompt creates a file. Only a confirmed installation can offer the second.
use super::{QuitSignals, RuntimeFile, machine, output};
use crate::{
    compose::Compose, config::legacy, inputs, process, project::Project, prompt, saved::Directory,
};
use std::{
    env, io,
    path::{Path, PathBuf},
    process::ExitCode,
};

pub(super) fn confirm(signals: &QuitSignals, question: &str) -> Result<bool, ExitCode> {
    let result = prompt::ask(&signals.status, |p| p.confirm(question, false));
    if let Some(code) = process::interrupted_exit(&signals.status) {
        return Err(code);
    }
    result.map_err(|error| {
        output::diagnostic(match error {
            prompt::Error::Canceled => "ERROR: Canceled",
            _ => "ERROR: Unable to read the terminal confirmation.",
        });
        ExitCode::FAILURE
    })
}

pub(super) struct Session {
    pub(super) installer: RuntimeFile,
    grant: Option<Grant>,
}

impl Session {
    pub(super) fn select(binary: &Path) -> Option<Self> {
        Some(Self {
            installer: RuntimeFile::open(binary)?,
            grant: Grant::select()?,
        })
    }

    pub(super) fn offer(self, signals: &QuitSignals) -> io::Result<ExitCode> {
        let Some(grant) = self.grant else {
            return Ok(ExitCode::SUCCESS);
        };
        if grant.file().symlink_metadata().is_ok() {
            return Ok(ExitCode::SUCCESS);
        }
        let changed = || {
            output::closed(
                false,
                "Native setup finished, but the checkout or machine settings changed or are unsafe. Could not confirm a source grant.",
            )
        };
        if !grant.unchanged() || !inputs::absent(&grant.file()) {
            return changed();
        }
        let anchor = grant.anchor();
        let question = format!(
            "Share {} with the native VM, including ignored files? This writes a grant for this checkout in {}.",
            serde_json::to_string(&grant.project.root)?,
            serde_json::to_string(&grant.file())?,
        );
        match confirm(signals, &question) {
            Err(code) => Ok(code),
            Ok(false) => Ok(ExitCode::SUCCESS),
            Ok(true) => {
                // A concurrent writer owns its settings, even if it declined
                // sharing. Never read, replace or merge into that file.
                if grant.file().symlink_metadata().is_ok() {
                    return Ok(ExitCode::SUCCESS);
                }
                if anchor
                    .and_then(|held| grant.publish(held, signals))
                    .is_none()
                {
                    return changed();
                }
                Ok(ExitCode::SUCCESS)
            }
        }
    }
}

#[derive(PartialEq)]
struct Grant {
    project: Project,
    name: String,
    dir: PathBuf,
}

impl Grant {
    fn select() -> Option<Option<Self>> {
        if env::var_os("HACK_NATIVE_SHARED_SOURCE").is_some() {
            return Some(None);
        }
        let legacy::Family::Compose(project) = legacy::discover(&env::current_dir().ok()?)? else {
            return Some(None);
        };
        let settings = legacy::read(&project.dir)?.ok()?;
        let source = inputs::document(&project.dir.join("docker-compose.yml"))??;
        if !inputs::ordinary_yaml(&source) {
            return None;
        }
        let yaml = serde_yaml_ng::from_str(&source).ok()?;
        let name = Compose::from_document(&project, settings, &yaml)?.name;
        let dir = machine::directory(&name)?;
        for path in [&project.root, &dir] {
            if path.to_str()?.chars().any(char::is_control) {
                return None;
            }
        }
        Some(Some(Self { project, name, dir }))
    }

    fn file(&self) -> PathBuf {
        self.dir.join("settings.json")
    }

    fn unchanged(&self) -> bool {
        self.project.unchanged() && Self::select().flatten().as_ref() == Some(self)
    }

    // Hold the nearest existing directory across the prompt. Descend
    // from this descriptor only after consent, with no symlink traversal.
    fn anchor(&self) -> Option<Directory> {
        if self.dir.starts_with(&self.project.root) || self.project.root.starts_with(&self.dir) {
            return None;
        }
        let path = self.dir.ancestors().find(|p| !inputs::absent(p))?;
        Directory::hold(path, path == self.dir)
    }

    fn publish(&self, mut held: Directory, signals: &QuitSignals) -> Option<()> {
        held.check()?;
        if !self.unchanged() || process::interrupted_exit(&signals.status).is_some() {
            return None;
        }
        for part in self.dir.strip_prefix(held.path()).ok()?.components() {
            held = held.private_child(part.as_os_str().to_str()?)?;
        }
        let root = &self.project.root;
        if held.path() != self.dir
            || machine::record(root, &self.name)?.is_some()
            || !self.unchanged()
            || process::interrupted_exit(&signals.status).is_some()
        {
            return None;
        }
        #[derive(serde::Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Settings<'a> {
            version: u8,
            project_roots: [&'a Path; 1],
            shared_source: bool,
        }
        let mut bytes = serde_json::to_vec_pretty(&Settings {
            version: 1,
            project_roots: [root],
            shared_source: true,
        })
        .ok()?;
        bytes.push(b'\n');
        held.publish_bytes(
            "settings.json",
            &bytes,
            65_536,
            &format!(".grant-{}", process::uuid().ok()?),
        )?;
        Some(())
    }
}
