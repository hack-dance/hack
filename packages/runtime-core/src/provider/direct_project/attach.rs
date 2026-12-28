//! Authorize the stream against the existing immutable checkout mapping.
//! Retain the operation lease only through submission, never for a shell's
//! lifetime. A separate down or restart can then terminate the connection.
use super::{
    Access, Candidate, CandidateError, DirectVmmRuntime, Enrollment, Phase, Request, changed,
    invalid, stack,
};
use crate::provider::direct_vmm::project_stack_dir;
use std::path::{Path, PathBuf};

/// Pinned project, stack and boot for a single submission.
pub struct Admission {
    project: Enrollment,
    path: PathBuf,
    boot: String,
    service: String,
}
impl Admission {
    /// Directory validated against the selected project and recorded owner.
    pub fn path(&self) -> &Path {
        &self.path
    }
    /// Stable stack name.
    pub fn id(&self) -> &str {
        &self.project.id
    }
    /// Guest identity recorded by the original launch.
    pub fn boot(&self) -> &str {
        &self.boot
    }
    /// Selected service from the recorded service set.
    pub fn service(&self) -> &str {
        &self.service
    }
}

/// A caller must confirm fresh settings *after* negotiating the stream. No
/// launch payload belongs in the admission request.
pub fn admit(candidate: &Candidate, req: &Request) -> Result<Admission, CandidateError> {
    let service = req.service.clone().ok_or_else(invalid)?;
    let boot = req.boot.clone().ok_or_else(changed)?;
    if req.input.is_some()
        || req.argv.is_some()
        || req.workdir.is_some()
        || req.tail.is_some()
        || !req.environment.is_empty()
    {
        return Err(invalid());
    }
    #[cfg(feature = "native-config-plan")]
    if req.authored.is_some() {
        return Err(invalid());
    }
    let project = Enrollment::open(candidate, &req.scope, Access::Existing)?;
    if project.owner.phase != Phase::Running
        || project.owner.run.as_ref() != Some(&req.scope.run)
        || project.owner.boot.as_ref() != Some(&boot)
        || !project.owner.services.contains(&service)
    {
        return Err(changed());
    }
    let runtime = DirectVmmRuntime::resolve(candidate)?;
    if !stack::status(candidate, &runtime, &project)?.ready() {
        return Err(changed());
    }
    let path = project_stack_dir(candidate, &project.id)?;
    Ok(Admission {
        project,
        path,
        boot,
        service,
    })
}
