use flate2::Compression;
use flate2::write::GzEncoder;
use hack_image_store::{
    ErofsBlockSize, ErofsLayerStore, GcOptions, OCI_IMAGE_CONFIG_MEDIA_TYPE,
    OCI_IMAGE_INDEX_MEDIA_TYPE, OCI_IMAGE_MANIFEST_MEDIA_TYPE, OCI_LAYER_TAR_GZIP_MEDIA_TYPE,
    OCI_LAYER_TAR_MEDIA_TYPE, OciImageRecord, OciIngestOptions, StoreError, VmmStackPlan,
    format_sha256_digest, ingest_oci_archive_tar, read_erofs_file,
};
use ruzstd::encoding::{CompressionLevel, compress_to_vec};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn cli_bin() -> &'static str {
    env!("CARGO_BIN_EXE_hack-image-store")
}

fn temp_dir(name: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "hack-image-store-ws2-{name}-{}-{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn sha256_digest(bytes: &[u8]) -> String {
    format_sha256_digest(&Sha256::digest(bytes))
}

fn sha256_hex(bytes: &[u8]) -> String {
    sha256_digest(bytes)
        .strip_prefix("sha256:")
        .expect("sha256 prefix")
        .to_owned()
}

fn build_tar(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for (path, data) in files {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(0);
        header.set_cksum();
        builder.append_data(&mut header, path, *data).unwrap();
    }
    builder.into_inner().unwrap()
}

fn gzip_bytes(data: &[u8]) -> Vec<u8> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(data).unwrap();
    enc.finish().unwrap()
}

fn zstd_bytes(data: &[u8]) -> Vec<u8> {
    compress_to_vec(data, CompressionLevel::Fastest)
}

/// Build a Docker Save archive tarball matching the exact structure produced by
/// `packages/runtime-core/src/provider/registry_image.rs`:
///   - `<config_hex>.json`
///   - `layer-0.<ext>`, `layer-1.<ext>`, ...
///   - `manifest.json`
fn build_docker_save_tar(
    os: &str,
    arch: &str,
    layers: &[(&str, Vec<u8>, String)], // (filename, encoded_bytes, diff_id)
    repo_tags: &[&str],
) -> Vec<u8> {
    let diff_ids: Vec<String> = layers.iter().map(|(_, _, d)| d.clone()).collect();
    let config_bytes = serde_json::to_vec(&json!({
        "architecture": arch,
        "os": os,
        "config": {
            "Env": ["PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"],
            "Cmd": ["/bin/sh"],
            "WorkingDir": "/app",
        },
        "rootfs": {
            "type": "layers",
            "diff_ids": diff_ids,
        }
    }))
    .unwrap();
    let config_hex = sha256_hex(&config_bytes);
    let config_name = format!("{config_hex}.json");
    let layer_names: Vec<&str> = layers.iter().map(|(name, _, _)| *name).collect();
    let manifest_bytes = serde_json::to_vec(&json!([{
        "Config": config_name,
        "Layers": layer_names,
        "RepoTags": repo_tags,
    }]))
    .unwrap();

    let mut entries: Vec<(&str, &[u8])> = Vec::with_capacity(layers.len() + 2);
    entries.push((&config_name, &config_bytes));
    for (name, bytes, _) in layers {
        entries.push((name, bytes.as_slice()));
    }
    entries.push(("manifest.json", &manifest_bytes));
    build_tar(&entries)
}

/// Build a standard OCI Image Layout `.tar.gz` archive (`oci-layout` + `index.json` + `blobs/sha256/*`).
fn build_oci_layout_tar_gz(
    os: &str,
    arch: &str,
    layers: &[(&str, Vec<u8>, String)], // (media_type, encoded_bytes, diff_id)
    ref_annotation: &str,
) -> Vec<u8> {
    let diff_ids: Vec<String> = layers.iter().map(|(_, _, d)| d.clone()).collect();
    let config_bytes = serde_json::to_vec(&json!({
        "architecture": arch,
        "os": os,
        "config": {
            "Cmd": ["/usr/bin/app"],
            "WorkingDir": "/srv",
        },
        "rootfs": {
            "type": "layers",
            "diff_ids": diff_ids,
        }
    }))
    .unwrap();
    let config_digest = sha256_digest(&config_bytes);
    let config_hex = sha256_hex(&config_bytes);

    let mut layer_descriptors = Vec::new();
    let mut blob_entries: Vec<(String, Vec<u8>)> = Vec::new();
    blob_entries.push((format!("blobs/sha256/{config_hex}"), config_bytes.clone()));

    for (media_type, bytes, _) in layers {
        let comp_digest = sha256_digest(bytes);
        let comp_hex = sha256_hex(bytes);
        layer_descriptors.push(json!({
            "mediaType": media_type,
            "digest": comp_digest,
            "size": bytes.len(),
        }));
        blob_entries.push((format!("blobs/sha256/{comp_hex}"), bytes.clone()));
    }

    let manifest_bytes = serde_json::to_vec(&json!({
        "schemaVersion": 2,
        "mediaType": OCI_IMAGE_MANIFEST_MEDIA_TYPE,
        "config": {
            "mediaType": OCI_IMAGE_CONFIG_MEDIA_TYPE,
            "digest": config_digest,
            "size": config_bytes.len(),
        },
        "layers": layer_descriptors,
    }))
    .unwrap();
    let manifest_digest = sha256_digest(&manifest_bytes);
    let manifest_hex = sha256_hex(&manifest_bytes);
    blob_entries.push((
        format!("blobs/sha256/{manifest_hex}"),
        manifest_bytes.clone(),
    ));

    let index_bytes = serde_json::to_vec(&json!({
        "schemaVersion": 2,
        "mediaType": OCI_IMAGE_INDEX_MEDIA_TYPE,
        "manifests": [{
            "mediaType": OCI_IMAGE_MANIFEST_MEDIA_TYPE,
            "digest": manifest_digest,
            "size": manifest_bytes.len(),
            "platform": { "os": os, "architecture": arch },
            "annotations": {
                "org.opencontainers.image.ref.name": ref_annotation,
            },
        }],
    }))
    .unwrap();
    let layout_bytes = br#"{"imageLayoutVersion":"1.0.0"}"#.to_vec();

    let mut owned: Vec<(String, Vec<u8>)> = Vec::new();
    owned.push(("oci-layout".to_owned(), layout_bytes));
    owned.push(("index.json".to_owned(), index_bytes));
    owned.extend(blob_entries);

    let refs: Vec<(&str, &[u8])> = owned
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_slice()))
        .collect();
    gzip_bytes(&build_tar(&refs))
}

#[test]
fn cli_ingest_oci_archive_docker_save_and_oci_layout_roundtrip_into_plan_stack() {
    let root = temp_dir("archive-roundtrip");
    let store_dir = root.join("store");

    // Shared Alpine base layer + service-specific layers across 3 images.
    let base_raw = build_tar(&[
        ("etc/alpine-release", b"3.21.0\n"),
        ("etc/shared.conf", b"origin=base\n"),
    ]);
    let base_diff = sha256_digest(&base_raw);
    let base_gz = gzip_bytes(&base_raw);

    let pg_raw = build_tar(&[
        ("usr/bin/postgres", &[0x50u8; 8_000]),
        ("etc/shared.conf", b"origin=postgres\n"),
    ]);
    let pg_diff = sha256_digest(&pg_raw);
    let pg_zst = zstd_bytes(&pg_raw);

    let redis_raw = build_tar(&[("usr/bin/redis-server", &[0x52u8; 5_000])]);
    let redis_diff = sha256_digest(&redis_raw);
    let redis_gz = gzip_bytes(&redis_raw);

    let bun_raw = build_tar(&[("usr/bin/bun", &[0x42u8; 6_000])]);
    let bun_diff = sha256_digest(&bun_raw);

    // 1. Plain Docker-save tarball (exact format produced by `registry_image.rs`): postgres
    let pg_archive = root.join("postgres.tar");
    fs::write(
        &pg_archive,
        build_docker_save_tar(
            "linux",
            "arm64",
            &[
                ("layer-0.tar.gz", base_gz.clone(), base_diff.clone()),
                ("layer-1.tar.zst", pg_zst, pg_diff.clone()),
            ],
            &[],
        ),
    )
    .unwrap();

    // 2. Gzip-compressed Docker-save tarball (.tar.gz): redis (shares base layer!)
    let redis_archive = root.join("redis.tar.gz");
    fs::write(
        &redis_archive,
        gzip_bytes(&build_docker_save_tar(
            "linux",
            "arm64",
            &[
                ("layer-0.tar.gz", base_gz.clone(), base_diff.clone()),
                ("layer-1.tar.gz", redis_gz, redis_diff.clone()),
            ],
            &["redis:8-alpine"],
        )),
    )
    .unwrap();

    // 3. Standard OCI Image Layout .tar.gz archive: bun (also shares base layer!)
    let bun_archive = root.join("bun.oci.tar.gz");
    fs::write(
        &bun_archive,
        build_oci_layout_tar_gz(
            "linux",
            "arm64",
            &[
                (
                    OCI_LAYER_TAR_GZIP_MEDIA_TYPE,
                    base_gz.clone(),
                    base_diff.clone(),
                ),
                (OCI_LAYER_TAR_MEDIA_TYPE, bun_raw, bun_diff.clone()),
            ],
            "oven/bun:1.4.4-alpine",
        ),
    )
    .unwrap();

    // 4. Zstd-compressed Docker-save archive (.tar.zst): caddy (also shares base layer!)
    let caddy_raw = build_tar(&[("usr/bin/caddy", &[0x43u8; 4_500])]);
    let caddy_diff = sha256_digest(&caddy_raw);
    let caddy_archive = root.join("caddy.tar.zst");
    fs::write(
        &caddy_archive,
        zstd_bytes(&build_docker_save_tar(
            "linux",
            "arm64",
            &[
                ("layer-0.tar.gz", base_gz, base_diff.clone()),
                ("layer-1.tar", caddy_raw, caddy_diff),
            ],
            &["caddy:2-alpine"],
        )),
    )
    .unwrap();

    // Ingest all four archives (.tar, .tar.gz, OCI .tar.gz, .tar.zst) via CLI `ingest-oci-archive`.
    for (archive, image_ref, expected_dedup) in [
        (&pg_archive, "postgres:17-alpine", 0usize),
        (&redis_archive, "redis:8-alpine", 1usize),
        (&bun_archive, "oven/bun:1.4.4-alpine", 1usize),
        (&caddy_archive, "caddy:2-alpine", 1usize),
    ] {
        let out = Command::new(cli_bin())
            .args([
                "ingest-oci-archive",
                "--store",
                store_dir.to_str().unwrap(),
                "--archive",
                archive.to_str().unwrap(),
                "--ref",
                image_ref,
                "--platform",
                "linux/arm64",
                "--block-size",
                "4k",
                "--json",
            ])
            .output()
            .expect("run ingest-oci-archive");
        assert!(
            out.status.success(),
            "ingest-oci-archive failed for {image_ref}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let parsed: Value = serde_json::from_slice(&out.stdout).expect("parse ingest JSON");
        assert_eq!(parsed["image_ref"], image_ref);
        assert_eq!(parsed["block_size"], "4k");
        assert_eq!(parsed["layer_count"], 2);
        assert_eq!(parsed["deduplicated_layers"], expected_dedup);
        assert_eq!(parsed["platform"], "linux/arm64");
    }

    // Plan the unified multi-image stack via CLI `plan-stack --verify-erofs --json`.
    let stack_out = Command::new(cli_bin())
        .args([
            "plan-stack",
            "--store",
            store_dir.to_str().unwrap(),
            "--ref",
            "postgres:17-alpine",
            "--ref",
            "redis:8-alpine",
            "--ref",
            "oven/bun:1.4.4-alpine",
            "--ref",
            "caddy:2-alpine",
            "--block-size",
            "4k",
            "--verify-erofs",
            "--json",
        ])
        .output()
        .expect("run plan-stack");
    assert!(
        stack_out.status.success(),
        "plan-stack failed: {}",
        String::from_utf8_lossy(&stack_out.stderr)
    );
    let plan: VmmStackPlan =
        serde_json::from_slice(&stack_out.stdout).expect("deserialize VmmStackPlan");

    assert_eq!(plan.block_size, ErofsBlockSize::Kib4);
    assert_eq!(plan.unique_layer_count, 5);
    assert_eq!(plan.total_layer_references, 8);
    assert_eq!(plan.deduplicated_layers_saved, 3);
    assert_eq!(plan.disks.len(), 5);
    assert_eq!(plan.disks[0].guest_device, "/dev/vda");
    assert_eq!(plan.disks[0].diff_id, base_diff);
    assert_eq!(plan.disks[0].reference_count, 4);
    assert_eq!(plan.deduplicated_bytes_saved, plan.disks[0].erofs_bytes * 3);

    // Every image's topmost-first OverlayFS `erofs_devices` points back to the shared /dev/vda base!
    assert_eq!(plan.images[0].image_ref, "postgres:17-alpine");
    assert_eq!(
        plan.images[0].erofs_devices,
        vec!["/dev/vdb".to_owned(), "/dev/vda".to_owned()]
    );
    assert_eq!(plan.images[1].image_ref, "redis:8-alpine");
    assert_eq!(
        plan.images[1].erofs_devices,
        vec!["/dev/vdc".to_owned(), "/dev/vda".to_owned()]
    );
    assert_eq!(plan.images[2].image_ref, "oven/bun:1.4.4-alpine");
    assert_eq!(
        plan.images[2].erofs_devices,
        vec!["/dev/vdd".to_owned(), "/dev/vda".to_owned()]
    );
    assert_eq!(plan.images[3].image_ref, "caddy:2-alpine");
    assert_eq!(
        plan.images[3].erofs_devices,
        vec!["/dev/vde".to_owned(), "/dev/vda".to_owned()]
    );

    // Confirm real file data inside the planned EROFS disks.
    assert_eq!(
        read_erofs_file(&plan.disks[0].path, "etc/alpine-release").unwrap(),
        b"3.21.0\n"
    );
    assert_eq!(
        read_erofs_file(&plan.disks[1].path, "etc/shared.conf").unwrap(),
        b"origin=postgres\n"
    );
    assert_eq!(
        read_erofs_file(&plan.disks[2].path, "usr/bin/redis-server")
            .unwrap()
            .len(),
        5_000
    );
    assert_eq!(
        read_erofs_file(&plan.disks[3].path, "usr/bin/bun")
            .unwrap()
            .len(),
        6_000
    );
    assert_eq!(
        read_erofs_file(&plan.disks[4].path, "usr/bin/caddy")
            .unwrap()
            .len(),
        4_500
    );

    // Duplicate --ref fails closed with non-zero exit code.
    let dup_out = Command::new(cli_bin())
        .args([
            "plan-stack",
            "--store",
            store_dir.to_str().unwrap(),
            "--ref",
            "redis:8-alpine",
            "--ref",
            "redis:8-alpine",
            "--block-size",
            "4k",
        ])
        .output()
        .expect("run plan-stack dup");
    assert!(!dup_out.status.success());
    assert!(
        String::from_utf8_lossy(&dup_out.stderr).contains("duplicate image reference"),
        "stderr: {}",
        String::from_utf8_lossy(&dup_out.stderr)
    );

    // Unknown --ref fails closed.
    let missing_out = Command::new(cli_bin())
        .args([
            "plan-stack",
            "--store",
            store_dir.to_str().unwrap(),
            "--ref",
            "does-not-exist:latest",
            "--block-size",
            "4k",
        ])
        .output()
        .expect("run plan-stack missing");
    assert!(!missing_out.status.success());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ingest_oci_archive_rejects_corrupt_digests_path_traversal_and_symlinks() {
    let root = temp_dir("archive-security");
    let store = ErofsLayerStore::open(root.join("store")).expect("open store");

    let layer_raw = build_tar(&[("etc/hello.txt", b"hello\n")]);
    let real_diff = sha256_digest(&layer_raw);
    let wrong_diff = format!("sha256:{}", "a".repeat(64));

    // 1. Corrupt layer diff_id mismatch must fail closed with DigestMismatch.
    let bad_layer_tar = root.join("bad-layer.tar");
    fs::write(
        &bad_layer_tar,
        build_docker_save_tar(
            "linux",
            "arm64",
            &[("layer-0.tar.gz", gzip_bytes(&layer_raw), wrong_diff)],
            &["bad:layer"],
        ),
    )
    .unwrap();
    let err = ingest_oci_archive_tar(
        &store,
        &bad_layer_tar,
        OciIngestOptions::with_block_size("bad:layer", ErofsBlockSize::Kib4),
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            StoreError::DigestMismatch {
                kind: "diff_id",
                ..
            }
        ),
        "expected diff_id DigestMismatch, got: {err:?}"
    );
    assert!(store.list_images().unwrap().is_empty());

    // 2. Corrupt config SHA-256 filename digest must fail closed with DigestMismatch.
    let config_bytes = serde_json::to_vec(&json!({
        "architecture": "arm64",
        "os": "linux",
        "rootfs": { "type": "layers", "diff_ids": [real_diff.clone()] }
    }))
    .unwrap();
    let bogus_config_name = format!("{}.json", "b".repeat(64));
    let manifest_bytes = serde_json::to_vec(&json!([{
        "Config": bogus_config_name,
        "Layers": ["layer-0.tar"],
        "RepoTags": ["bad:config"],
    }]))
    .unwrap();
    let bad_cfg_tar = root.join("bad-config.tar");
    fs::write(
        &bad_cfg_tar,
        build_tar(&[
            (&bogus_config_name, &config_bytes),
            ("layer-0.tar", &layer_raw),
            ("manifest.json", &manifest_bytes),
        ]),
    )
    .unwrap();
    let err_cfg = ingest_oci_archive_tar(
        &store,
        &bad_cfg_tar,
        OciIngestOptions::with_block_size("bad:config", ErofsBlockSize::Kib4),
    )
    .unwrap_err();
    assert!(
        matches!(
            err_cfg,
            StoreError::DigestMismatch {
                kind: "config_digest",
                ..
            }
        ),
        "expected config_digest DigestMismatch, got: {err_cfg:?}"
    );

    // 3. Archive member path traversal (`../escape.json`) must fail closed.
    let mut traversal_builder = tar::Builder::new(Vec::new());
    let mut hdr = tar::Header::new_gnu();
    hdr.set_entry_type(tar::EntryType::Regular);
    hdr.set_size(4);
    hdr.set_mode(0o644);
    // Write raw header name bytes directly to bypass tar::Builder's client-side `..` guard.
    hdr.as_gnu_mut().unwrap().name[..14].copy_from_slice(b"../escape.json");
    hdr.set_cksum();
    traversal_builder.append(&hdr, &b"evil"[..]).unwrap();
    let traversal_tar = root.join("traversal.tar");
    fs::write(&traversal_tar, traversal_builder.into_inner().unwrap()).unwrap();
    let err_trav = ingest_oci_archive_tar(
        &store,
        &traversal_tar,
        OciIngestOptions::with_block_size("bad:trav", ErofsBlockSize::Kib4),
    )
    .unwrap_err();
    assert!(
        matches!(err_trav, StoreError::UnsafeTarPath { .. }),
        "expected UnsafeTarPath, got: {err_trav:?}"
    );

    // 4. Symlink member inside archive must fail closed.
    let mut symlink_builder = tar::Builder::new(Vec::new());
    let mut shdr = tar::Header::new_gnu();
    shdr.set_entry_type(tar::EntryType::Symlink);
    shdr.set_size(0);
    shdr.set_mode(0o777);
    shdr.set_cksum();
    symlink_builder
        .append_link(&mut shdr, "manifest.json", "/etc/passwd")
        .unwrap();
    let symlink_tar = root.join("symlink.tar");
    fs::write(&symlink_tar, symlink_builder.into_inner().unwrap()).unwrap();
    let err_sym = ingest_oci_archive_tar(
        &store,
        &symlink_tar,
        OciIngestOptions::with_block_size("bad:sym", ErofsBlockSize::Kib4),
    )
    .unwrap_err();
    assert!(
        matches!(err_sym, StoreError::InvalidManifest { .. }),
        "expected InvalidManifest for symlink, got: {err_sym:?}"
    );

    // 5. Platform mismatch must fail closed.
    let wrong_plat_tar = root.join("amd64.tar");
    fs::write(
        &wrong_plat_tar,
        build_docker_save_tar(
            "linux",
            "amd64",
            &[("layer-0.tar", layer_raw, real_diff)],
            &["wrong:plat"],
        ),
    )
    .unwrap();
    let mut opts = OciIngestOptions::with_block_size("wrong:plat", ErofsBlockSize::Kib4);
    opts.platform = Some("linux/arm64".to_owned());
    let err_plat = ingest_oci_archive_tar(&store, &wrong_plat_tar, opts).unwrap_err();
    assert!(
        matches!(err_plat, StoreError::InvalidManifest { .. }),
        "expected InvalidManifest for platform mismatch, got: {err_plat:?}"
    );

    // Verify RAII cleanup left zero leftover `oci-archive-*` extraction dirs in `<store>/tmp/`.
    let tmp_entries: Vec<_> = fs::read_dir(root.join("store").join("tmp"))
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    assert!(
        tmp_entries.is_empty(),
        "expected empty tmp/ after failed archive ingests, found: {tmp_entries:?}"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cli_gc_pinned_safe_budget_eviction_shared_layers_orphans_and_dry_run() {
    let root = temp_dir("cli-gc-pinned");
    let store_dir = root.join("store");

    let base_raw = build_tar(&[("etc/base.txt", b"shared-base\n")]);
    let base_diff = sha256_digest(&base_raw);
    let base_gz = gzip_bytes(&base_raw);

    let app_old_raw = build_tar(&[("app/old.dat", &[0x11u8; 8_000])]);
    let app_old_diff = sha256_digest(&app_old_raw);

    let app_keep_raw = build_tar(&[("app/keep.dat", &[0x22u8; 8_000])]);
    let app_keep_diff = sha256_digest(&app_keep_raw);

    let old_archive = root.join("old.tar");
    fs::write(
        &old_archive,
        build_docker_save_tar(
            "linux",
            "arm64",
            &[
                ("layer-0.tar.gz", base_gz.clone(), base_diff.clone()),
                ("layer-1.tar", app_old_raw, app_old_diff.clone()),
            ],
            &[],
        ),
    )
    .unwrap();

    let keep_archive = root.join("keep.tar");
    fs::write(
        &keep_archive,
        build_docker_save_tar(
            "linux",
            "arm64",
            &[
                ("layer-0.tar.gz", base_gz, base_diff.clone()),
                ("layer-1.tar", app_keep_raw, app_keep_diff.clone()),
            ],
            &[],
        ),
    )
    .unwrap();

    // Ingest both via CLI.
    for (archive, image_ref) in [(&old_archive, "svc:old"), (&keep_archive, "svc:pinned")] {
        let out = Command::new(cli_bin())
            .args([
                "ingest-oci-archive",
                "--store",
                store_dir.to_str().unwrap(),
                "--archive",
                archive.to_str().unwrap(),
                "--ref",
                image_ref,
                "--platform",
                "linux/arm64",
                "--block-size",
                "4k",
                "--json",
            ])
            .output()
            .expect("ingest archive");
        assert!(
            out.status.success(),
            "ingest-oci-archive failed for {image_ref}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // Stamp deterministic creation times: svc:pinned is OLDER (100), svc:old is NEWER (200),
    // proving pinning overrides age-based eviction!
    let store = ErofsLayerStore::open(&store_dir).unwrap();
    store
        .record_image(OciImageRecord {
            image_ref: "svc:pinned".to_owned(),
            block_size: ErofsBlockSize::Kib4,
            layer_diff_ids: vec![base_diff.clone(), app_keep_diff.clone()],
            manifest_digest: None,
            config_digest: None,
            platform: Some("linux/arm64".to_owned()),
            created_unix_s: 100,
        })
        .unwrap();
    store
        .record_image(OciImageRecord {
            image_ref: "svc:old".to_owned(),
            block_size: ErofsBlockSize::Kib4,
            layer_diff_ids: vec![base_diff.clone(), app_old_diff.clone()],
            manifest_digest: None,
            config_digest: None,
            platform: Some("linux/arm64".to_owned()),
            created_unix_s: 200,
        })
        .unwrap();

    // Plant an orphan `.erofs` blob in blobs/sha256/.
    let orphan_name = format!("{}.4k.erofs", "c".repeat(64));
    let orphan_path = store_dir.join("blobs").join("sha256").join(&orphan_name);
    fs::write(&orphan_path, vec![0u8; 4096]).unwrap();

    let index_before = fs::read(store_dir.join("index.json")).unwrap();

    // 1. CLI `gc --max-bytes 0 --pin-ref svc:pinned --dry-run --json` must make ZERO mutations.
    let dry_out = Command::new(cli_bin())
        .args([
            "gc",
            "--store",
            store_dir.to_str().unwrap(),
            "--max-bytes",
            "0",
            "--pin-ref",
            "svc:pinned",
            "--dry-run",
            "--json",
        ])
        .output()
        .expect("run gc dry-run");
    assert!(
        dry_out.status.success(),
        "gc dry-run failed: {}",
        String::from_utf8_lossy(&dry_out.stderr)
    );
    let dry_json: Value = serde_json::from_slice(&dry_out.stdout).unwrap();
    assert_eq!(dry_json["dry_run"], true);
    assert_eq!(dry_json["removed_images"], json!(["svc:old@4k"]));
    assert_eq!(dry_json["retained_images"], json!(["svc:pinned@4k"]));
    assert_eq!(
        dry_json["pinned_images_protected"],
        json!(["svc:pinned@4k"])
    );
    assert_eq!(dry_json["removed_orphan_blobs"], 1);
    assert!(orphan_path.exists(), "dry-run must not delete orphan blob");
    assert_eq!(
        fs::read(store_dir.join("index.json")).unwrap(),
        index_before,
        "dry-run must not touch index.json"
    );

    // 2. Live CLI `gc --max-bytes 0 --pin-ref svc:pinned --json` evicts `svc:old`, removes orphan,
    //    and preserves `svc:pinned` AND the shared base layer!
    let live_out = Command::new(cli_bin())
        .args([
            "gc",
            "--store",
            store_dir.to_str().unwrap(),
            "--max-bytes",
            "0",
            "--pin-ref",
            "svc:pinned",
            "--json",
        ])
        .output()
        .expect("run gc live");
    assert!(
        live_out.status.success(),
        "gc live failed: {}",
        String::from_utf8_lossy(&live_out.stderr)
    );
    let live_json: Value = serde_json::from_slice(&live_out.stdout).unwrap();
    assert_eq!(live_json["dry_run"], false);
    assert_eq!(live_json["removed_images"], json!(["svc:old@4k"]));
    assert_eq!(live_json["retained_images"], json!(["svc:pinned@4k"]));
    assert_eq!(
        live_json["pinned_images_protected"],
        json!(["svc:pinned@4k"])
    );
    assert_eq!(live_json["removed_orphan_blobs"], 1);
    assert_eq!(
        live_json["before_bytes"].as_u64().unwrap() - live_json["after_bytes"].as_u64().unwrap(),
        live_json["freed_bytes"].as_u64().unwrap()
    );
    assert!(!orphan_path.exists());

    // 3. Surviving pinned image MUST still plan cleanly with `--verify-erofs` (proving shared base
    //    layer was preserved intact!).
    let plan_after = Command::new(cli_bin())
        .args([
            "plan-stack",
            "--store",
            store_dir.to_str().unwrap(),
            "--ref",
            "svc:pinned",
            "--block-size",
            "4k",
            "--verify-erofs",
            "--json",
        ])
        .output()
        .expect("plan-stack after gc");
    assert!(
        plan_after.status.success(),
        "plan-stack after gc failed: {}",
        String::from_utf8_lossy(&plan_after.stderr)
    );
    let plan: VmmStackPlan = serde_json::from_slice(&plan_after.stdout).unwrap();
    assert_eq!(plan.unique_layer_count, 2);
    assert_eq!(plan.disks[0].diff_id, base_diff);
    assert_eq!(plan.disks[1].diff_id, app_keep_diff);

    // Verify library `store.gc(GcOptions::default())` on clean store is a no-op.
    let mut reopened = ErofsLayerStore::open(&store_dir).unwrap();
    let noop = reopened.gc(GcOptions::default()).unwrap();
    assert_eq!(noop.freed_bytes, 0);
    assert!(noop.removed_images.is_empty());
    assert!(noop.removed_blobs.is_empty());
    assert_eq!(noop.retained_images, vec!["svc:pinned@4k"]);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ingest_oci_archive_defaults_multi_arch_archive_to_host_linux_platform() {
    let Some(host_platform) = hack_image_store::oci_manifest::OciPlatform::host_linux() else {
        return;
    };
    let (host_os, host_arch) = host_platform
        .split_once('/')
        .expect("host_linux is os/arch");
    let foreign_arch = if host_arch == "arm64" {
        "amd64"
    } else {
        "arm64"
    };

    let root = temp_dir("multiarch-default");
    let store_dir = root.join("store");

    // Build two distinct layers so we can confirm which manifest entry was selected.
    let foreign_layer_raw = build_tar(&[("etc/arch", format!("{foreign_arch}\n").as_bytes())]);
    let foreign_diff = sha256_digest(&foreign_layer_raw);
    let foreign_layer_gz = gzip_bytes(&foreign_layer_raw);
    let foreign_layer_digest = sha256_digest(&foreign_layer_gz);
    let foreign_cfg = serde_json::to_vec(&json!({
        "architecture": foreign_arch,
        "os": host_os,
        "config": { "Cmd": ["/bin/sh"] },
        "rootfs": { "type": "layers", "diff_ids": [foreign_diff] }
    }))
    .unwrap();
    let foreign_cfg_digest = sha256_digest(&foreign_cfg);
    let foreign_manifest = serde_json::to_vec(&json!({
        "schemaVersion": 2,
        "mediaType": OCI_IMAGE_MANIFEST_MEDIA_TYPE,
        "config": {
            "mediaType": OCI_IMAGE_CONFIG_MEDIA_TYPE,
            "digest": foreign_cfg_digest,
            "size": foreign_cfg.len(),
        },
        "layers": [{
            "mediaType": OCI_LAYER_TAR_GZIP_MEDIA_TYPE,
            "digest": foreign_layer_digest,
            "size": foreign_layer_gz.len(),
        }]
    }))
    .unwrap();
    let foreign_manifest_digest = sha256_digest(&foreign_manifest);

    let host_layer_raw = build_tar(&[("etc/arch", format!("{host_arch}\n").as_bytes())]);
    let host_diff = sha256_digest(&host_layer_raw);
    let host_layer_gz = gzip_bytes(&host_layer_raw);
    let host_layer_digest = sha256_digest(&host_layer_gz);
    let host_cfg = serde_json::to_vec(&json!({
        "architecture": host_arch,
        "os": host_os,
        "config": { "Cmd": ["/bin/sh"] },
        "rootfs": { "type": "layers", "diff_ids": [host_diff] }
    }))
    .unwrap();
    let host_cfg_digest = sha256_digest(&host_cfg);
    let host_manifest = serde_json::to_vec(&json!({
        "schemaVersion": 2,
        "mediaType": OCI_IMAGE_MANIFEST_MEDIA_TYPE,
        "config": {
            "mediaType": OCI_IMAGE_CONFIG_MEDIA_TYPE,
            "digest": host_cfg_digest,
            "size": host_cfg.len(),
        },
        "layers": [{
            "mediaType": OCI_LAYER_TAR_GZIP_MEDIA_TYPE,
            "digest": host_layer_digest,
            "size": host_layer_gz.len(),
        }]
    }))
    .unwrap();
    let host_manifest_digest = sha256_digest(&host_manifest);

    // Put the foreign architecture FIRST in index.json so naive index[0] selection would fail.
    let index_bytes = serde_json::to_vec(&json!({
        "schemaVersion": 2,
        "mediaType": OCI_IMAGE_INDEX_MEDIA_TYPE,
        "manifests": [
            {
                "mediaType": OCI_IMAGE_MANIFEST_MEDIA_TYPE,
                "digest": foreign_manifest_digest,
                "size": foreign_manifest.len(),
                "platform": { "os": host_os, "architecture": foreign_arch }
            },
            {
                "mediaType": OCI_IMAGE_MANIFEST_MEDIA_TYPE,
                "digest": host_manifest_digest,
                "size": host_manifest.len(),
                "platform": { "os": host_os, "architecture": host_arch }
            }
        ]
    }))
    .unwrap();
    let oci_layout = br#"{"imageLayoutVersion":"1.0.0"}"#;

    let f_layer_path = format!("blobs/sha256/{}", sha256_hex(&foreign_layer_gz));
    let f_cfg_path = format!("blobs/sha256/{}", sha256_hex(&foreign_cfg));
    let f_man_path = format!("blobs/sha256/{}", sha256_hex(&foreign_manifest));
    let h_layer_path = format!("blobs/sha256/{}", sha256_hex(&host_layer_gz));
    let h_cfg_path = format!("blobs/sha256/{}", sha256_hex(&host_cfg));
    let h_man_path = format!("blobs/sha256/{}", sha256_hex(&host_manifest));

    let archive_tar = build_tar(&[
        ("oci-layout", oci_layout),
        ("index.json", &index_bytes),
        (&f_layer_path, &foreign_layer_gz),
        (&f_cfg_path, &foreign_cfg),
        (&f_man_path, &foreign_manifest),
        (&h_layer_path, &host_layer_gz),
        (&h_cfg_path, &host_cfg),
        (&h_man_path, &host_manifest),
    ]);
    let archive_path = root.join("multiarch.tar");
    fs::write(&archive_path, archive_tar).unwrap();

    // Invoke CLI `ingest-oci-archive` WITHOUT `--platform`: must pick host Linux platform.
    let out = Command::new(cli_bin())
        .args([
            "ingest-oci-archive",
            "--store",
            store_dir.to_str().unwrap(),
            "--archive",
            archive_path.to_str().unwrap(),
            "--ref",
            "multiarch:latest",
            "--block-size",
            "4k",
            "--json",
        ])
        .output()
        .expect("run ingest-oci-archive without --platform");
    assert!(
        out.status.success(),
        "ingest-oci-archive failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: Value = serde_json::from_slice(&out.stdout).expect("parse ingest JSON");
    assert_eq!(parsed["platform"], host_platform);
    assert_eq!(parsed["manifest_digest"], host_manifest_digest);
    let erofs_path = PathBuf::from(parsed["erofs_layers"][0].as_str().unwrap());
    let arch_file = read_erofs_file(&erofs_path, "etc/arch").unwrap();
    assert_eq!(arch_file, format!("{host_arch}\n").as_bytes());

    let _ = fs::remove_dir_all(&root);
}
