//! `hack-image-store` CLI for single-pass EROFS layer ingestion, full image
//! verification, read-only store inspection, and crash-safe garbage collection.

use hack_image_store::{
    ErofsBlockSize, ErofsLayerStore, ErofsSummary, GcReport, IngestLayerRequest, IngestLayerResult,
    IngestedOciImage, MAX_VMM_ROOTFS_LAYERS, OciImageDefaults, OciImageRecord, OciIngestOptions,
    StoreInspection, VmmRootfsPlan, VmmRootfsPlanBuilder, format_erofs_uuid, ingest_oci_layout,
    verify_erofs_image,
};
use serde::Serialize;
use std::env;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const DEFAULT_OWNER_REF: &str = "cli";

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Help,
    Version {
        json: bool,
    },
    Ingest {
        tar: PathBuf,
        store: PathBuf,
        block_size: ErofsBlockSize,
        owner_ref: String,
        json: bool,
    },
    IngestOci {
        layout: PathBuf,
        store: PathBuf,
        block_size: ErofsBlockSize,
        owner_ref: String,
        platform: Option<String>,
        manifest_digest: Option<String>,
        json: bool,
    },
    PlanVmm {
        store: PathBuf,
        image_ref: Option<String>,
        tars: Vec<PathBuf>,
        block_size: ErofsBlockSize,
        start_device_index: usize,
        verify_full: bool,
        json: bool,
    },
    Verify {
        image: PathBuf,
        json: bool,
    },
    Inspect {
        store: PathBuf,
        json: bool,
    },
    Gc {
        store: PathBuf,
        json: bool,
    },
}

#[derive(Debug, Serialize)]
struct VersionOutput {
    name: &'static str,
    version: &'static str,
}

#[derive(Debug, Serialize)]
struct IngestOutput {
    diff_id: String,
    compressed_digest: String,
    block_size: ErofsBlockSize,
    block_size_bytes: usize,
    erofs_path: String,
    erofs_sha256: String,
    erofs_bytes: u64,
    unpacked_bytes: u64,
    entry_count: u64,
    deduplicated: bool,
    refs: Vec<String>,
}

#[derive(Debug, Serialize)]
struct IngestOciLayerOutput {
    layer_index: usize,
    diff_id: String,
    compressed_digest: String,
    media_type: String,
    erofs_path: String,
    erofs_sha256: String,
    erofs_bytes: u64,
    unpacked_bytes: u64,
    entry_count: u64,
    deduplicated: bool,
}

#[derive(Debug, Serialize)]
struct IngestOciOutput {
    image_ref: String,
    manifest_digest: String,
    config_digest: String,
    platform: String,
    snapshot_key: String,
    block_size: ErofsBlockSize,
    block_size_bytes: usize,
    layer_count: usize,
    deduplicated_layers: usize,
    erofs_layers: Vec<String>,
    layers: Vec<IngestOciLayerOutput>,
    defaults: OciImageDefaults,
}

#[derive(Debug, Serialize)]
struct VerifyOutput {
    valid: bool,
    image_path: String,
    block_size: ErofsBlockSize,
    block_size_bytes: u32,
    blkszbits: u8,
    blocks: u32,
    image_bytes: u64,
    meta_blkaddr: u32,
    root_nid: u16,
    checksum: u32,
    uuid: String,
    inos: u64,
    directories: u64,
    regular_files: u64,
    symlinks: u64,
    whiteouts: u64,
    opaque_dirs: u64,
    total_file_bytes: u64,
}

fn next_flag_value<I>(iter: &mut I, flag: &str, inline: Option<&str>) -> Result<String, String>
where
    I: Iterator<Item = String>,
{
    if let Some(value) = inline {
        if value.is_empty() {
            return Err(format!("missing value for '{flag}'"));
        }
        return Ok(value.to_owned());
    }
    iter.next()
        .ok_or_else(|| format!("missing value after '{flag}'"))
}

fn split_flag(arg: &str) -> (&str, Option<&str>) {
    match arg.split_once('=') {
        Some((flag, value)) if flag.starts_with("--") => (flag, Some(value)),
        _ => (arg, None),
    }
}

fn parse_args<I>(args: I) -> Result<Command, String>
where
    I: IntoIterator<Item = String>,
{
    let mut iter = args.into_iter();
    let Some(subcommand) = iter.next() else {
        return Ok(Command::Help);
    };

    match subcommand.as_str() {
        "-h" | "--help" | "help" => Ok(Command::Help),
        "-V" | "--version" | "version" => {
            let mut json = false;
            for arg in iter {
                match arg.as_str() {
                    "--json" => json = true,
                    "-h" | "--help" => return Ok(Command::Help),
                    other => return Err(format!("unknown flag for 'version': {other}")),
                }
            }
            Ok(Command::Version { json })
        }
        "ingest" => {
            let mut tar: Option<PathBuf> = None;
            let mut store: Option<PathBuf> = None;
            let mut block_size = ErofsBlockSize::Kib16;
            let mut owner_ref = DEFAULT_OWNER_REF.to_owned();
            let mut json = false;

            while let Some(arg) = iter.next() {
                let (flag, inline) = split_flag(&arg);
                match flag {
                    "-h" | "--help" => return Ok(Command::Help),
                    "--tar" => {
                        let val = next_flag_value(&mut iter, "--tar", inline)?;
                        tar = Some(PathBuf::from(val));
                    }
                    "--store" => {
                        let val = next_flag_value(&mut iter, "--store", inline)?;
                        store = Some(PathBuf::from(val));
                    }
                    "--block-size" => {
                        let val = next_flag_value(&mut iter, "--block-size", inline)?;
                        block_size = val
                            .parse::<ErofsBlockSize>()
                            .map_err(|e| format!("invalid '--block-size': {e}"))?;
                    }
                    "--ref" => {
                        owner_ref = next_flag_value(&mut iter, "--ref", inline)?;
                    }
                    "--json" => {
                        if inline.is_some() {
                            return Err("flag '--json' does not accept a value".to_owned());
                        }
                        json = true;
                    }
                    other => return Err(format!("unknown flag for 'ingest': {other}")),
                }
            }

            let tar =
                tar.ok_or_else(|| "required flag '--tar <path>' was not provided".to_owned())?;
            let store =
                store.ok_or_else(|| "required flag '--store <dir>' was not provided".to_owned())?;
            Ok(Command::Ingest {
                tar,
                store,
                block_size,
                owner_ref,
                json,
            })
        }
        "ingest-oci" => {
            let mut layout: Option<PathBuf> = None;
            let mut store: Option<PathBuf> = None;
            let mut block_size = ErofsBlockSize::Kib16;
            let mut owner_ref = DEFAULT_OWNER_REF.to_owned();
            let mut platform: Option<String> = None;
            let mut manifest_digest: Option<String> = None;
            let mut json = false;

            while let Some(arg) = iter.next() {
                let (flag, inline) = split_flag(&arg);
                match flag {
                    "-h" | "--help" => return Ok(Command::Help),
                    "--layout" => {
                        let val = next_flag_value(&mut iter, "--layout", inline)?;
                        layout = Some(PathBuf::from(val));
                    }
                    "--store" => {
                        let val = next_flag_value(&mut iter, "--store", inline)?;
                        store = Some(PathBuf::from(val));
                    }
                    "--block-size" => {
                        let val = next_flag_value(&mut iter, "--block-size", inline)?;
                        block_size = val
                            .parse::<ErofsBlockSize>()
                            .map_err(|e| format!("invalid '--block-size': {e}"))?;
                    }
                    "--ref" => {
                        owner_ref = next_flag_value(&mut iter, "--ref", inline)?;
                    }
                    "--platform" => {
                        platform = Some(next_flag_value(&mut iter, "--platform", inline)?);
                    }
                    "--manifest" => {
                        manifest_digest = Some(next_flag_value(&mut iter, "--manifest", inline)?);
                    }
                    "--json" => {
                        if inline.is_some() {
                            return Err("flag '--json' does not accept a value".to_owned());
                        }
                        json = true;
                    }
                    other => return Err(format!("unknown flag for 'ingest-oci': {other}")),
                }
            }

            let layout = layout
                .ok_or_else(|| "required flag '--layout <dir>' was not provided".to_owned())?;
            let store =
                store.ok_or_else(|| "required flag '--store <dir>' was not provided".to_owned())?;
            Ok(Command::IngestOci {
                layout,
                store,
                block_size,
                owner_ref,
                platform,
                manifest_digest,
                json,
            })
        }
        "plan-vmm" => {
            let mut store: Option<PathBuf> = None;
            let mut image_ref: Option<String> = None;
            let mut tars: Vec<PathBuf> = Vec::new();
            let mut block_size = ErofsBlockSize::Kib16;
            let mut start_device_index: usize = 0;
            let mut verify_full = false;
            let mut json = false;

            while let Some(arg) = iter.next() {
                let (flag, inline) = split_flag(&arg);
                match flag {
                    "-h" | "--help" => return Ok(Command::Help),
                    "--store" => {
                        let val = next_flag_value(&mut iter, "--store", inline)?;
                        store = Some(PathBuf::from(val));
                    }
                    "--ref" => {
                        image_ref = Some(next_flag_value(&mut iter, "--ref", inline)?);
                    }
                    "--tar" => {
                        let val = next_flag_value(&mut iter, "--tar", inline)?;
                        tars.push(PathBuf::from(val));
                    }
                    "--block-size" => {
                        let val = next_flag_value(&mut iter, "--block-size", inline)?;
                        block_size = val
                            .parse::<ErofsBlockSize>()
                            .map_err(|e| format!("invalid '--block-size': {e}"))?;
                    }
                    "--start-device-index" => {
                        let val = next_flag_value(&mut iter, "--start-device-index", inline)?;
                        let parsed = val
                            .parse::<usize>()
                            .map_err(|_| format!("invalid '--start-device-index': '{val}'"))?;
                        if parsed >= MAX_VMM_ROOTFS_LAYERS {
                            return Err(format!(
                                "'--start-device-index' must be in 0..{} (got {parsed})",
                                MAX_VMM_ROOTFS_LAYERS
                            ));
                        }
                        start_device_index = parsed;
                    }
                    "--verify-full" => {
                        if inline.is_some() {
                            return Err("flag '--verify-full' does not accept a value".to_owned());
                        }
                        verify_full = true;
                    }
                    "--json" => {
                        if inline.is_some() {
                            return Err("flag '--json' does not accept a value".to_owned());
                        }
                        json = true;
                    }
                    other => return Err(format!("unknown flag for 'plan-vmm': {other}")),
                }
            }

            let store =
                store.ok_or_else(|| "required flag '--store <dir>' was not provided".to_owned())?;
            if image_ref.is_none() && tars.is_empty() {
                return Err(
                    "either '--ref <image-ref>' or one or more '--tar <path>' flags must be provided for 'plan-vmm'"
                        .to_owned(),
                );
            }
            Ok(Command::PlanVmm {
                store,
                image_ref,
                tars,
                block_size,
                start_device_index,
                verify_full,
                json,
            })
        }
        "verify" => {
            let mut image: Option<PathBuf> = None;
            let mut json = false;

            while let Some(arg) = iter.next() {
                let (flag, inline) = split_flag(&arg);
                match flag {
                    "-h" | "--help" => return Ok(Command::Help),
                    "--image" => {
                        let val = next_flag_value(&mut iter, "--image", inline)?;
                        image = Some(PathBuf::from(val));
                    }
                    "--json" => {
                        if inline.is_some() {
                            return Err("flag '--json' does not accept a value".to_owned());
                        }
                        json = true;
                    }
                    other => return Err(format!("unknown flag for 'verify': {other}")),
                }
            }

            let image = image
                .ok_or_else(|| "required flag '--image <path>' was not provided".to_owned())?;
            Ok(Command::Verify { image, json })
        }
        "inspect" => {
            let mut store: Option<PathBuf> = None;
            let mut json = false;

            while let Some(arg) = iter.next() {
                let (flag, inline) = split_flag(&arg);
                match flag {
                    "-h" | "--help" => return Ok(Command::Help),
                    "--store" => {
                        let val = next_flag_value(&mut iter, "--store", inline)?;
                        store = Some(PathBuf::from(val));
                    }
                    "--json" => {
                        if inline.is_some() {
                            return Err("flag '--json' does not accept a value".to_owned());
                        }
                        json = true;
                    }
                    other => return Err(format!("unknown flag for 'inspect': {other}")),
                }
            }

            let store =
                store.ok_or_else(|| "required flag '--store <dir>' was not provided".to_owned())?;
            Ok(Command::Inspect { store, json })
        }
        "gc" => {
            let mut store: Option<PathBuf> = None;
            let mut json = false;

            while let Some(arg) = iter.next() {
                let (flag, inline) = split_flag(&arg);
                match flag {
                    "-h" | "--help" => return Ok(Command::Help),
                    "--store" => {
                        let val = next_flag_value(&mut iter, "--store", inline)?;
                        store = Some(PathBuf::from(val));
                    }
                    "--json" => {
                        if inline.is_some() {
                            return Err("flag '--json' does not accept a value".to_owned());
                        }
                        json = true;
                    }
                    other => return Err(format!("unknown flag for 'gc': {other}")),
                }
            }

            let store =
                store.ok_or_else(|| "required flag '--store <dir>' was not provided".to_owned())?;
            Ok(Command::Gc { store, json })
        }
        other => Err(format!("unknown subcommand '{other}'")),
    }
}

fn print_usage() {
    println!(
        "\
hack-image-store {version}
Shared host OCI + dual 4 KiB / 16 KiB EROFS layer store CLI

USAGE:
  hack-image-store ingest --tar <path> --store <dir> [--block-size 4k|16k] [--ref <owner>] [--json]
  hack-image-store ingest-oci --layout <dir> --store <dir> [--block-size 4k|16k] [--ref <owner>] [--platform <os/arch>] [--manifest <digest>] [--json]
  hack-image-store plan-vmm --store <dir> [--ref <image-ref>] [--tar <path>...] [--block-size 4k|16k] [--start-device-index <0..25>] [--verify-full] [--json]
  hack-image-store verify --image <path> [--json]
  hack-image-store inspect --store <dir> [--json]
  hack-image-store gc --store <dir> [--json]
  hack-image-store version [--json]
  hack-image-store --help

OPTIONS:
  --block-size <4k|16k>          Target EROFS block size for ingest/ingest-oci/plan-vmm (default: 16k)
  --ref <owner>                  Owner or image reference (default for ingest: {default_ref})
  --tar <path>                   Layer tar archive (repeatable in base-to-top order for plan-vmm)
  --start-device-index <0..25>   Starting virtio-blk device index for plan-vmm (default: 0 -> /dev/vda)
  --verify-full                  Run full EROFS inode/directory tree verification on every planned layer
  --platform <os/arch>           Optional platform selector for multi-arch OCI layouts
  --manifest <digest>            Optional manifest digest selector for OCI layouts
  --json                         Emit machine-readable JSON output",
        version = env!("CARGO_PKG_VERSION"),
        default_ref = DEFAULT_OWNER_REF,
    );
}

fn emit_json<T: Serialize>(value: &T) -> Result<(), String> {
    let serialized = serde_json::to_string_pretty(value)
        .map_err(|e| format!("failed to serialize JSON output: {e}"))?;
    println!("{serialized}");
    Ok(())
}

fn run_ingest(
    tar_path: &Path,
    store_dir: &Path,
    block_size: ErofsBlockSize,
    owner_ref: String,
    json: bool,
) -> Result<(), String> {
    let store = ErofsLayerStore::open(store_dir).map_err(|e| e.to_string())?;
    let tar_file = File::open(tar_path)
        .map_err(|e| format!("opening input tar archive '{}': {e}", tar_path.display()))?;
    let request = IngestLayerRequest::with_block_size(owner_ref, block_size);
    let result: IngestLayerResult = store
        .ingest_layer_stream(tar_file, &request)
        .map_err(|e| e.to_string())?;

    if json {
        let output = IngestOutput {
            diff_id: result.record.diff_id.clone(),
            compressed_digest: result.record.compressed_digest.clone(),
            block_size: result.record.block_size,
            block_size_bytes: result.record.block_size.bytes(),
            erofs_path: result.blob_path.display().to_string(),
            erofs_sha256: result.record.erofs_sha256.clone(),
            erofs_bytes: result.record.erofs_bytes,
            unpacked_bytes: result.record.unpacked_bytes,
            entry_count: result.record.entry_count,
            deduplicated: result.deduplicated,
            refs: result.record.refs.iter().cloned().collect(),
        };
        emit_json(&output)?;
    } else {
        println!(
            "status={} block_size={} diff_id={} erofs_bytes={} inodes={} path={}",
            if result.deduplicated {
                "deduplicated"
            } else {
                "ingested"
            },
            result.record.block_size.label(),
            result.record.diff_id,
            result.record.erofs_bytes,
            result.record.entry_count,
            result.blob_path.display()
        );
    }
    Ok(())
}

fn run_ingest_oci(
    layout_dir: &Path,
    store_dir: &Path,
    block_size: ErofsBlockSize,
    owner_ref: String,
    platform: Option<String>,
    manifest_digest: Option<String>,
    json: bool,
) -> Result<(), String> {
    let store = ErofsLayerStore::open(store_dir).map_err(|e| e.to_string())?;
    let mut options = OciIngestOptions::with_block_size(owner_ref, block_size);
    options.platform = Some(match platform {
        Some(platform) => platform,
        None => hack_image_store::oci_manifest::OciPlatform::host_linux()
            .ok_or_else(|| "unsupported host architecture; select --platform <os/arch>".to_owned())?
            .to_owned(),
    });
    options.manifest_digest = manifest_digest;

    let ingested: IngestedOciImage =
        ingest_oci_layout(&store, layout_dir, options).map_err(|e| e.to_string())?;

    if json {
        let output = IngestOciOutput {
            image_ref: ingested.prepared.image_ref.clone(),
            manifest_digest: ingested.manifest_digest.clone(),
            config_digest: ingested.config_digest.clone(),
            platform: ingested.platform.clone(),
            snapshot_key: ingested.prepared.snapshot_key.clone(),
            block_size: ingested.block_size,
            block_size_bytes: ingested.block_size.bytes(),
            layer_count: ingested.layers.len(),
            deduplicated_layers: ingested.deduplicated_layers,
            erofs_layers: ingested
                .prepared
                .erofs_layers
                .iter()
                .map(|p| p.display().to_string())
                .collect(),
            layers: ingested
                .layers
                .iter()
                .map(|l| IngestOciLayerOutput {
                    layer_index: l.layer_index,
                    diff_id: l.diff_id.clone(),
                    compressed_digest: l.compressed_digest.clone(),
                    media_type: l.media_type.clone(),
                    erofs_path: l.erofs_path.display().to_string(),
                    erofs_sha256: l.erofs_sha256.clone(),
                    erofs_bytes: l.erofs_bytes,
                    unpacked_bytes: l.unpacked_bytes,
                    entry_count: l.entry_count,
                    deduplicated: l.deduplicated,
                })
                .collect(),
            defaults: ingested.defaults,
        };
        emit_json(&output)?;
    } else {
        println!(
            "status=ingested_oci image_ref={} manifest={} platform={} block_size={} layers={} deduplicated={} snapshot_key={}",
            ingested.prepared.image_ref,
            ingested.manifest_digest,
            ingested.platform,
            ingested.block_size.label(),
            ingested.layers.len(),
            ingested.deduplicated_layers,
            ingested.prepared.snapshot_key,
        );
        for layer in &ingested.layers {
            println!(
                "  layer[{}] status={} diff_id={} erofs_bytes={} inodes={} path={}",
                layer.layer_index,
                if layer.deduplicated {
                    "deduplicated"
                } else {
                    "ingested"
                },
                layer.diff_id,
                layer.erofs_bytes,
                layer.entry_count,
                layer.erofs_path.display(),
            );
        }
    }
    Ok(())
}

fn run_plan_vmm(
    store_dir: &Path,
    image_ref: Option<String>,
    tars: &[PathBuf],
    block_size: ErofsBlockSize,
    start_device_index: usize,
    verify_full: bool,
    json: bool,
) -> Result<(), String> {
    let plan: VmmRootfsPlan = if tars.is_empty() {
        let Some(ref_name) = image_ref else {
            return Err("required flag '--ref <image-ref>' was not provided".to_owned());
        };
        if !store_dir.is_dir() {
            return Err(format!(
                "EROFS store directory '{}' does not exist",
                store_dir.display()
            ));
        }
        let store = ErofsLayerStore::open(store_dir).map_err(|e| e.to_string())?;
        VmmRootfsPlan::from_store_ref_with_options(
            &store,
            &ref_name,
            block_size,
            start_device_index,
            verify_full,
        )
        .map_err(|e| e.to_string())?
    } else {
        if tars.len() > MAX_VMM_ROOTFS_LAYERS {
            return Err(format!(
                "plan-vmm supports at most {MAX_VMM_ROOTFS_LAYERS} --tar layers (got {})",
                tars.len()
            ));
        }
        if start_device_index
            .checked_add(tars.len())
            .is_none_or(|end| end > MAX_VMM_ROOTFS_LAYERS)
        {
            return Err(format!(
                "start_device_index ({start_device_index}) + {} layers exceeds maximum of {MAX_VMM_ROOTFS_LAYERS} virtio-blk devices (/dev/vda../dev/vdz)",
                tars.len()
            ));
        }

        let store = ErofsLayerStore::open(store_dir).map_err(|e| e.to_string())?;
        let owner_ref = image_ref
            .clone()
            .unwrap_or_else(|| DEFAULT_OWNER_REF.to_owned());
        let mut diff_ids = Vec::with_capacity(tars.len());
        for tar_path in tars {
            let tar_file = File::open(tar_path)
                .map_err(|e| format!("opening input tar archive '{}': {e}", tar_path.display()))?;
            let request = IngestLayerRequest::with_block_size(owner_ref.clone(), block_size);
            let result = store
                .ingest_layer_stream(tar_file, &request)
                .map_err(|e| e.to_string())?;
            diff_ids.push(result.record.diff_id);
        }

        if let Some(ref ref_name) = image_ref {
            store
                .record_image(OciImageRecord {
                    image_ref: ref_name.clone(),
                    block_size,
                    layer_diff_ids: diff_ids.clone(),
                    manifest_digest: None,
                    config_digest: None,
                    platform: None,
                    created_unix_s: 0,
                })
                .map_err(|e| e.to_string())?;
        }

        let mut builder = VmmRootfsPlanBuilder::from_diff_ids(&store, diff_ids, block_size)
            .start_device_index(start_device_index)
            .verify_full_erofs(verify_full);
        if let Some(ref_name) = image_ref {
            builder = builder.image_ref(ref_name);
        }
        builder.build().map_err(|e| e.to_string())?
    };

    if json {
        emit_json(&plan)?;
    } else {
        println!(
            "image_ref={} block_size={} layers={} total_erofs_bytes={} erofs_devices={}",
            plan.image_ref.as_deref().unwrap_or("<anonymous>"),
            plan.block_size.label(),
            plan.layer_count,
            plan.total_erofs_bytes,
            plan.erofs_devices.join(","),
        );
        for disk in &plan.disks {
            println!(
                "  {} device={} oci_layer={} format={} ro={} bytes={} diff_id={} path={}",
                disk.id,
                disk.guest_device,
                disk.oci_layer_index,
                disk.format,
                disk.read_only,
                disk.erofs_bytes,
                disk.diff_id,
                disk.path.display(),
            );
        }
    }
    Ok(())
}

fn run_verify(image_path: &Path, json: bool) -> Result<(), String> {
    let summary: ErofsSummary = verify_erofs_image(image_path).map_err(|e| e.to_string())?;
    let block_size = summary.block_size_enum().ok_or_else(|| {
        format!(
            "unsupported EROFS block_size {} in '{}'",
            summary.block_size,
            image_path.display()
        )
    })?;
    let uuid = format_erofs_uuid(&summary.uuid);

    if json {
        let output = VerifyOutput {
            valid: true,
            image_path: image_path.display().to_string(),
            block_size,
            block_size_bytes: summary.block_size,
            blkszbits: block_size.blkszbits(),
            blocks: summary.blocks,
            image_bytes: summary.image_bytes,
            meta_blkaddr: summary.meta_blkaddr,
            root_nid: summary.root_nid,
            checksum: summary.checksum,
            uuid,
            inos: summary.inos,
            directories: summary.directories,
            regular_files: summary.regular_files,
            symlinks: summary.symlinks,
            whiteouts: summary.whiteouts,
            opaque_dirs: summary.opaque_dirs,
            total_file_bytes: summary.total_file_bytes,
        };
        emit_json(&output)?;
    } else {
        println!(
            "valid=true block_size={} ({} bytes) blocks={} image_bytes={} inos={} dirs={} files={} symlinks={} whiteouts={} opaque_dirs={} uuid={}",
            block_size.label(),
            summary.block_size,
            summary.blocks,
            summary.image_bytes,
            summary.inos,
            summary.directories,
            summary.regular_files,
            summary.symlinks,
            summary.whiteouts,
            summary.opaque_dirs,
            uuid
        );
    }
    Ok(())
}

fn run_inspect(store_dir: &Path, json: bool) -> Result<(), String> {
    let inspection: StoreInspection =
        ErofsLayerStore::inspect_root(store_dir).map_err(|e| e.to_string())?;
    if json {
        emit_json(&inspection)?;
    } else {
        let missing_blobs = inspection.layers.iter().filter(|l| !l.blob_exists).count();
        println!(
            "store={} schema_version={} layers={} (4k={} 16k={}) total_erofs_bytes={} missing_blobs={}",
            inspection.store_root.display(),
            inspection.schema_version,
            inspection.layer_count,
            inspection.layers_4k,
            inspection.layers_16k,
            inspection.total_erofs_bytes,
            missing_blobs,
        );
        for layer in &inspection.layers {
            println!(
                "  {} block_size={} bytes={} inodes={} refs={} blob_exists={} path={}",
                layer.record.diff_id,
                layer.record.block_size.label(),
                layer.record.erofs_bytes,
                layer.record.entry_count,
                layer.record.refs.len(),
                layer.blob_exists,
                layer.blob_path.display()
            );
        }
    }
    Ok(())
}

fn run_gc(store_dir: &Path, json: bool) -> Result<(), String> {
    let store = ErofsLayerStore::open(store_dir).map_err(|e| e.to_string())?;
    let report: GcReport = store.gc_unreferenced().map_err(|e| e.to_string())?;
    if json {
        emit_json(&report)?;
    } else {
        println!(
            "removed_layers={} removed_orphan_blobs={} removed_orphan_temps={} reclaimed_bytes={}",
            report.removed_layer_keys.len(),
            report.removed_orphan_blobs,
            report.removed_orphan_temps,
            report.reclaimed_bytes,
        );
    }
    Ok(())
}

fn main() -> ExitCode {
    let command = match parse_args(env::args().skip(1)) {
        Ok(cmd) => cmd,
        Err(message) => {
            eprintln!("error: {message}");
            eprintln!("Run 'hack-image-store --help' for usage.");
            return ExitCode::from(2);
        }
    };

    let result = match command {
        Command::Help => {
            print_usage();
            Ok(())
        }
        Command::Version { json } => {
            let output = VersionOutput {
                name: "hack-image-store",
                version: env!("CARGO_PKG_VERSION"),
            };
            if json {
                emit_json(&output)
            } else {
                println!("{} {}", output.name, output.version);
                Ok(())
            }
        }
        Command::Ingest {
            tar,
            store,
            block_size,
            owner_ref,
            json,
        } => run_ingest(&tar, &store, block_size, owner_ref, json),
        Command::IngestOci {
            layout,
            store,
            block_size,
            owner_ref,
            platform,
            manifest_digest,
            json,
        } => run_ingest_oci(
            &layout,
            &store,
            block_size,
            owner_ref,
            platform,
            manifest_digest,
            json,
        ),
        Command::PlanVmm {
            store,
            image_ref,
            tars,
            block_size,
            start_device_index,
            verify_full,
            json,
        } => run_plan_vmm(
            &store,
            image_ref,
            &tars,
            block_size,
            start_device_index,
            verify_full,
            json,
        ),
        Command::Verify { image, json } => run_verify(&image, json),
        Command::Inspect { store, json } => run_inspect(&store, json),
        Command::Gc { store, json } => run_gc(&store, json),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vec_s(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parse_ingest_defaults_and_overrides() {
        let cmd = parse_args(vec_s(&[
            "ingest",
            "--tar",
            "a.tar",
            "--store",
            "/tmp/store",
        ]))
        .expect("parse ingest defaults");
        assert_eq!(
            cmd,
            Command::Ingest {
                tar: PathBuf::from("a.tar"),
                store: PathBuf::from("/tmp/store"),
                block_size: ErofsBlockSize::Kib16,
                owner_ref: "cli".to_owned(),
                json: false,
            }
        );

        let cmd_4k = parse_args(vec_s(&[
            "ingest",
            "--tar=layer.tar.gz",
            "--store=/var/store",
            "--block-size=4k",
            "--ref=img:dev",
            "--json",
        ]))
        .expect("parse ingest 4k");
        assert_eq!(
            cmd_4k,
            Command::Ingest {
                tar: PathBuf::from("layer.tar.gz"),
                store: PathBuf::from("/var/store"),
                block_size: ErofsBlockSize::Kib4,
                owner_ref: "img:dev".to_owned(),
                json: true,
            }
        );
    }

    #[test]
    fn parse_ingest_oci_defaults_and_overrides() {
        let cmd = parse_args(vec_s(&[
            "ingest-oci",
            "--layout",
            "/tmp/oci",
            "--store",
            "/tmp/store",
        ]))
        .expect("parse ingest-oci defaults");
        assert_eq!(
            cmd,
            Command::IngestOci {
                layout: PathBuf::from("/tmp/oci"),
                store: PathBuf::from("/tmp/store"),
                block_size: ErofsBlockSize::Kib16,
                owner_ref: "cli".to_owned(),
                platform: None,
                manifest_digest: None,
                json: false,
            }
        );

        let cmd_full = parse_args(vec_s(&[
            "ingest-oci",
            "--layout=/oci/app",
            "--store=/var/store",
            "--block-size=4k",
            "--ref=img:oci-app",
            "--platform=linux/arm64",
            "--manifest=sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "--json",
        ]))
        .expect("parse ingest-oci full");
        assert_eq!(
            cmd_full,
            Command::IngestOci {
                layout: PathBuf::from("/oci/app"),
                store: PathBuf::from("/var/store"),
                block_size: ErofsBlockSize::Kib4,
                owner_ref: "img:oci-app".to_owned(),
                platform: Some("linux/arm64".to_owned()),
                manifest_digest: Some(
                    "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                        .to_owned()
                ),
                json: true,
            }
        );
        assert!(parse_args(vec_s(&["ingest-oci", "--store", "/s"])).is_err());
        assert!(parse_args(vec_s(&["ingest-oci", "--layout", "/l"])).is_err());
    }

    #[test]
    fn parse_plan_vmm_defaults_overrides_and_errors() {
        let cmd_ref = parse_args(vec_s(&[
            "plan-vmm",
            "--store",
            "/tmp/store",
            "--ref",
            "ghcr.io/hack/app:v1",
        ]))
        .expect("parse plan-vmm ref");
        assert_eq!(
            cmd_ref,
            Command::PlanVmm {
                store: PathBuf::from("/tmp/store"),
                image_ref: Some("ghcr.io/hack/app:v1".to_owned()),
                tars: Vec::new(),
                block_size: ErofsBlockSize::Kib16,
                start_device_index: 0,
                verify_full: false,
                json: false,
            }
        );

        let cmd_tars = parse_args(vec_s(&[
            "plan-vmm",
            "--store=/var/store",
            "--tar=base.tar.gz",
            "--tar",
            "mid.tar.zst",
            "--tar=top.tar",
            "--ref=app:stack",
            "--block-size=4k",
            "--start-device-index=2",
            "--verify-full",
            "--json",
        ]))
        .expect("parse plan-vmm multi-tar");
        assert_eq!(
            cmd_tars,
            Command::PlanVmm {
                store: PathBuf::from("/var/store"),
                image_ref: Some("app:stack".to_owned()),
                tars: vec![
                    PathBuf::from("base.tar.gz"),
                    PathBuf::from("mid.tar.zst"),
                    PathBuf::from("top.tar"),
                ],
                block_size: ErofsBlockSize::Kib4,
                start_device_index: 2,
                verify_full: true,
                json: true,
            }
        );

        // Missing both --ref and --tar -> error.
        assert!(parse_args(vec_s(&["plan-vmm", "--store", "/s"])).is_err());
        // Missing --store -> error.
        assert!(parse_args(vec_s(&["plan-vmm", "--ref", "app:v1"])).is_err());
        // Invalid start-device-index (>= 26 or non-numeric) -> error.
        assert!(
            parse_args(vec_s(&[
                "plan-vmm",
                "--store",
                "/s",
                "--ref",
                "app:v1",
                "--start-device-index",
                "26"
            ]))
            .is_err()
        );
        assert!(
            parse_args(vec_s(&[
                "plan-vmm",
                "--store",
                "/s",
                "--ref",
                "app:v1",
                "--start-device-index",
                "abc"
            ]))
            .is_err()
        );
    }

    #[test]
    fn parse_verify_inspect_gc_and_errors() {
        assert_eq!(
            parse_args(vec_s(&["verify", "--image", "layer.erofs", "--json"])).expect("verify"),
            Command::Verify {
                image: PathBuf::from("layer.erofs"),
                json: true,
            }
        );
        assert_eq!(
            parse_args(vec_s(&["inspect", "--store", "/s"])).expect("inspect"),
            Command::Inspect {
                store: PathBuf::from("/s"),
                json: false,
            }
        );
        assert_eq!(
            parse_args(vec_s(&["gc", "--store", "/s", "--json"])).expect("gc"),
            Command::Gc {
                store: PathBuf::from("/s"),
                json: true,
            }
        );
        assert!(parse_args(vec_s(&["ingest", "--tar", "a.tar"])).is_err());
        assert!(
            parse_args(vec_s(&[
                "ingest",
                "--tar",
                "a.tar",
                "--store",
                "/s",
                "--block-size",
                "8k"
            ]))
            .is_err()
        );
        assert!(parse_args(vec_s(&["bogus"])).is_err());
    }
}
