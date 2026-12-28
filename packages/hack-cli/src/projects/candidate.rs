//! A named preview listing chooses its engine before opening either
//! registry for observation. Never use the caller's cwd for this choice.
use crate::{
    cli::Invocation,
    compose::Compose,
    config::{self, Engine},
    inputs::{Authored, Format},
    project::{self, Project, registry},
    standard::{Refusal, candidate},
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::Path;

#[derive(PartialEq)]
struct Input {
    project: Project,
    format: Format,
    doc: Value,
    configured: Option<Engine>,
    compose_digest: Option<[u8; 32]>,
}

impl Input {
    fn read(cmd: &Invocation) -> Option<Self> {
        let project = Project::select_direct(cmd)?;
        let root = &project.root;
        let format = config::legacy::inspect_root(root)?;
        let doc = match format {
            Format::Legacy => Compose::settings(&project, root)?,
            Format::Native => {
                let input = Authored::select(&project, root)?;
                let doc = hack_config_compiler::read_document(input.text.as_bytes()).ok()?;
                doc.as_object()?;
                input.unchanged().then_some(doc)?
            }
            Format::Conflict => return None,
        };
        let configured = config::configured_engine(Some(&doc))?;
        // Only automatic legacy selection depends on the Compose model.
        // Its name and volumes can change while the daemon is replying.
        let compose_digest = if format == Format::Legacy && configured.is_none() {
            let model = crate::inputs::document(&project.dir.join("docker-compose.yml"))??;
            Some(Sha256::digest(model.as_bytes()).into())
        } else {
            None
        };
        project.unchanged().then_some(Self {
            project,
            format,
            doc,
            configured,
            compose_digest,
        })
    }
}

pub(super) struct Named {
    input: Input,
    pub engine: Engine,
}

impl Named {
    pub fn select(cmd: &Invocation) -> Option<Result<Option<Self>, Refusal>> {
        if let Err(problem) = Project::select(cmd) {
            // Leave absent and redacted selectors to the listing. Ambiguous
            // registrations require the cross-home resolver before any query.
            project::unknown_selection(problem, cmd.value("project")?)?;
            return Some(Ok(None));
        }
        let input = Input::read(cmd)?;
        let engine = match (input.configured, input.format) {
            (Some(engine), _) => engine,
            (None, Format::Legacy) => match candidate::has_compose_data(cmd, &input.project)? {
                Ok(true) => Engine::Compose,
                Ok(false) => Engine::Native,
                Err(error) => return Some(Err(error)),
            },
            (None, Format::Native) => {
                config::selected_engine(Some((&input.doc, &input.project.root)))?
            }
            (None, Format::Conflict) => return None,
        };
        Some(Ok(Some(Self { input, engine })))
    }

    // A registration in only the other home needs the cross-home listing
    // owner. Do not send a request to the wrong daemon first.
    pub fn registered(&self, data: &Value, filter: &str) -> bool {
        let mut entries = registry::entries(data)
            .filter(|(_, name)| project::slug(name).as_deref() == Some(filter));
        let Some((row, _)) = entries.next() else {
            return false;
        };
        entries.next().is_none()
            && row["repoRoot"].as_str().map(Path::new) == Some(&self.input.project.root)
            && row["projectDir"].as_str().map(Path::new) == Some(&self.input.project.dir)
    }

    // Compare both registrations, the exact files and the setting without
    // repeating inventory or switching engines after daemon contact.
    pub fn current(&self, cmd: &Invocation) -> bool {
        Input::read(cmd).as_ref() == Some(&self.input)
    }
}
