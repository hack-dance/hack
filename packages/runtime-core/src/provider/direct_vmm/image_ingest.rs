//! Bridge between `runtime-core`'s authenticated OCI registry fetcher and `hack-image-store`.
//!
//! Converts OCI image archives into content-addressed, read-only EROFS layers, plans
//! deduplicated multi-image virtio-blk disk layouts (`plan-stack`), and enforces
//! pinned-safe storage budgets (`gc`).

use crate::provider::process;
use crate::{Candidate, CandidateError};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const IMAGE_STORE_BINARY_ENV: &str = "HACK_IMAGE_STORE_BINARY";
const IMAGE_STORE_TIMEOUT: Duration = Duration::from_secs(120);

/// Default EROFS store root under the candidate's state root.
pub fn default_store_root(candidate: &Candidate) -> PathBuf {
    candidate.state_root.join("cache/erofs-store")
}

/// Disk entry emitted by `hack-image-store plan-stack`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlannedErofsDisk {
    pub id: String,
    pub path: String,
    pub format: String,
    pub read_only: bool,
    pub guest_device: String,
    pub diff_id: String,
    pub erofs_sha256: String,
    pub erofs_bytes: u64,
}

/// Verified OCI container execution defaults emitted by `hack-image-store plan-stack`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct OciImageDefaults {
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub cmd: Vec<String>,
    #[serde(default)]
    pub entrypoint: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_signal: Option<String>,
    #[serde(default)]
    pub exposed_ports: Vec<String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
}

/// Per-image EROFS device stack emitted by `hack-image-store plan-stack`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlannedStackImage {
    pub image_ref: String,
    pub erofs_devices: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defaults: Option<OciImageDefaults>,
}

/// Deduplicated multi-image EROFS disk plan for a per-project microVM.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StackImagePlan {
    pub block_size: String,
    pub unique_layer_count: usize,
    pub total_layer_references: usize,
    pub deduplicated_layers_saved: usize,
    pub total_erofs_bytes: u64,
    pub deduplicated_bytes_saved: u64,
    pub disks: Vec<PlannedErofsDisk>,
    pub images: Vec<PlannedStackImage>,
}

/// Typed CLI wrapper for `hack-image-store`.
#[derive(Debug, Clone)]
pub struct ImageStoreCli {
    binary: PathBuf,
    deadline: Option<Instant>,
}

impl ImageStoreCli {
    /// Resolve `hack-image-store` from `HACK_IMAGE_STORE_BINARY`, sibling of `hack-vmm`,
    /// or `assets/native/hack-image-store`.
    pub fn resolve(candidate: &Candidate, vmm_binary: &Path) -> Result<Self, CandidateError> {
        if let Ok(raw) = std::env::var(IMAGE_STORE_BINARY_ENV) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                let path = PathBuf::from(trimmed);
                if !path.is_absolute() || !path.is_file() {
                    return Err(CandidateError::new(
                        "hack_image_store_invalid",
                        format!(
                            "{IMAGE_STORE_BINARY_ENV} must point to an existing executable file."
                        ),
                    ));
                }
                return Ok(Self::from_binary(path));
            }
        }
        let mut search = Vec::new();
        if let Some(dir) = vmm_binary.parent() {
            search.push(dir.join("hack-image-store"));
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                search.push(dir.join("hack-image-store"));
            }
        }
        search.push(
            candidate
                .state_root
                .join("providers/hack-vmm/bin/hack-image-store"),
        );
        for path in search {
            if path.is_file() {
                return Ok(Self::from_binary(path));
            }
        }
        Err(CandidateError::new(
            "hack_image_store_missing",
            "hack-image-store binary not found beside hack-vmm; run candidate bundle build or set HACK_IMAGE_STORE_BINARY.",
        ))
    }

    pub fn from_binary(binary: PathBuf) -> Self {
        Self {
            binary,
            deadline: None,
        }
    }

    /// One shared time budget for all helpers in a best-effort maintenance pass.
    pub(in crate::provider) fn maintenance(&self) -> Self {
        Self {
            binary: self.binary.clone(),
            deadline: Some(Instant::now() + Duration::from_secs(2)),
        }
    }

    pub fn binary(&self) -> &Path {
        &self.binary
    }

    /// Ingest an OCI archive tarball (such as output from `registry_image::acquire`) into the EROFS store.
    pub fn ingest_oci_archive(
        &self,
        store_dir: &Path,
        archive_path: &Path,
        image_ref: &str,
        platform: &str,
    ) -> Result<serde_json::Value, CandidateError> {
        self.ingest_oci_archive_with_options(
            store_dir,
            archive_path,
            image_ref,
            platform,
            false,
            None,
        )
    }

    /// Ingest an OCI archive tarball squashed into a single deduplicated 4 KiB EROFS disk
    /// (`--squash`), minimizing virtio-blk device slots per microVM.
    pub fn ingest_oci_archive_squashed(
        &self,
        store_dir: &Path,
        archive_path: &Path,
        image_ref: &str,
        platform: &str,
    ) -> Result<serde_json::Value, CandidateError> {
        self.ingest_oci_archive_with_options(
            store_dir,
            archive_path,
            image_ref,
            platform,
            true,
            None,
        )
    }

    pub(in crate::provider) fn ingest_build(
        &self,
        store: &Path,
        archive: &Path,
        config: &str,
        manifest: &str,
    ) -> Result<serde_json::Value, CandidateError> {
        self.ingest_oci_archive_with_options(
            store,
            archive,
            config,
            "linux/arm64",
            true,
            Some(manifest),
        )
    }

    fn ingest_oci_archive_with_options(
        &self,
        store_dir: &Path,
        archive_path: &Path,
        image_ref: &str,
        platform: &str,
        squash: bool,
        manifest: Option<&str>,
    ) -> Result<serde_json::Value, CandidateError> {
        let mut args = vec![
            "ingest-oci-archive".to_owned(),
            "--store".to_owned(),
            store_dir.display().to_string(),
            "--archive".to_owned(),
            archive_path.display().to_string(),
            "--ref".to_owned(),
            image_ref.to_owned(),
            "--platform".to_owned(),
            platform.to_owned(),
            "--block-size".to_owned(),
            "4k".to_owned(),
        ];
        if squash {
            args.push("--squash".to_owned());
        }
        if let Some(digest) = manifest {
            // A mismatched build must never overwrite a previously valid
            // store entry under the claimed config ID, even provisionally.
            args.extend([
                "--manifest".to_owned(),
                digest.to_owned(),
                "--expected-config".to_owned(),
                image_ref.to_owned(),
            ]);
        }
        args.push("--json".to_owned());
        self.invoke_json(&args)
    }

    /// Produce a deduplicated multi-image EROFS virtio-blk disk plan for all images in a project.
    pub fn plan_stack(
        &self,
        store_dir: &Path,
        image_refs: &[String],
    ) -> Result<StackImagePlan, CandidateError> {
        if image_refs.is_empty() {
            return Err(CandidateError::new(
                "empty_stack_images",
                "Cannot plan direct-vmm EROFS stack with zero images.",
            ));
        }
        let mut args = vec![
            "plan-stack".to_owned(),
            "--store".to_owned(),
            store_dir.display().to_string(),
            "--block-size".to_owned(),
            "4k".to_owned(),
            "--json".to_owned(),
        ];
        for r in image_refs {
            args.push("--ref".to_owned());
            args.push(r.clone());
        }
        let value = self.invoke_json(&args)?;
        serde_json::from_value(value).map_err(|e| {
            CandidateError::new(
                "hack_image_store_protocol",
                format!("Invalid plan-stack JSON from hack-image-store: {e}"),
            )
        })
    }

    /// A missing cache entry is recoverable for a stopped project. Never
    /// interpret an error or a newer protocol as permission to rebuild.
    pub(in crate::provider) fn direct_image_present(
        &self,
        store: &Path,
        config: &str,
    ) -> Result<bool, CandidateError> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Presence {
            present: bool,
        }
        let value = self.invoke_json(&[
            "inspect".into(),
            "--store".into(),
            store.display().to_string(),
            "--direct-image".into(),
            config.into(),
            "--json".into(),
        ])?;
        serde_json::from_value::<Presence>(value)
            .map(|report| report.present)
            .map_err(|_| {
                CandidateError::new(
                    "hack_image_store_protocol",
                    "Invalid image presence report.",
                )
            })
    }

    /// Run pinned-safe garbage collection enforcing `max_bytes` while protecting active `pinned_refs`.
    pub fn gc(
        &self,
        store_dir: &Path,
        max_bytes: Option<u64>,
        pinned_refs: &[String],
        dry_run: bool,
        inventory: std::fs::File,
    ) -> Result<serde_json::Value, CandidateError> {
        let mut args = vec![
            "gc".to_owned(),
            "--store".to_owned(),
            store_dir.display().to_string(),
            "--json".to_owned(),
        ];
        if let Some(limit) = max_bytes {
            args.push("--max-bytes".to_owned());
            args.push(limit.to_string());
        }
        for pinned in pinned_refs {
            args.push("--pin-ref".to_owned());
            args.push(pinned.clone());
        }
        if dry_run {
            args.push("--dry-run".to_owned());
        }
        // GC never reads stdin. Pass the flock through exec so even a killed
        // parent cannot admit a new launch while this child still unlinks.
        self.invoke_with_input(&args, inventory.into())
    }

    fn invoke_json(&self, args: &[String]) -> Result<serde_json::Value, CandidateError> {
        self.invoke_with_input(args, std::process::Stdio::null())
    }

    fn invoke_with_input(
        &self,
        args: &[String],
        input: std::process::Stdio,
    ) -> Result<serde_json::Value, CandidateError> {
        let timeout = self.deadline.map_or(IMAGE_STORE_TIMEOUT, |end| {
            end.saturating_duration_since(Instant::now())
        });
        if timeout.is_zero() {
            return Err(CandidateError::new(
                "image_maintenance_timeout",
                "Image maintenance expired.",
            ));
        }
        let mut cmd = process::clean_command(&self.binary);
        let output = process::capture_with_stdin(cmd.args(args), timeout, input)?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr[..output.stderr.len().min(8192)]);
            return Err(CandidateError::new(
                "hack_image_store_failed",
                format!(
                    "hack-image-store exited {}: {}",
                    output.status,
                    stderr.trim()
                ),
            ));
        }
        serde_json::from_slice(&output.stdout).map_err(|e| {
            CandidateError::new(
                "hack_image_store_protocol",
                format!("Invalid JSON output from hack-image-store: {e}"),
            )
        })
    }
}
