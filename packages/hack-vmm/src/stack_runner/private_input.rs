//! The installed CLI can deliver service credentials. Never create a request
//! file or a replayable launch record for those stacks. Shutdown still needs
//! the admitted dependency order and stop signals after an interrupted boot.
use super::{
    MAX_PERSISTED_JSON_BYTES, StackManifest, VmmError, load_admitted_manifest,
    write_admitted_manifest,
};
use std::{io::Read, path::Path};

const PREFIX: &str = "stdin-v1:";

fn invalid() -> VmmError {
    VmmError::invalid_input(
        "manifest",
        "missing, invalid or changed private stack input; supply the same reviewed configuration",
    )
}

pub(super) fn read(reader: impl Read, dir: &Path) -> Result<StackManifest, VmmError> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_PERSISTED_JSON_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid())?;
    if bytes.len() as u64 > MAX_PERSISTED_JSON_BYTES {
        return Err(invalid());
    }
    let manifest: StackManifest = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    // Owner tokens are installed into a different kind of rootfs. The
    // project frontend always uses the attested guest without a token.
    if manifest.owner_token.is_some() {
        return Err(invalid());
    }
    manifest.validate(dir).map_err(|_| invalid())?;
    Ok(manifest)
}

/// Bind the public command and health probe without copying them to disk.
/// No service environment value (or hash of a value) enters this record.
/// An explicit restart may refresh the environment under the same plan.
fn stop_record(manifest: &StackManifest) -> Result<StackManifest, VmmError> {
    let mut record = manifest.clone();
    for service in &mut record.services {
        // Preserve the exact pre-health-timing 3-element tuple hash when `health_timing` is
        // absent so existing admitted private stacks can still restart seamlessly after upgrade.
        let commands = if let Some(ref timing) = service.health_timing {
            serde_json::to_vec(&(
                &service.argv,
                &service.health_exec_argv,
                &service.health_http_path,
                timing,
            ))
        } else {
            serde_json::to_vec(&(
                &service.argv,
                &service.health_exec_argv,
                &service.health_http_path,
            ))
        }
        .map_err(|_| invalid())?;
        service.argv = vec![crate::initramfs::sha256_hex(&commands)];
        service.health_exec_argv = None;
        service.health_http_path = None;
        service.health_timing = None;
        service.env.clear();
    }
    Ok(record)
}

pub(super) fn persist(dir: &Path, manifest: &StackManifest) -> Result<String, VmmError> {
    let digest = write_admitted_manifest(dir, &stop_record(manifest)?)?;
    Ok(format!("{PREFIX}{digest}"))
}

pub(super) fn stop_plan(dir: &Path, digest: Option<&str>) -> Result<StackManifest, VmmError> {
    load_admitted_manifest(dir, digest.map(|s| s.strip_prefix(PREFIX).unwrap_or(s)))
}

pub(super) fn restart_plan(
    dir: &Path,
    digest: Option<&str>,
    input: Option<StackManifest>,
) -> Result<StackManifest, VmmError> {
    match (digest.and_then(|d| d.strip_prefix(PREFIX)), input) {
        (None, None) => load_admitted_manifest(dir, digest),
        (Some(sha), Some(request)) => {
            let admitted = load_admitted_manifest(dir, Some(sha))?;
            if admitted != stop_record(&request)? {
                return Err(invalid());
            }
            Ok(request)
        }
        _ => Err(invalid()),
    }
}
