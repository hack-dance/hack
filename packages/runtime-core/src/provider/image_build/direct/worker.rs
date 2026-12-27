//! One build, one private root, one foreground VM. No persistent data,
//! provider sockets, inherited credentials, or live host source mounts.
use super::super::{
    context::snapshot::{Snapshot, Stopped},
    image_id, stage_dockerfile, write_private,
};
use super::{Batch, BuildBase, Inputs, invalid};
use crate::{
    CandidateError,
    provider::{
        artifact, build_policy,
        direct_project::images,
        image_ensure,
        image_platform::{ImagePlatform, PlatformPolicy},
        lifecycle, process,
        setup::oci_builder,
        state,
        vm_backend::{VmBackend, VmLaunchRequest},
    },
};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::Read,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Instant,
};

const MAX_ARCHIVE: u64 = 512 * 1024 * 1024;
const MAX_BASES: u64 = 1024 * 1024 * 1024;

fn failed() -> CandidateError {
    CandidateError::new(
        "direct_build_failed",
        "The isolated Dockerfile build did not complete. Check the target, local context, offline RUN steps and build limits. No service VM was started.",
    )
}

struct Scratch {
    path: PathBuf,
    directory: File,
}

impl Scratch {
    fn create(parent: &Path) -> Result<Self, CandidateError> {
        state::check_private_directory(parent)?;
        let path = parent.join(format!("worker-{}", state::scratch_id()?));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(state::io)?;
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
            .open(&path)
            .map_err(state::io)?;
        Ok(Self { path, directory })
    }

    fn check(&self) -> Result<(), CandidateError> {
        state::check_private_directory(&self.path)?;
        let held = self.directory.metadata().map_err(state::io)?;
        let named = self.path.symlink_metadata().map_err(state::io)?;
        if !named.is_dir() || held.dev() != named.dev() || held.ino() != named.ino() {
            return Err(invalid());
        }
        Ok(())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if self.check().is_ok() {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

fn stage_root(batch: &Batch<'_>, root: &Path) -> Result<(), CandidateError> {
    for dir in [
        "bin", "dev", "etc", "mnt", "proc", "sys", "tmp", "var/lib", "root", "run", "sbin", "work",
        "out", "input",
    ] {
        state::private_directory(&root.join(dir))?;
    }
    for (file, bytes) in [
        ("passwd", "root:x:0:0:root:/root:/bin/sh\n"),
        ("group", "root:x:0:\n"),
        ("hosts", "127.0.0.1 localhost\n"),
        ("resolv.conf", ""),
    ] {
        write_private(&root.join("etc").join(file), bytes.as_bytes())?;
    }
    let (agent, digest) =
        lifecycle::current_boot_agent(batch.candidate, batch.runtime.vmm().binary())?;
    let init = root.join("init");
    let mut source = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(agent)
        .map_err(state::io)?
        .take(128 * 1024 * 1024 + 1);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&init)
        .map_err(state::io)?;
    std::io::copy(&mut source, &mut file).map_err(state::io)?;
    if artifact::digest(&init)? != digest {
        return Err(invalid());
    }
    file.set_permissions(fs::Permissions::from_mode(0o700))
        .map_err(state::io)?;
    oci_builder::stage(batch.candidate, &root.join("bin"))
}

fn stage_sources(
    batch: &Batch<'_>,
    inputs: &Inputs,
    bases: &BTreeMap<String, BuildBase>,
    dir: &Path,
) -> Result<(), CandidateError> {
    let mut identities = Vec::new();
    let mut plan = format!("target\t{}\n", inputs.target.as_deref().unwrap_or(""));
    let mut bytes = 0_u64;
    for (i, base) in inputs.images.iter().enumerate() {
        let name = &base.context_name;
        let selected = bases.get(name).ok_or_else(invalid)?;
        let pin = &selected.pinned_reference;
        let proof = image_ensure::recorded_proof(batch.candidate, pin, PlatformPolicy::Native)?
            .ok_or_else(invalid)?;
        let layout = proof.layout(selected, batch.policy.archive_limit)?;
        bytes = bytes
            .checked_add(layout.bytes)
            .filter(|v| *v <= MAX_BASES)
            .ok_or_else(failed)?;
        // BuildKit names a local layout with the *context's* familiar
        // repository and optional tag, then the new layout manifest digest.
        let mut source = base.reference.clone();
        if source.tag.as_deref() == Some("latest") && !name.contains(":latest") {
            source.tag = None;
        }
        source.digest = Some(layout.digest.clone());
        identities.push(source.canonical());
        plan.push_str(&format!("{name}\t{}\n", layout.digest));
        let destination = dir.join(format!("b{i}"));
        let expected = selected.image_id.clone();
        let actual = image_ensure::direct_image(
            batch.candidate,
            pin,
            &batch.policy,
            ImagePlatform::LinuxArm64,
            |_| Ok(false),
            Box::new(move |archive, config| {
                if config != expected {
                    return Err(invalid());
                }
                layout.stage(archive, &destination)
            }),
        )?;
        if actual != selected.image_id {
            return Err(invalid());
        }
    }
    write_private(&dir.join("plan"), plan.as_bytes())?;
    state::write(
        &dir.join("policy.json"),
        &build_policy::local_layouts(&identities)?,
    )
}

fn worker_config(root: &Path) -> serde_json::Value {
    // The pinned libkrun starts with VsockConfig::Disabled. Leave the
    // device absent. Even an explicit zero-feature vsock would add one.
    json!({
        "root_dir": root, "initial_vcpus": 2, "max_vcpus": 2,
        "initial_memory_mib": 2048, "max_memory_mib": 2048,
        "tsi_features": 0, "disable_implicit_init": true,
        "agent_launch": {"exec_path":"/init","argv":["--oci-build"],
            "env":["PATH=/bin:/sbin","HACK_VM_OCI_WORKER=1"],"workdir":"/"}
    })
}

fn launch(batch: &Batch<'_>, scratch: &Scratch, root: &Path) -> Result<(), CandidateError> {
    let config = scratch.path.join("vm.json");
    state::write(&config, &worker_config(root))?;
    scratch.check()?;
    let timeout = batch
        .deadline
        .checked_duration_since(Instant::now())
        .ok_or_else(failed)?;
    let spec = batch.runtime.vmm().launch_command(&VmLaunchRequest {
        machine: "direct-oci-builder".into(),
        config_path: Some(config),
        console_log: None,
        dry_run: false,
        timeout,
    })?;
    let mut command = spec.into_clean_command();
    command.current_dir(&scratch.path);
    // A clean exit is necessary but not sufficient. The firmware can exit
    // successfully even when the agent never published a result.
    let result = process::capture(&mut command, timeout).map_err(|_| failed())?;
    if !result.status.success() {
        return Err(failed());
    }
    scratch.check()
}

#[derive(Deserialize)]
struct Descriptor {
    digest: String,
    #[serde(rename = "mediaType")]
    media: String,
    platform: Platform,
    size: u64,
}

#[derive(Deserialize)]
struct Platform {
    os: String,
    architecture: String,
    variant: Option<String>,
}

#[derive(Deserialize)]
struct Completion {
    #[serde(rename = "containerimage.config.digest")]
    config: String,
    #[serde(rename = "containerimage.digest")]
    manifest: String,
    #[serde(rename = "containerimage.descriptor")]
    descriptor: Descriptor,
}

fn completed(output: &Path) -> Result<(PathBuf, Completion), CandidateError> {
    state::check_private_directory(output)?;
    let receipt: Completion =
        state::read_bounded(&output.join("complete.json"), 64 * 1024).map_err(|_| failed())?;
    let descriptor = &receipt.descriptor;
    let archive = output.join("image.tar");
    let meta = archive.symlink_metadata().map_err(|_| failed())?;
    if !image_id(&receipt.config)
        || !image_id(&receipt.manifest)
        || receipt.config == super::PLACEHOLDER
        || descriptor.digest != receipt.manifest
        || descriptor.media != "application/vnd.oci.image.manifest.v1+json"
        || !ImagePlatform::LinuxArm64.matches(
            &descriptor.platform.os,
            &descriptor.platform.architecture,
            descriptor.platform.variant.as_deref(),
        )
        || !(1..=1024 * 1024).contains(&descriptor.size)
        || !meta.is_file()
        || meta.nlink() != 1
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.mode() & 0o077 != 0
        || !(1..=MAX_ARCHIVE).contains(&meta.len())
    {
        return Err(failed());
    }
    Ok((archive, receipt))
}

pub(super) fn build(
    batch: &Batch<'_>,
    inputs: &Inputs,
    bases: &BTreeMap<String, BuildBase>,
    parent: &Path,
) -> Result<(String, String), CandidateError> {
    let scratch = Scratch::create(parent)?;
    let root = scratch.path.join("guest");
    let dir = root.join("input");
    stage_root(batch, &root)?;
    stage_dockerfile(&dir, inputs)?;
    let snapshot = Snapshot::create(
        &inputs.context,
        &dir.join("snapshot"),
        &inputs.recorded,
        &|| (Instant::now() >= batch.deadline).then_some(Stopped::Expired),
    )?
    .map_err(|_| failed())?;
    stage_sources(batch, inputs, bases, &dir)?;
    launch(batch, &scratch, &root)?;
    drop(snapshot);
    let (archive, receipt) = completed(&root.join("out"))?;
    images::import_build(
        batch.candidate,
        batch.runtime,
        &archive,
        &receipt.config,
        &receipt.manifest,
    )?;
    Ok((receipt.config, receipt.manifest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn private_root() -> PathBuf {
        crate::private_test_root(&std::env::temp_dir().canonicalize().unwrap(), "oci-worker")
    }

    #[test]
    fn builder_omits_vsock_network_and_project_devices() {
        let config = worker_config(Path::new("/guest"));
        assert_eq!(config["tsi_features"], 0);
        assert_eq!(config["agent_launch"]["argv"], json!(["--oci-build"]));
        assert!(config.as_object().unwrap().keys().all(|name| matches!(
            name.as_str(),
            "root_dir"
                | "initial_vcpus"
                | "max_vcpus"
                | "initial_memory_mib"
                | "max_memory_mib"
                | "tsi_features"
                | "disable_implicit_init"
                | "agent_launch"
        )));
    }

    #[test]
    fn a_worker_exit_requires_a_private_bounded_arm64_export_and_matching_completion() {
        let dir = private_root();
        let archive = dir.join("image.tar");
        let receipt = dir.join("complete.json");
        let manifest = format!("sha256:{}", "b".repeat(64));
        let config = format!("sha256:{}", "a".repeat(64));
        let record = json!({
            "containerimage.config.digest": config,
            "containerimage.digest": manifest,
            "containerimage.descriptor": {
                "digest": manifest, "size": 364, "platform": {"os":"linux","architecture":"arm64"},
                "mediaType":"application/vnd.oci.image.manifest.v1+json",
            }
        });
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&archive)
            .unwrap();
        file.set_len(64).unwrap();
        assert!(completed(&dir).is_err());
        state::write(&receipt, &record).unwrap();
        let (source, result) = completed(&dir).unwrap();
        assert_eq!(source, archive);
        assert_eq!(result.manifest, manifest);
        assert_eq!(result.config, config);
        for (variant, supported) in [("v8", true), ("v9", false), ("", false)] {
            let mut changed = record.clone();
            changed["containerimage.descriptor"]["platform"]["variant"] = json!(variant);
            state::write(&receipt, &changed).unwrap();
            assert_eq!(completed(&dir).is_ok(), supported);
        }
        for (field, value) in [
            (
                "/containerimage.config.digest",
                json!(super::super::PLACEHOLDER),
            ),
            ("/containerimage.config.digest", json!("invalid")),
            ("/containerimage.digest", json!("invalid")),
            ("/containerimage.descriptor/digest", json!(config)),
            (
                "/containerimage.descriptor/mediaType",
                json!("application/vnd.oci.image.index.v1+json"),
            ),
            ("/containerimage.descriptor/platform/os", json!("other")),
            (
                "/containerimage.descriptor/platform/architecture",
                json!("amd64"),
            ),
            ("/containerimage.descriptor/size", json!(0)),
            ("/containerimage.descriptor/size", json!(1_048_577)),
        ] {
            let mut changed = record.clone();
            *changed.pointer_mut(field).unwrap() = value;
            state::write(&receipt, &changed).unwrap();
            assert!(completed(&dir).is_err(), "{field}");
        }
        fs::write(&receipt, vec![b' '; 65537]).unwrap();
        assert!(completed(&dir).is_err());
        state::write(&receipt, &record).unwrap();
        for size in [0, MAX_ARCHIVE + 1] {
            file.set_len(size).unwrap();
            assert!(completed(&dir).is_err());
        }
        file.set_len(64).unwrap();
        file.set_permissions(fs::Permissions::from_mode(0o644))
            .unwrap();
        assert!(completed(&dir).is_err());
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .unwrap();
        assert!(completed(&dir).is_ok());
        let external = dir.join("other");
        fs::hard_link(&archive, &external).unwrap();
        assert!(completed(&dir).is_err());
        fs::remove_file(&archive).unwrap();
        assert!(completed(&dir).is_err());
        symlink(&external, &archive).unwrap();
        assert!(completed(&dir).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn worker_cleanup_never_removes_a_replacement_directory() {
        let root = private_root();
        let scratch = Scratch::create(&root).unwrap();
        let original = root.join("original");
        fs::rename(&scratch.path, &original).unwrap();
        state::private_directory(&scratch.path).unwrap();
        let replacement = scratch.path.join("kept");
        fs::write(&replacement, "fixture").unwrap();
        assert!(scratch.check().is_err());
        drop(scratch);
        assert_eq!(fs::read(&replacement).unwrap(), b"fixture");
        let owned = Scratch::create(&root).unwrap();
        let path = owned.path.clone();
        fs::write(path.join("remove"), "fixture").unwrap();
        drop(owned);
        assert!(!path.exists());
        fs::remove_dir_all(root).unwrap();
    }
}
