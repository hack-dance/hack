//! Compose-to-`hack-vmm stack` eligibility classifier and manifest compiler.
//!
//! Compiles eligible OCI Compose service graphs into a deterministic per-project
//! `DirectVmmStackManifest` (deduplicated EROFS disks, virtiofs bind mounts, topological
//! `depends_on` ordering, and `AF_VSOCK` port forward mappings ready for Hack's local
//! `.hack` HTTPS Caddy publisher).

use super::image_ingest::StackImagePlan;
use crate::CandidateError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Whether a Compose project can run directly on per-project EROFS `hack-vmm` (zero `dockerd`)
/// or requires the `hack-vmm` BuildKit/engine pool (still zero `smolvm`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "kebab-case")]
pub enum DirectVmmEligibility {
    Eligible,
    FallbackToHackVmmPool { reasons: Vec<String> },
}

/// Host TCP loopback -> guest container TCP port mapping bridged over `AF_VSOCK`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PortForwardMapping {
    pub host_port: u16,
    pub guest_port: u16,
}

/// Host directory shared into the per-project microVM via `virtiofs`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ShareMountSpec {
    pub tag: String,
    pub host_path: String,
    pub guest_path: String,
    #[serde(rename = "readonly", alias = "read_only")]
    pub read_only: bool,
}

/// Per-container directory bind mount from a mounted guest share into the container rootfs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServiceMountSpec {
    pub source: String,
    pub target: String,
    #[serde(default, rename = "readonly", alias = "read_only")]
    pub read_only: bool,
}

/// High-level Compose service specification evaluated for direct `hack-vmm` execution.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DirectVmmServiceSpec {
    pub id: String,
    pub image_ref: String,
    pub requires_build: bool,
    pub privileged: bool,
    pub argv: Vec<String>,
    #[serde(default)]
    pub env: Vec<String>,
    #[serde(default = "default_workdir")]
    pub workdir: String,
    #[serde(default = "default_service_memory_mib")]
    pub memory_max_mib: u32,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub ports: Vec<PortForwardMapping>,
    #[serde(default)]
    pub health_http_path: Option<String>,
    #[serde(default)]
    pub health_exec_argv: Option<Vec<String>>,
    #[serde(default)]
    pub wait_for_exit: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_signal: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub init: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mounts: Vec<ServiceMountSpec>,
}

fn default_workdir() -> String {
    "/".to_owned()
}

fn default_service_memory_mib() -> u32 {
    512
}

/// Disk entry serialized directly into `hack-vmm stack` manifest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StackDiskSpec {
    pub id: String,
    pub path: String,
    pub format: String,
    pub read_only: bool,
}

/// Compiled service entry inside `DirectVmmStackManifest`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CompiledStackService {
    pub id: String,
    pub erofs_devices: Vec<String>,
    pub argv: Vec<String>,
    pub env: Vec<String>,
    pub workdir: String,
    pub memory_max_mib: u32,
    pub depends_on: Vec<String>,
    pub ports: Vec<PortForwardMapping>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_http_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_exec_argv: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wait_for_exit: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_signal: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub init: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mounts: Vec<ServiceMountSpec>,
}

/// Complete per-project manifest consumed by `hack-vmm stack up --manifest <path>`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DirectVmmStackManifest {
    #[serde(rename = "name", alias = "project_name")]
    pub project_name: String,
    #[serde(rename = "cpus", alias = "vcpus")]
    pub vcpus: u32,
    pub memory_mib: u32,
    #[serde(rename = "rootfs", alias = "rootfs_dir")]
    pub rootfs_dir: String,
    pub disks: Vec<StackDiskSpec>,
    pub shares: Vec<ShareMountSpec>,
    pub services: Vec<CompiledStackService>,
}

/// Classify whether a set of Compose services is eligible for direct zero-`dockerd`
/// EROFS execution on a per-project `hack-vmm` microVM.
pub fn classify_project_eligibility(services: &[DirectVmmServiceSpec]) -> DirectVmmEligibility {
    let mut reasons = Vec::new();
    if services.is_empty() {
        reasons.push("project defines zero services".to_owned());
    }
    for svc in services {
        if svc.requires_build {
            reasons.push(format!(
                "service '{}' requires image build (BuildKit)",
                svc.id
            ));
        }
        if svc.privileged {
            reasons.push(format!("service '{}' requests privileged mode", svc.id));
        }
        if svc.image_ref.trim().is_empty() {
            reasons.push(format!("service '{}' has no OCI image reference", svc.id));
        }
        if svc.argv.is_empty() {
            reasons.push(format!("service '{}' has no resolved command argv", svc.id));
        }
    }
    if reasons.is_empty() {
        DirectVmmEligibility::Eligible
    } else {
        DirectVmmEligibility::FallbackToHackVmmPool { reasons }
    }
}

/// Compile validated Compose services + a deduplicated `StackImagePlan` into a
/// `DirectVmmStackManifest` with verified acyclic `depends_on` ordering.
pub fn compile_stack_manifest(
    project_name: &str,
    vcpus: u32,
    memory_mib: u32,
    rootfs_dir: &Path,
    image_plan: &StackImagePlan,
    shares: Vec<ShareMountSpec>,
    services: &[DirectVmmServiceSpec],
) -> Result<DirectVmmStackManifest, CandidateError> {
    if let DirectVmmEligibility::FallbackToHackVmmPool { reasons } =
        classify_project_eligibility(services)
    {
        return Err(CandidateError::new(
            "direct_vmm_ineligible",
            format!(
                "Project is not eligible for direct EROFS hack-vmm stack: {}",
                reasons.join("; ")
            ),
        ));
    }

    let image_devices: BTreeMap<&str, &[String]> = image_plan
        .images
        .iter()
        .map(|img| (img.image_ref.as_str(), img.erofs_devices.as_slice()))
        .collect();

    let mut seen_ids = BTreeSet::new();
    for svc in services {
        if !seen_ids.insert(svc.id.as_str()) {
            return Err(CandidateError::new(
                "direct_vmm_duplicate_service",
                format!("Duplicate service id '{}' in direct-vmm stack.", svc.id),
            ));
        }
    }

    // Validate dependencies and check for cycles via Kahn's topological sort.
    let order = topological_order(services)?;

    let mut compiled = Vec::with_capacity(services.len());
    let by_id: BTreeMap<&str, &DirectVmmServiceSpec> =
        services.iter().map(|s| (s.id.as_str(), s)).collect();
    for id in order {
        let svc = by_id[id.as_str()];
        let devices = image_devices.get(svc.image_ref.as_str()).ok_or_else(|| {
            CandidateError::new(
                "direct_vmm_missing_image_plan",
                format!(
                    "Image '{}' for service '{}' is missing from EROFS stack plan.",
                    svc.image_ref, svc.id
                ),
            )
        })?;
        compiled.push(CompiledStackService {
            id: svc.id.clone(),
            erofs_devices: devices.to_vec(),
            argv: svc.argv.clone(),
            env: svc.env.clone(),
            workdir: svc.workdir.clone(),
            memory_max_mib: svc.memory_max_mib,
            depends_on: svc.depends_on.clone(),
            ports: svc.ports.clone(),
            health_http_path: svc.health_http_path.clone(),
            health_exec_argv: svc.health_exec_argv.clone(),
            wait_for_exit: svc.wait_for_exit,
            stop_signal: svc.stop_signal.clone(),
            init: svc.init,
            mounts: svc.mounts.clone(),
        });
    }

    let disks = image_plan
        .disks
        .iter()
        .map(|d| StackDiskSpec {
            id: d.id.clone(),
            path: d.path.clone(),
            format: d.format.clone(),
            read_only: d.read_only,
        })
        .collect();

    Ok(DirectVmmStackManifest {
        project_name: project_name.to_owned(),
        vcpus: vcpus.max(1),
        memory_mib: memory_mib.max(256),
        rootfs_dir: rootfs_dir.display().to_string(),
        disks,
        shares,
        services: compiled,
    })
}

fn topological_order(services: &[DirectVmmServiceSpec]) -> Result<Vec<String>, CandidateError> {
    let ids: BTreeSet<&str> = services.iter().map(|s| s.id.as_str()).collect();
    let mut indegree: BTreeMap<&str, usize> = BTreeMap::new();
    let mut dependents: BTreeMap<&str, Vec<&str>> = BTreeMap::new();

    for svc in services {
        indegree.insert(svc.id.as_str(), 0);
    }
    for svc in services {
        for dep in &svc.depends_on {
            if !ids.contains(dep.as_str()) {
                return Err(CandidateError::new(
                    "direct_vmm_unknown_dependency",
                    format!("Service '{}' depends on unknown service '{}'.", svc.id, dep),
                ));
            }
            if dep == &svc.id {
                return Err(CandidateError::new(
                    "direct_vmm_dependency_cycle",
                    format!("Service '{}' cannot depend on itself.", svc.id),
                ));
            }
            *indegree.get_mut(svc.id.as_str()).unwrap() += 1;
            dependents
                .entry(dep.as_str())
                .or_default()
                .push(svc.id.as_str());
        }
    }

    let mut ready: BTreeSet<&str> = indegree
        .iter()
        .filter_map(|(&id, &deg)| (deg == 0).then_some(id))
        .collect();
    let mut result = Vec::with_capacity(services.len());
    while let Some(next) = ready.pop_first() {
        result.push(next.to_owned());
        if let Some(children) = dependents.get(next) {
            for &child in children {
                let deg = indegree.get_mut(child).unwrap();
                *deg -= 1;
                if *deg == 0 {
                    ready.insert(child);
                }
            }
        }
    }
    if result.len() != services.len() {
        return Err(CandidateError::new(
            "direct_vmm_dependency_cycle",
            "Cyclic depends_on graph detected in direct-vmm stack.",
        ));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::direct_vmm::image_ingest::{PlannedErofsDisk, PlannedStackImage};

    fn sample_plan() -> StackImagePlan {
        StackImagePlan {
            block_size: "4k".to_owned(),
            unique_layer_count: 2,
            total_layer_references: 3,
            deduplicated_layers_saved: 1,
            total_erofs_bytes: 2048,
            deduplicated_bytes_saved: 1024,
            disks: vec![
                PlannedErofsDisk {
                    id: "layer-0".to_owned(),
                    path: "/tmp/base.erofs".to_owned(),
                    format: "raw".to_owned(),
                    read_only: true,
                    guest_device: "/dev/vda".to_owned(),
                    diff_id: "sha256:aaa".to_owned(),
                    erofs_sha256: "sha256:bbb".to_owned(),
                    erofs_bytes: 1024,
                },
                PlannedErofsDisk {
                    id: "layer-1".to_owned(),
                    path: "/tmp/app.erofs".to_owned(),
                    format: "raw".to_owned(),
                    read_only: true,
                    guest_device: "/dev/vdb".to_owned(),
                    diff_id: "sha256:ccc".to_owned(),
                    erofs_sha256: "sha256:ddd".to_owned(),
                    erofs_bytes: 1024,
                },
            ],
            images: vec![
                PlannedStackImage {
                    image_ref: "redis:8-alpine".to_owned(),
                    erofs_devices: vec!["/dev/vda".to_owned()],
                },
                PlannedStackImage {
                    image_ref: "oven/bun:1.4.4-alpine".to_owned(),
                    erofs_devices: vec!["/dev/vdb".to_owned(), "/dev/vda".to_owned()],
                },
            ],
        }
    }

    #[test]
    fn compiles_topologically_ordered_multi_service_manifest() {
        let services = vec![
            DirectVmmServiceSpec {
                id: "web".to_owned(),
                image_ref: "oven/bun:1.4.4-alpine".to_owned(),
                requires_build: false,
                privileged: false,
                argv: vec!["bun".to_owned(), "run".to_owned(), "server.ts".to_owned()],
                env: vec!["PORT=3000".to_owned()],
                workdir: "/app".to_owned(),
                memory_max_mib: 256,
                depends_on: vec!["redis".to_owned()],
                ports: vec![PortForwardMapping {
                    host_port: 18080,
                    guest_port: 3000,
                }],
                health_http_path: Some("/health".to_owned()),
                health_exec_argv: None,
                wait_for_exit: false,
                stop_signal: None,
                init: true,
                mounts: vec![ServiceMountSpec {
                    source: "/src".to_owned(),
                    target: "/app".to_owned(),
                    read_only: true,
                }],
            },
            DirectVmmServiceSpec {
                id: "redis".to_owned(),
                image_ref: "redis:8-alpine".to_owned(),
                requires_build: false,
                privileged: false,
                argv: vec!["redis-server".to_owned()],
                env: Vec::new(),
                workdir: "/".to_owned(),
                memory_max_mib: 128,
                depends_on: Vec::new(),
                ports: Vec::new(),
                health_http_path: None,
                health_exec_argv: Some(vec!["redis-cli".to_owned(), "ping".to_owned()]),
                wait_for_exit: false,
                stop_signal: Some("SIGINT".to_owned()),
                init: false,
                mounts: Vec::new(),
            },
        ];
        let manifest = compile_stack_manifest(
            "demo",
            3,
            1024,
            Path::new("/tmp/rootfs"),
            &sample_plan(),
            vec![ShareMountSpec {
                tag: "source".to_owned(),
                host_path: "/tmp/source".to_owned(),
                guest_path: "/src".to_owned(),
                read_only: true,
            }],
            &services,
        )
        .expect("manifest should compile");
        let wire = serde_json::to_vec_pretty(&manifest).unwrap();
        let consumed: hack_vmm::stack_runner::StackManifest =
            serde_json::from_slice(&wire).unwrap();
        consumed.validate(Path::new("/tmp/stack")).unwrap();
        assert_eq!(consumed.name, "demo");
        assert_eq!(consumed.cpus, 3);
        assert_eq!(consumed.rootfs.as_deref(), Some(Path::new("/tmp/rootfs")));
        assert!(consumed.shares[0].readonly);
        assert_eq!(consumed.services[0].id, "redis");
        assert_eq!(
            consumed.services[0].health_exec_argv.as_deref(),
            Some(&["redis-cli".to_owned(), "ping".to_owned()][..])
        );
        assert_eq!(consumed.services[0].stop_signal.as_deref(), Some("SIGINT"));
        assert!(!consumed.services[0].init);
        assert_eq!(consumed.services[1].id, "web");
        assert!(consumed.services[1].init);
        assert_eq!(consumed.services[1].mounts.len(), 1);
        assert_eq!(consumed.services[1].mounts[0].source, "/src");
        assert_eq!(consumed.services[1].mounts[0].target, "/app");
        assert!(consumed.services[1].mounts[0].readonly);
        assert_eq!(consumed.disks.len(), 2);

        let mut legacy = serde_json::to_value(&manifest).unwrap();
        let fields = legacy.as_object_mut().unwrap();
        for (wire_name, legacy_name) in [
            ("name", "project_name"),
            ("cpus", "vcpus"),
            ("rootfs", "rootfs_dir"),
        ] {
            let value = fields.remove(wire_name).unwrap();
            fields.insert(legacy_name.to_owned(), value);
        }
        let share = legacy["shares"][0].as_object_mut().unwrap();
        let read_only = share.remove("readonly").unwrap();
        share.insert("read_only".to_owned(), read_only);
        assert_eq!(
            serde_json::from_value::<DirectVmmStackManifest>(legacy).unwrap(),
            manifest
        );
    }

    #[test]
    fn rejects_cyclic_depends_on_and_build_services() {
        let build_svc = vec![DirectVmmServiceSpec {
            id: "api".to_owned(),
            image_ref: "local/api:dev".to_owned(),
            requires_build: true,
            privileged: false,
            argv: vec!["bun".to_owned()],
            env: Vec::new(),
            workdir: "/".to_owned(),
            memory_max_mib: 256,
            depends_on: Vec::new(),
            ports: Vec::new(),
            health_http_path: None,
            health_exec_argv: None,
            wait_for_exit: false,
            stop_signal: None,
            init: false,
            mounts: Vec::new(),
        }];
        assert!(matches!(
            classify_project_eligibility(&build_svc),
            DirectVmmEligibility::FallbackToHackVmmPool { .. }
        ));

        let cycle = vec![
            DirectVmmServiceSpec {
                id: "a".to_owned(),
                image_ref: "redis:8-alpine".to_owned(),
                requires_build: false,
                privileged: false,
                argv: vec!["sh".to_owned()],
                env: Vec::new(),
                workdir: "/".to_owned(),
                memory_max_mib: 128,
                depends_on: vec!["b".to_owned()],
                ports: Vec::new(),
                health_http_path: None,
                health_exec_argv: None,
                wait_for_exit: false,
                stop_signal: None,
                init: false,
                mounts: Vec::new(),
            },
            DirectVmmServiceSpec {
                id: "b".to_owned(),
                image_ref: "redis:8-alpine".to_owned(),
                requires_build: false,
                privileged: false,
                argv: vec!["sh".to_owned()],
                env: Vec::new(),
                workdir: "/".to_owned(),
                memory_max_mib: 128,
                depends_on: vec!["a".to_owned()],
                ports: Vec::new(),
                health_http_path: None,
                health_exec_argv: None,
                wait_for_exit: false,
                stop_signal: None,
                init: false,
                mounts: Vec::new(),
            },
        ];
        let err = compile_stack_manifest(
            "cycle",
            2,
            1024,
            Path::new("/tmp/rootfs"),
            &sample_plan(),
            Vec::new(),
            &cycle,
        )
        .expect_err("cycle must fail");
        assert_eq!(err.code, "direct_vmm_dependency_cycle");
    }
}
