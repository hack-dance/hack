//! The installed CLI can deliver service credentials. Never create a request
//! file or a replayable launch record for those stacks. Shutdown still needs
//! the admitted dependency order and stop signals after an interrupted boot.
use super::{
    MAX_PERSISTED_JSON_BYTES, StackManifest, VmmError, load_admitted_manifest,
    write_admitted_manifest,
};
use std::{io::Read, path::Path};

const PREFIX: &str = "stdin-v1:";

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Exec {
    boot: String,
    argv: Vec<String>,
    env: Vec<String>,
    workdir: Option<String>,
}

pub(super) fn exec_request(
    mut options: super::StackExecOptions,
    reader: impl Read,
) -> Result<(super::StackExecOptions, String), VmmError> {
    let refused = || VmmError::invalid_input("request", "invalid private exec request");
    super::validate_absolute_host_path("state_dir", &options.state_dir)?;
    super::validate_service_id(&options.service)?;
    let mut bytes = Vec::new();
    const LIMIT: u64 = 256 * 1024;
    reader
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| refused())?;
    if bytes.len() as u64 > LIMIT {
        return Err(refused());
    }
    let req: Exec = serde_json::from_slice(&bytes).map_err(|_| refused())?;
    if req.boot.is_empty() || req.boot.len() > 64 || req.env.len() > super::MAX_SERVICE_ENV {
        return Err(refused());
    }
    options.argv = req.argv;
    options.env = req.env;
    options.workdir = match req.workdir {
        Some(path) => path,
        None => {
            let state = super::require_live_stack_state(&options.state_dir)?;
            let digest = state
                .admitted_manifest_sha256
                .as_deref()
                .filter(|d| d.starts_with(PREFIX))
                .ok_or_else(refused)?;
            let plan = stop_plan(&options.state_dir, Some(digest))?;
            plan.services
                .into_iter()
                .find(|s| s.id == options.service)
                .ok_or_else(refused)?
                .workdir
        }
    };
    super::validate_exec(&options).map_err(|_| refused())?;
    Ok((options, req.boot))
}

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
    // The worker chose its watched shares at boot. An in-place restart cannot change them,
    // and a VM admitted before this field existed must still restart after an upgrade.
    for share in &mut record.shares {
        share.hot_reload_root = None;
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
