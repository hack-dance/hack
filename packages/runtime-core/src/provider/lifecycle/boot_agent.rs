//! Bind one admitted boot to the audited machine bytes and current guest agent.
//! A saved agent from another version is evidence to check, never a launch target.
use super::backend::hack_vmm_cli::resolve_agent_binary;
use super::{Owner, root};
use crate::provider::{artifact::retained_vmm, config_audit, state, vm_backend::HackVmmBackend};
use crate::{Candidate, CandidateError};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub(super) struct BootAgent {
    pub path: String,
    pub sha256: String,
    pub machine_sha256: String,
}

fn invalid() -> CandidateError {
    CandidateError::new(
        "unaudited_provider_config",
        "Cannot verify the saved machine and current guest agent for this boot.",
    )
}

pub(in crate::provider) fn current(
    candidate: &Candidate,
    vmm: &Path,
) -> Result<(PathBuf, String), CandidateError> {
    let agent = resolve_agent_binary(candidate, vmm).ok_or_else(invalid)?;
    let digest = retained_vmm::current_agent(candidate, vmm, &agent).ok_or_else(invalid)?;
    Ok((agent, digest))
}

pub(super) fn for_create(candidate: &Candidate, vmm: &Path) -> Result<PathBuf, CandidateError> {
    let (agent, _) = current(candidate, vmm)?;
    retained_vmm::creation_agent(candidate, &agent).ok_or_else(invalid)
}

pub(super) fn verify(candidate: &Candidate, owner: &Owner) -> Result<BootAgent, CandidateError> {
    let machine = config_audit::hack_vmm_machine_path(candidate, &owner.machine);
    crate::reject_aliased_state(machine.parent().ok_or_else(invalid)?)?;
    let bytes = state::private_receipt_bytes(&machine)?;
    let raw = retained_vmm::parse(&bytes).ok_or_else(invalid)?;
    let data = owner.real_data_dir(candidate)?;
    if bytes.len() > 65536
        || owner.checkout != candidate.checkout
        || raw["name"] != owner.machine
        || raw["labels"] != json!({"hack-local.owner":owner.token})
        || raw["rootfs"] != json!(root(candidate).join("rootfs"))
        || raw["storage_disk"] != json!(data.join("storage.raw"))
        || raw["overlay_disk"] != json!(data.join("overlay.raw"))
    {
        return Err(invalid());
    }
    // The disposable prepared-base verifier has no engine share or Docker socket.
    if owner.phase != "verifying" {
        config_audit::verify_value(
            candidate,
            owner,
            &config_audit::normalize_hack_vmm_record(&raw)?,
        )?;
    }
    let saved = Path::new(raw["agent"].as_str().ok_or_else(invalid)?);
    let backend = HackVmmBackend::resolve(candidate)?;
    let (current, sha256) = current(candidate, backend.binary())?;
    if saved.as_os_str() != current.as_os_str() {
        retained_vmm::agent_digest(candidate, saved).ok_or_else(invalid)?;
    }
    Ok(BootAgent {
        path: current.to_str().ok_or_else(invalid)?.to_owned(),
        sha256,
        machine_sha256: format!("{:x}", crate::Hex(Sha256::digest(&bytes))),
    })
}
