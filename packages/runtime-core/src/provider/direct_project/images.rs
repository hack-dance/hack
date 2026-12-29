//! A mutable name never identifies a direct disk. Resolve it under the native
//! image policy, import the checked archive under its immutable config digest,
//! and bind the derived bytes and the launch defaults to that import.
use super::{Candidate, CandidateError, DirectVmmRuntime, DirectVmmServiceSpec, state};
use crate::provider::{
    direct_vmm::{
        ImageStoreCli, OciImageDefaults, PlannedErofsDisk, StackImagePlan, host::guest_platform,
        image_ingest::default_store_root,
    },
    image_build::direct,
    image_ensure,
    image_platform::ImagePlatform,
    image_policy::ImagePolicy,
    registry_image,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

fn invalid() -> CandidateError {
    CandidateError::new(
        "direct_image_identity",
        "The Direct VM image differs from its verified import. No service VM was started.",
    )
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", crate::Hex(Sha256::digest(bytes)))
}

fn content_id(config: &str) -> Result<&str, CandidateError> {
    config
        .strip_prefix("sha256:")
        .filter(|value| super::hex(value, 64))
        .ok_or_else(invalid)
}

fn receipt(root: &Path, config: &str) -> Result<PathBuf, CandidateError> {
    Ok(root.join(format!("{}.json", content_id(config)?)))
}

/// Never persist the image's environment or command in the import receipt.
#[derive(Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct Projection {
    image: String,
    bytes: u64,
    sha256: String,
    defaults_sha256: String,
}

fn verify_bytes(
    store: &Path,
    path: &Path,
    expected: u64,
    hash: &str,
) -> Result<fs::Metadata, CandidateError> {
    if !path.starts_with(store) || path.canonicalize().map_err(state::io)? != path {
        return Err(invalid());
    }
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(state::io)?;
    let meta = file.metadata().map_err(state::io)?;
    if !meta.is_file() || meta.len() != expected || expected == 0 {
        return Err(invalid());
    }
    let mut sha = Sha256::new();
    let mut written = 0u64;
    let mut buf = vec![0u8; 128 * 1024];
    loop {
        let count = file.read(&mut buf).map_err(state::io)?;
        if count == 0 {
            break;
        }
        written += count as u64;
        if written > expected {
            return Err(invalid());
        }
        sha.update(&buf[..count]);
    }
    let hex = format!("{:x}", crate::Hex(sha.finalize()));
    if written != expected || hash.strip_prefix("sha256:").unwrap_or(hash) != hex {
        return Err(invalid());
    }
    Ok(meta)
}

// Check independent read-only blobs with at most two readers. Imports and
// receipt publication still hold the existing store lock. Start the larger
// disks first without changing the order of the guest devices in the plan.
fn verify_disks(store: &Path, disks: &[PlannedErofsDisk]) -> Result<(), CandidateError> {
    let mut pending: Vec<_> = disks.iter().collect();
    pending.sort_unstable_by_key(|disk| std::cmp::Reverse(disk.erofs_bytes));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let read = || {
        let mut checked = Vec::new();
        while let Some(disk) = pending.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
        {
            let path = Path::new(&disk.path);
            let original = verify_bytes(store, path, disk.erofs_bytes, &disk.erofs_sha256)?;
            checked.push((path, original));
        }
        Ok::<_, CandidateError>(checked)
    };
    let checked = if disks.len() < 2 {
        read()?
    } else {
        std::thread::scope(|scope| {
            let Ok(worker) = std::thread::Builder::new().spawn_scoped(scope, read) else {
                // No worker started. All entries are still in the queue.
                return read();
            };
            let local = read();
            let remote = worker.join().map_err(|_| invalid())?;
            let mut checked = local?;
            checked.extend(remote?);
            Ok(checked)
        })?
    };
    // A path read by the first finisher can change while its peer is busy.
    for (path, original) in checked {
        unchanged(path, &original)?;
    }
    Ok(())
}

fn unchanged(path: &Path, original: &fs::Metadata) -> Result<(), CandidateError> {
    use std::os::unix::fs::MetadataExt;
    let stamp = |m: &fs::Metadata| {
        (
            m.dev(),
            m.ino(),
            m.len(),
            m.ctime(),
            m.ctime_nsec(),
            m.mtime(),
            m.mtime_nsec(),
        )
    };
    let current = path.symlink_metadata().map_err(state::io)?;
    if !current.is_file()
        || stamp(&current) != stamp(original)
        || path.canonicalize().map_err(state::io)? != path
    {
        return Err(invalid());
    }
    Ok(())
}

fn projections(
    store: &Path,
    refs: &[String],
    plan: &StackImagePlan,
    guest: ImagePlatform,
) -> Result<Vec<Projection>, CandidateError> {
    if plan.block_size != "4k"
        || refs.len() != plan.images.len()
        || plan.disks.len() > refs.len()
        || plan.disks.len() != plan.unique_layer_count
    {
        return Err(invalid());
    }
    let mut disks = BTreeMap::new();
    for disk in &plan.disks {
        if !disk.read_only
            || disk.format != "raw"
            || disks.insert(&disk.guest_device, disk).is_some()
        {
            return Err(invalid());
        }
    }
    verify_disks(store, &plan.disks)?;
    let mut used = BTreeSet::new();
    let mut verified = Vec::new();
    for (reference, image) in refs.iter().zip(&plan.images) {
        let [device] = image.erofs_devices.as_slice() else {
            return Err(invalid());
        };
        let disk = disks.get(device).ok_or_else(invalid)?;
        used.insert(device);
        // The config digest already names one platform. Recheck the store's own
        // record so another CPU's rootfs can never reach this guest.
        if reference != &image.image_ref
            || !image
                .platform
                .as_deref()
                .is_some_and(|name| guest.matches_name(name))
        {
            return Err(invalid());
        }
        let defaults = image.defaults.as_ref().ok_or_else(invalid)?;
        verified.push(Projection {
            image: reference.clone(),
            bytes: disk.erofs_bytes,
            sha256: disk.erofs_sha256.clone(),
            defaults_sha256: digest(&serde_json::to_vec(defaults).map_err(|_| invalid())?),
        });
    }
    if used.len() != disks.len() {
        return Err(invalid());
    }
    Ok(verified)
}

/// A registry or build receipt alone does not imply a derived image is
/// still cached. The full launch plan must still verify every disk byte.
fn cached(
    proofs: &Path,
    store: &Path,
    binary: &ImageStoreCli,
    config: &str,
) -> Result<bool, CandidateError> {
    let path = receipt(proofs, config)?;
    crate::reject_aliased_state(proofs)?;
    if !proof_exists(&path)? {
        return Ok(false);
    }
    state::check_private_directory(proofs)?;
    let saved: Projection = state::read_bounded(&path, 1024)?;
    if saved.image != config
        || saved.bytes == 0
        || !super::hex(&saved.defaults_sha256, 64)
        || !super::hex(
            saved
                .sha256
                .strip_prefix("sha256:")
                .unwrap_or(&saved.sha256),
            64,
        )
    {
        return Err(invalid());
    }
    crate::reject_aliased_state(store)?;
    if !store.try_exists().map_err(state::io)? {
        return Ok(false);
    }
    state::check_private_directory(store)?;
    binary
        .direct_image_present(store, config)
        .map_err(|_| invalid())
}

pub(in crate::provider) fn projection_present(
    candidate: &Candidate,
    runtime: &DirectVmmRuntime,
    config: &str,
) -> Result<bool, CandidateError> {
    cached(
        &candidate.state_root.join("artifacts/direct-images"),
        &default_store_root(candidate),
        runtime.image_store(),
        config,
    )
}

fn proof_exists(path: &Path) -> Result<bool, CandidateError> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        _ => Err(invalid()),
    }
}

/// Repairing a missing disk must preserve any surviving private proof.
/// Both import paths hold the same proof directory lock here.
fn record(path: &Path, checked: &Projection) -> Result<(), CandidateError> {
    if !proof_exists(path)? {
        return state::write(path, checked);
    }
    if state::read_bounded::<Projection>(path, 1024)? != *checked {
        return Err(invalid());
    }
    Ok(())
}

/// A successful solve alone is insufficient. Match the guest metadata
/// against the independent archive reader before trusting the projection.
pub(in crate::provider) fn import_build(
    candidate: &Candidate,
    runtime: &DirectVmmRuntime,
    archive: &Path,
    id: &str,
    manifest: &str,
) -> Result<(), CandidateError> {
    let store = default_store_root(candidate);
    let proofs = candidate.state_root.join("artifacts/direct-images");
    state::private_directory(&store)?;
    state::private_directory(&proofs)?;
    let path = receipt(&proofs, id)?;
    let _lock = state::Lock::acquire_until(
        &proofs,
        std::time::Instant::now() + std::time::Duration::from_secs(60),
    )?;
    let binary = runtime.image_store();
    let imported = binary
        .ingest_build(&store, archive, id, manifest)
        .map_err(|_| invalid())?;
    if imported["config_digest"] != id
        || imported["manifest_digest"] != manifest
        || imported["image_ref"] != id
        || !imported["platform"]
            .as_str()
            .is_some_and(|name| ImagePlatform::LinuxArm64.matches_name(name))
    {
        return Err(invalid());
    }
    let selected = [id.to_owned()];
    let plan = binary.plan_stack(&store, &selected)?;
    let checked = projections(&store, &selected, &plan, ImagePlatform::LinuxArm64)?;
    record(&path, &checked[0])
}

/// The official Redis entrypoint normally drops from root to the image's
/// redis account. We never run that root phase. Under the generic nobody
/// account PING succeeds but SAVE and shutdown fail on image-owned /data.
/// Never reinterpret mounted data, explicit users or a custom process.
fn stock_redis_user(
    service: &DirectVmmServiceSpec,
    reference: &str,
    defaults: &OciImageDefaults,
) -> bool {
    reference.split([':', '@']).next() == Some("docker.io/library/redis")
        && service.user.is_none()
        && service.mounts.is_empty()
        && service.workdir.is_empty()
        && service.argv.is_empty()
        && service.entrypoint.is_none()
        && service.command.is_none()
        && defaults.user.as_deref().is_none_or(str::is_empty)
        && defaults.working_dir.as_deref() == Some("/data")
        && defaults.entrypoint == ["docker-entrypoint.sh"]
        && defaults.cmd == ["redis-server"]
}

pub(super) fn prepare(
    candidate: &Candidate,
    runtime: &DirectVmmRuntime,
    services: &mut [DirectVmmServiceSpec],
    policy: &ImagePolicy,
    built: &direct::Resolved,
    live: bool,
) -> Result<StackImagePlan, CandidateError> {
    let guest = guest_platform()?;
    let mut refs = Vec::new();
    let mut pinned = BTreeMap::new();
    for service in services.iter() {
        if let Some(id) = built.image(&service.id) {
            if service.image_ref != direct::PLACEHOLDER {
                return Err(invalid());
            }
            refs.push(id.to_owned());
            pinned.insert(id.to_owned(), id.to_owned());
            continue;
        }
        let admitted = registry_image::admit(&service.image_ref, policy)?;
        if admitted.kind == "image_id" {
            return Err(CandidateError::new(
                "direct_local_id",
                "A guest-local image cannot be imported into a direct VM.",
            ));
        }
        refs.push(admitted.reference);
    }
    let store = default_store_root(candidate);
    let proofs = candidate.state_root.join("artifacts/direct-images");
    state::private_directory(&store)?;
    state::private_directory(&proofs)?;
    for reference in &refs {
        if pinned.contains_key(reference) {
            continue;
        }
        let binary = runtime.image_store().clone();
        let root = store.clone();
        let imports = proofs.clone();
        let config = image_ensure::direct_image(
            candidate,
            reference,
            policy,
            guest,
            |id| cached(&proofs, &store, runtime.image_store(), id),
            Box::new(move |archive, id| {
                let path = receipt(&imports, id)?;
                let _lock = state::Lock::acquire_until(
                    &imports,
                    std::time::Instant::now() + std::time::Duration::from_secs(60),
                )?;
                if cached(&imports, &root, &binary, id)? {
                    return Ok(());
                }
                // Never repair disks underneath a running VM.
                if live {
                    return Err(invalid());
                }
                binary.ingest_oci_archive_squashed(&root, archive, id, guest.name())?;
                let selected = [id.to_owned()];
                let plan = binary.plan_stack(&root, &selected)?;
                let checked = projections(&root, &selected, &plan, guest)?;
                record(&path, &checked[0])
            }),
        )?;
        pinned.insert(reference.clone(), config);
    }
    let images: Vec<_> = pinned
        .values()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let plan = runtime.image_store().plan_stack(&store, &images)?;
    for checked in projections(&store, &images, &plan, guest)? {
        let original: Projection = state::read(&receipt(&proofs, &checked.image)?)?;
        if original != checked {
            return Err(invalid());
        }
    }
    let defaults: BTreeMap<_, _> = plan
        .images
        .iter()
        .filter_map(|image| Some((&image.image_ref, image.defaults.as_ref()?)))
        .collect();
    for (service, reference) in services.iter_mut().zip(refs) {
        let id = &pinned[&reference];
        if stock_redis_user(service, &reference, defaults.get(id).ok_or_else(invalid)?) {
            service.user = Some("redis".into());
        }
        service.image_ref.clone_from(id);
    }
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn disk_verification_checks_each_digest_and_keeps_plan_order() {
        let root =
            crate::private_test_root(&std::env::temp_dir().canonicalize().unwrap(), "disk-order");
        let mut disks = Vec::new();
        for (index, size) in [17, 260_003, 131_073].into_iter().enumerate() {
            let id = index.to_string();
            let path = root.join(&id);
            let bytes = vec![index as u8; size];
            fs::write(&path, &bytes).unwrap();
            disks.push(PlannedErofsDisk {
                id,
                path: path.to_str().unwrap().to_owned(),
                erofs_sha256: format!("sha256:{}", digest(&bytes)),
                erofs_bytes: size as u64,
                format: "raw".into(),
                read_only: true,
                guest_device: format!("vd{index}"),
                diff_id: String::new(),
            });
        }
        let original = disks.clone();
        for count in 1..=disks.len() {
            verify_disks(&root, &disks[..count]).unwrap();
            assert_eq!(disks, original);
            for index in 0..count {
                disks[index].erofs_sha256 = "a".repeat(64);
                assert!(verify_disks(&root, &disks[..count]).is_err());
                disks[index] = original[index].clone();
            }
        }
        let first = &disks[0];
        let path = Path::new(&first.path);
        let prior = verify_bytes(&root, path, first.erofs_bytes, &first.erofs_sha256).unwrap();
        let other = root.join("replacement");
        fs::copy(path, &other).unwrap();
        fs::rename(&other, path).unwrap();
        assert!(unchanged(path, &prior).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_the_verified_unmounted_stock_redis_process_uses_the_image_account() {
        let spec = |patch: serde_json::Value| {
            let mut value = serde_json::json!({"id":"cache","image_ref":"redis:8-alpine"});
            value
                .as_object_mut()
                .unwrap()
                .extend(patch.as_object().unwrap().clone());
            serde_json::from_value::<DirectVmmServiceSpec>(value).unwrap()
        };
        let mut defaults = OciImageDefaults {
            working_dir: Some("/data".into()),
            entrypoint: vec!["docker-entrypoint.sh".into()],
            cmd: vec!["redis-server".into()],
            ..Default::default()
        };
        let service = spec(serde_json::json!({}));
        let official = "docker.io/library/redis:8-alpine";
        assert!(stock_redis_user(&service, official, &defaults));
        assert!(stock_redis_user(
            &service,
            &format!("docker.io/library/redis@sha256:{}", "a".repeat(64)),
            &defaults
        ));
        for name in [
            "docker.io/library/redis-tools:8",
            "example.org/library/redis:8",
            "docker.io/other/redis:8",
            "sha256:built",
        ] {
            assert!(!stock_redis_user(&service, name, &defaults));
        }
        for change in [
            serde_json::json!({"user":"1000"}),
            serde_json::json!({"user":"root"}),
            serde_json::json!({"workdir":"/tmp"}),
            serde_json::json!({"entrypoint":[]}),
            serde_json::json!({"command":["redis-cli"]}),
            serde_json::json!({"argv":["redis-server"]}),
            serde_json::json!({"mounts":[{"source":"/mnt/shares/h0","target":"/data"}]}),
        ] {
            assert!(!stock_redis_user(&spec(change), official, &defaults));
        }
        defaults.user = Some("1001".into());
        assert!(!stock_redis_user(&service, official, &defaults));
        defaults.user = None;
        defaults.entrypoint.clear();
        assert!(!stock_redis_user(&service, official, &defaults));
    }

    #[test]
    fn cold_cache_repairs_only_missing_projections_and_preserves_surviving_proofs() {
        let root =
            crate::private_test_root(&std::env::temp_dir().canonicalize().unwrap(), "projection");
        let proofs = root.join("proofs");
        let store = root.join("store");
        let script = root.join("inspect");
        let binary = ImageStoreCli::from_binary(script.clone());
        let config = format!("sha256:{}", "d".repeat(64));
        let path = receipt(&proofs, &config).unwrap();
        let probe = || cached(&proofs, &store, &binary, &config);
        assert!(!probe().unwrap());
        assert!(!proofs.exists());
        state::private_directory(&proofs).unwrap();
        let mut saved = Projection {
            image: config.clone(),
            bytes: 4096,
            sha256: format!("sha256:{}", "b".repeat(64)),
            defaults_sha256: "c".repeat(64),
        };
        record(&path, &saved).unwrap();
        assert!(!probe().unwrap());
        assert!(!store.exists());
        state::private_directory(&store).unwrap();
        assert!(probe().is_err());
        let inspect = |reply: &str| {
            fs::write(&script, format!(
                "#!/bin/sh\n[ \"$1 $2 $4 $5 $6\" = 'inspect --store --direct-image {config} --json' ] || exit 1\nprintf '%s\\n' '{reply}'\n"
            )).unwrap();
            fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        };
        inspect(r#"{"present":false}"#);
        assert!(!probe().unwrap());
        inspect(r#"{"present":false,"error":"unknown"}"#);
        assert!(probe().is_err());
        inspect(r#"{"present":true}"#);
        assert!(probe().unwrap());
        let original = fs::read(&path).unwrap();
        saved.bytes += 1;
        assert!(record(&path, &saved).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        saved.image = format!("sha256:{}", "a".repeat(64));
        state::write(&path, &saved).unwrap();
        assert!(probe().is_err());
        fs::write(&path, b"{").unwrap();
        assert!(probe().is_err());
        fs::remove_file(&path).unwrap();
        symlink(root.join("absent"), &path).unwrap();
        assert!(probe().is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
