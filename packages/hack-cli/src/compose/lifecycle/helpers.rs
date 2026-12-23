use super::*;

fn failure(message: String) -> Error {
    Error::Reported("E_LIFECYCLE_FAILED", message)
}

impl Scope<'_> {
    pub(super) fn start_helpers(
        &self,
        verify: impl Fn() -> Result<(), Error>,
    ) -> Result<(), Error> {
        let helpers = &self.hooks.helpers;
        if !helpers.active() {
            return Ok(());
        }
        verify()?;
        let selection = self.selection;
        let original = selection
            .environment
            .lifecycle_values(self.signal)
            .ok_or_else(conflict)?;
        let mut env = original.clone();
        env.extend(self.remotes.hooks(&original, self.signal)?);
        let run = || {
            helpers
                .start(
                    &selection.project.root,
                    &env,
                    self.signal,
                    self.cmd.flag("json"),
                )
                .map_err(failure)
        };
        // Readiness can involve a long wait. Let down take the project
        // lock. The instance generation excludes any superseded start.
        self.held.ok_or_else(conflict)?.outside(&run)?;
        if selection.environment.lifecycle_values(self.signal).as_ref() != Some(&original) {
            return Err(conflict());
        }
        verify()
    }
    pub(super) fn mark_helpers_stopping(&self) -> Result<(), Error> {
        self.hooks.helpers.stopping(self.signal).map_err(failure)
    }
    // Compose ps can omit removed services. Consult the same daemon by
    // project label before releasing a helper under a surviving orphan.
    fn remaining_helper_clients(&self) -> Option<Vec<String>> {
        remaining_clients(&self.client(), self.project)
    }
    pub(super) fn release_helpers(
        &self,
        verify: impl Fn() -> Result<(), Error>,
    ) -> Result<(), Error> {
        let helpers = &self.hooks.helpers;
        if !helpers.active() {
            return Ok(());
        }
        let names = helpers.names();
        let failure = |message: String| Error::Lifecycle {
            code: "E_LIFECYCLE_FAILED",
            message,
            exit: 1,
            detail: json!({"sharedHelpers":names}),
        };
        if !names.is_empty() {
            verify()?;
            let clients = self.remaining_helper_clients();
            verify()?;
            match clients{
                Some(active) if active.is_empty()=>(),
                Some(active)=>return Err(failure(format!("Compose project {} still has containers that may run after docker compose down: {}. Stop them and run hack down again.",self.project,active.join(", ")))),
                None=>return Err(failure("Could not confirm all Compose containers stopped. The shared helpers were kept. Check Docker and run hack down again.".into())),
            }
        }
        helpers.release(self.cmd.flag("json")).map_err(failure)
    }
    pub(super) fn record_helper_session(&self) -> Result<(), Error> {
        if self.hooks.persistent() {
            self.hooks.helpers.session(self.signal).map_err(failure)?;
        }
        Ok(())
    }
}

// Both doctor and down must account for services omitted from the current file.
pub(super) fn remaining_clients(client: &Client<'_>, project: &str) -> Option<Vec<String>> {
    let label = format!("label=com.docker.compose.project={}", project);
    let mut request = client.transport()?;
    request.args([
        "ps",
        "--all",
        "--no-trunc",
        "--filter",
        &label,
        "--format",
        r#"{"name":{{json .Names}},"state":{{json .State}}}"#,
    ]);
    let mut command = Program::isolated(&request)?;
    let capture = Task::capture(&mut command, &[], client.signal, Duration::from_secs(10)).ok()?;
    if !capture.status.success() || !capture.stderr.is_empty() {
        return None;
    }
    let mut remaining = vec![];
    for line in std::str::from_utf8(&capture.stdout)
        .ok()?
        .lines()
        .filter(|s| !s.trim().is_empty())
    {
        let value = hack_config_compiler::read_document(line.as_bytes()).ok()?;
        let name = value["name"].as_str()?;
        let state = value["state"].as_str()?.to_ascii_lowercase();
        if !matches!(state.as_str(), "created" | "exited" | "dead") {
            if !crate::compose::service_name(name)
                || !state
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
            {
                return None;
            }
            remaining.push(format!("{name} ({state})"));
        }
    }
    Some(remaining)
}
