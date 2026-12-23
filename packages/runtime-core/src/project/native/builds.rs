//! Eligibility for a Dockerfile declared by the selected authored workload.
//! The compiler normalizes these paths. Filesystem containment, ignore
//! rules and context limits belong to the OCI builder.
use super::{CandidateError, Workload, refused};
use hack_config_compiler::{acquisition::PullPolicy, model::Build};

pub(crate) struct DirectBuild {
    pub source: Build,
    pub force: bool,
}

/// Only a named project subdirectory can exclude the checkout's own
/// environment and run records independently of Docker ignore rules.
pub fn supported(source: &Build) -> bool {
    let Some(first) = source.context.split('/').next() else {
        return false;
    };
    !first.is_empty()
        && first.is_ascii()
        && !first.starts_with('.')
        && [source.context.as_str(), source.dockerfile.as_str()]
            .iter()
            .all(|path| {
                !path.contains(['\\', ':', '\0', '\n', '\r'])
                    && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
            })
}

pub(super) fn take(value: &mut Workload) -> Result<Option<DirectBuild>, CandidateError> {
    let Some(source) = value.build.take() else {
        return Ok(None);
    };
    if !supported(&source) || value.image.is_some() {
        return Err(refused());
    }
    let force = match value.pull_policy.take() {
        None => false,
        Some(PullPolicy::Build) => true,
        Some(_) => return Err(refused()),
    };
    Ok(Some(DirectBuild { source, force }))
}
