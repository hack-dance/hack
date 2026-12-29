//! Installation and access to the checkout are separate choices. Neither
//! prompt creates a file. A confirmed installation offers the second, and so
//! does the first interactive `up` of a checkout without machine settings.
use super::{Invocation, QuitSignals, RuntimeFile, machine, output};
use crate::{
    compose::Compose, config::legacy, inputs, process, project::Project, prompt, saved::Directory,
};
use std::{
    env, io,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::atomic::AtomicUsize,
};

const GRANT: &str = "HACK_NATIVE_SHARED_SOURCE";

pub(super) fn confirm(signal: &AtomicUsize, question: &str) -> Result<bool, ExitCode> {
    let result = prompt::ask(signal, |p| p.confirm(question, false));
    if let Some(code) = process::interrupted_exit(signal) {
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
        let current = || Grant::select().flatten().as_ref() == Some(&grant);
        match grant.ask(&signals.status, &current) {
            Err(code) => Ok(code),
            Ok(Answer::Unsafe) => output::closed(
                false,
                "Native setup finished, but the checkout or machine settings changed or are unsafe. Could not confirm a source grant.",
            ),
            Ok(Answer::Granted | Answer::Declined | Answer::Kept) => Ok(ExitCode::SUCCESS),
        }
    }
}

pub(in crate::native) enum Answer {
    Granted,
    Declined,
    /// Settings already exist. Their owner decides, even if they refuse.
    Kept,
    /// The checkout or settings location changed or cannot hold a grant.
    Unsafe,
}

/// Ask before `up` prepares a home, runs a hook or starts a VM. None means
/// that this command cannot ask, so the caller keeps its ordinary refusal.
/// `current` must confirm that the caller's project and name still apply.
pub(in crate::native) fn at_start(
    cmd: &Invocation,
    project: &Project,
    name: &str,
    signal: &AtomicUsize,
    current: &dyn Fn() -> bool,
) -> Option<Result<Answer, ExitCode>> {
    if cmd.path != "up"
        || cmd.flag("json")
        || env::var_os(GRANT).is_some()
        || !prompt::available(cmd)?
    {
        return None;
    }
    Some(Grant::bind(project.clone(), name.to_owned())?.ask(signal, current))
}

#[derive(PartialEq)]
struct Grant {
    project: Project,
    name: String,
    dir: PathBuf,
}

impl Grant {
    fn select() -> Option<Option<Self>> {
        if env::var_os(GRANT).is_some() {
            return Some(None);
        }
        let start = env::current_dir().ok()?;
        let project = match legacy::discover(&start)? {
            legacy::Family::Compose(project) => project,
            // An invalid project file never blocks setup. It gets no offer.
            legacy::Family::Native => return Some(Self::authored(&start)),
            _ => return Some(None),
        };
        let settings = legacy::read(&project.dir)?.ok()?;
        let source = inputs::document(&project.dir.join("docker-compose.yml"))??;
        if !inputs::ordinary_yaml(&source) {
            return None;
        }
        let yaml = serde_yaml_ng::from_str(&source).ok()?;
        let name = Compose::from_document(&project, settings, &yaml)?.name;
        Some(Some(Self::bind(project, name)?))
    }

    fn authored(start: &Path) -> Option<Self> {
        let root = start
            .ancestors()
            .find(|root| legacy::inspect_root(root) == Some(inputs::Format::Native))?;
        let project = Project::exact(root, &root.join(".hack"))?;
        let file = inputs::Authored::select(&project, start)?;
        let doc = hack_config_compiler::read_document(file.text.as_bytes()).ok()?;
        let name = doc.get("name")?.as_str()?.to_owned();
        if !file.unchanged() {
            return None;
        }
        Self::bind(project, name)
    }

    fn bind(project: Project, name: String) -> Option<Self> {
        let dir = machine::directory(&name)?;
        for path in [&project.root, &dir] {
            if path.to_str()?.chars().any(char::is_control) {
                return None;
            }
        }
        Some(Self { project, name, dir })
    }

    fn question(&self) -> Option<String> {
        Some(format!(
            "Share {} with the native VM, including ignored files? This writes a grant for this checkout in {}.",
            serde_json::to_string(&self.project.root).ok()?,
            serde_json::to_string(&self.file()).ok()?,
        ))
    }

    fn ask(&self, signal: &AtomicUsize, current: &dyn Fn() -> bool) -> Result<Answer, ExitCode> {
        let kept = || self.file().symlink_metadata().is_ok();
        if kept() {
            return Ok(Answer::Kept);
        }
        let current = || self.project.unchanged() && current();
        if !current() || !inputs::absent(&self.file()) {
            return Ok(Answer::Unsafe);
        }
        let anchor = self.anchor();
        let Some(question) = self.question() else {
            return Ok(Answer::Unsafe);
        };
        if !confirm(signal, &question)? {
            return Ok(Answer::Declined);
        }
        // A concurrent writer owns its settings, even if it declined
        // sharing. Never read, replace or merge into that file.
        if kept() {
            return Ok(Answer::Kept);
        }
        Ok(
            match anchor.and_then(|held| self.publish(held, signal, &current)) {
                Some(()) => Answer::Granted,
                None => Answer::Unsafe,
            },
        )
    }

    fn file(&self) -> PathBuf {
        self.dir.join("settings.json")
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

    fn publish(
        &self,
        mut held: Directory,
        signal: &AtomicUsize,
        current: &dyn Fn() -> bool,
    ) -> Option<()> {
        held.check()?;
        if !current() || process::interrupted_exit(signal).is_some() {
            return None;
        }
        for part in self.dir.strip_prefix(held.path()).ok()?.components() {
            held = held.private_child(part.as_os_str().to_str()?)?;
        }
        let root = &self.project.root;
        if held.path() != self.dir
            || machine::record(root, &self.name)?.is_some()
            || !current()
            || process::interrupted_exit(signal).is_some()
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
