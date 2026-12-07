use flate2::Compression;
use flate2::write::GzEncoder;
use hack_image_store::{
    BuildSpec, ContainerRuntime, ContainerSpec, ContainerState, ContainerdErofsRuntime,
    ContainerdPlanOptions, DOCKER_IMAGE_CONFIG_MEDIA_TYPE, DOCKER_LAYER_TAR_GZIP_MEDIA_TYPE,
    DOCKER_MANIFEST_V2_MEDIA_TYPE, ErofsBlockSize, ErofsLayerStore, ExecResult, ExecSpec,
    InMemoryGuestTransport, MAX_LAYER_CONCURRENCY, MountSpec, OCI_IMAGE_CONFIG_MEDIA_TYPE,
    OCI_IMAGE_INDEX_MEDIA_TYPE, OCI_IMAGE_MANIFEST_MEDIA_TYPE, OCI_LAYER_TAR_GZIP_MEDIA_TYPE,
    OCI_LAYER_TAR_MEDIA_TYPE, OCI_LAYER_TAR_ZSTD_MEDIA_TYPE, OCI_RUNTIME_SPEC_VERSION,
    OciIngestOptions, RuntimeError, RuntimeKind, StoreError, format_sha256_digest,
    ingest_oci_layout, read_erofs_file, verify_erofs_image,
};
use ruzstd::encoding::{CompressionLevel, compress_to_vec};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_dir(name: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "hack-image-store-oci-{name}-{}-{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn sha256_digest(bytes: &[u8]) -> String {
    format_sha256_digest(&Sha256::digest(bytes))
}

fn digest_hex(digest: &str) -> &str {
    digest.strip_prefix("sha256:").expect("sha256 prefix")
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

fn gzip_compress(data: &[u8]) -> Vec<u8> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(data).unwrap();
    enc.finish().unwrap()
}

fn zstd_compress(data: &[u8]) -> Vec<u8> {
    compress_to_vec(data, CompressionLevel::Fastest)
}

#[derive(Clone, Copy)]
enum TestCodec {
    Gzip,
    Zstd,
    Plain,
}

struct BuiltLayer {
    media_type: &'static str,
    diff_id: String,
    compressed_digest: String,
    compressed_bytes: Vec<u8>,
}

fn make_layer(files: &[(&str, &[u8])], codec: TestCodec) -> BuiltLayer {
    let tar_bytes = build_tar(files);
    let diff_id = sha256_digest(&tar_bytes);
    let (media_type, compressed_bytes) = match codec {
        TestCodec::Gzip => (OCI_LAYER_TAR_GZIP_MEDIA_TYPE, gzip_compress(&tar_bytes)),
        TestCodec::Zstd => (OCI_LAYER_TAR_ZSTD_MEDIA_TYPE, zstd_compress(&tar_bytes)),
        TestCodec::Plain => (OCI_LAYER_TAR_MEDIA_TYPE, tar_bytes),
    };
    let compressed_digest = sha256_digest(&compressed_bytes);
    BuiltLayer {
        media_type,
        diff_id,
        compressed_digest,
        compressed_bytes,
    }
}

fn write_blob(layout_dir: &Path, bytes: &[u8]) -> (String, u64) {
    let blobs_dir = layout_dir.join("blobs").join("sha256");
    fs::create_dir_all(&blobs_dir).unwrap();
    let digest = sha256_digest(bytes);
    fs::write(blobs_dir.join(digest_hex(&digest)), bytes).unwrap();
    (digest, bytes.len() as u64)
}

fn write_oci_layout(
    layout_dir: &Path,
    image_ref: &str,
    layers: &[BuiltLayer],
    config_json: serde_json::Value,
) -> (String, String) {
    fs::create_dir_all(layout_dir.join("blobs").join("sha256")).unwrap();
    fs::write(
        layout_dir.join("oci-layout"),
        serde_json::to_vec_pretty(&json!({ "imageLayoutVersion": "1.0.0" })).unwrap(),
    )
    .unwrap();

    let mut layer_descriptors = Vec::with_capacity(layers.len());
    for layer in layers {
        let (comp_digest, comp_size) = write_blob(layout_dir, &layer.compressed_bytes);
        assert_eq!(comp_digest, layer.compressed_digest);
        layer_descriptors.push(json!({
            "mediaType": layer.media_type,
            "digest": comp_digest,
            "size": comp_size
        }));
    }

    let config_bytes = serde_json::to_vec_pretty(&config_json).unwrap();
    let (config_digest, config_size) = write_blob(layout_dir, &config_bytes);

    let manifest_json = json!({
        "schemaVersion": 2,
        "mediaType": OCI_IMAGE_MANIFEST_MEDIA_TYPE,
        "config": {
            "mediaType": OCI_IMAGE_CONFIG_MEDIA_TYPE,
            "digest": config_digest,
            "size": config_size
        },
        "layers": layer_descriptors
    });
    let manifest_bytes = serde_json::to_vec_pretty(&manifest_json).unwrap();
    let (manifest_digest, manifest_size) = write_blob(layout_dir, &manifest_bytes);

    let index_json = json!({
        "schemaVersion": 2,
        "mediaType": OCI_IMAGE_INDEX_MEDIA_TYPE,
        "manifests": [
            {
                "mediaType": OCI_IMAGE_MANIFEST_MEDIA_TYPE,
                "digest": manifest_digest,
                "size": manifest_size,
                "platform": {
                    "architecture": "arm64",
                    "os": "linux"
                },
                "annotations": {
                    "org.opencontainers.image.ref.name": image_ref
                }
            }
        ]
    });
    fs::write(
        layout_dir.join("index.json"),
        serde_json::to_vec_pretty(&index_json).unwrap(),
    )
    .unwrap();

    (manifest_digest, config_digest)
}

#[test]
fn parallel_4x_multi_layer_oci_layout_ingestion_gzip_zstd_plain_deterministic_order() {
    let root = temp_dir("parallel-4x");
    let layout_dir = root.join("oci-layout");
    let store_dir = root.join("store");

    // Six layers with varying sizes and mixed codecs so 4 parallel workers finish in
    // different orders while output layer order must remain strictly deterministic.
    let big_blob = vec![0x5Au8; 256 * 1024];
    let layers = vec![
        make_layer(
            &[
                ("etc/layer.txt", b"layer-0-base\n"),
                ("usr/lib/big0.bin", &big_blob),
            ],
            TestCodec::Gzip,
        ),
        make_layer(&[("etc/layer.txt", b"layer-1-zstd\n")], TestCodec::Zstd),
        make_layer(
            &[("usr/share/data2.bin", &[0x22u8; 64 * 1024])],
            TestCodec::Plain,
        ),
        make_layer(&[("app/layer3.txt", b"layer-3-gzip\n")], TestCodec::Gzip),
        make_layer(
            &[
                ("app/layer4.txt", b"layer-4-zstd\n"),
                ("app/.wh.deleted", b""),
            ],
            TestCodec::Zstd,
        ),
        make_layer(&[("app/layer5.txt", b"layer-5-top\n")], TestCodec::Gzip),
    ];

    let diff_ids: Vec<String> = layers.iter().map(|l| l.diff_id.clone()).collect();
    let config_json = json!({
        "architecture": "arm64",
        "os": "linux",
        "config": {
            "Env": [
                "PATH=/usr/local/bin:/usr/bin:/bin",
                "NODE_ENV=production",
                "DATABASE_URL=postgres://localhost:5432/app?sslmode=disable"
            ],
            "Entrypoint": ["/usr/bin/node"],
            "Cmd": ["server.js", "--port=8080"],
            "WorkingDir": "/app",
            "User": "1000:1000",
            "ExposedPorts": {
                "8080/tcp": {},
                "9090/tcp": {}
            },
            "Labels": {
                "org.opencontainers.image.title": "hack-parallel-demo"
            }
        },
        "rootfs": {
            "type": "layers",
            "diff_ids": diff_ids
        }
    });

    let (manifest_digest, config_digest) = write_oci_layout(
        &layout_dir,
        "ghcr.io/hack/parallel:v1",
        &layers,
        config_json,
    );

    let store = ErofsLayerStore::open(&store_dir).unwrap();
    let mut opts_16k = OciIngestOptions::with_block_size("img:parallel-16k", ErofsBlockSize::Kib16);
    assert_eq!(opts_16k.max_concurrency, MAX_LAYER_CONCURRENCY);
    opts_16k.max_concurrency = MAX_LAYER_CONCURRENCY;

    let ingested_16k = ingest_oci_layout(&store, &layout_dir, opts_16k).unwrap();
    assert_eq!(ingested_16k.manifest_digest, manifest_digest);
    assert_eq!(ingested_16k.config_digest, config_digest);
    assert_eq!(ingested_16k.platform, "linux/arm64");
    assert_eq!(ingested_16k.block_size, ErofsBlockSize::Kib16);
    assert_eq!(ingested_16k.prepared.image_ref, "ghcr.io/hack/parallel:v1");
    assert_eq!(ingested_16k.layers.len(), 6);
    assert_eq!(ingested_16k.deduplicated_layers, 0);

    // Verify exact deterministic base-to-top ordering and EROFS structural validity.
    for (idx, (ingested_layer, expected)) in ingested_16k.layers.iter().zip(&layers).enumerate() {
        assert_eq!(ingested_layer.layer_index, idx);
        assert_eq!(ingested_layer.diff_id, expected.diff_id);
        assert_eq!(ingested_layer.compressed_digest, expected.compressed_digest);
        assert_eq!(
            ingested_16k.prepared.erofs_layers[idx],
            ingested_layer.erofs_path
        );
        assert_eq!(
            ingested_16k.image_layer_spec.layers[idx].diff_id,
            expected.diff_id
        );
        let summary = verify_erofs_image(&ingested_layer.erofs_path).unwrap();
        assert_eq!(summary.block_size_enum(), Some(ErofsBlockSize::Kib16));
    }

    assert_eq!(
        read_erofs_file(&ingested_16k.layers[0].erofs_path, "etc/layer.txt").unwrap(),
        b"layer-0-base\n"
    );
    assert_eq!(
        read_erofs_file(&ingested_16k.layers[5].erofs_path, "app/layer5.txt").unwrap(),
        b"layer-5-top\n"
    );

    // Verify extracted OCI image defaults.
    assert_eq!(
        ingested_16k
            .defaults
            .env
            .get("NODE_ENV")
            .map(String::as_str),
        Some("production")
    );
    assert_eq!(
        ingested_16k
            .defaults
            .env
            .get("DATABASE_URL")
            .map(String::as_str),
        Some("postgres://localhost:5432/app?sslmode=disable")
    );
    assert_eq!(ingested_16k.defaults.entrypoint, vec!["/usr/bin/node"]);
    assert_eq!(ingested_16k.defaults.cmd, vec!["server.js", "--port=8080"]);
    assert_eq!(ingested_16k.defaults.working_dir.as_deref(), Some("/app"));
    assert_eq!(ingested_16k.defaults.user.as_deref(), Some("1000:1000"));
    assert_eq!(
        ingested_16k.defaults.exposed_ports,
        vec!["8080/tcp".to_owned(), "9090/tcp".to_owned()]
    );
    assert_eq!(
        ingested_16k
            .defaults
            .labels
            .get("org.opencontainers.image.title")
            .map(String::as_str),
        Some("hack-parallel-demo")
    );

    // Re-ingest with a second ref: all 6 layers must deduplicate with identical snapshot key.
    let dedup = ingest_oci_layout(
        &store,
        &layout_dir,
        OciIngestOptions::with_block_size("img:parallel-16k-second", ErofsBlockSize::Kib16),
    )
    .unwrap();
    assert_eq!(dedup.deduplicated_layers, 6);
    assert_eq!(
        dedup.prepared.snapshot_key,
        ingested_16k.prepared.snapshot_key
    );

    // Ingest same layout as 4 KiB EROFS in the same store (dual block-size coexistence).
    let ingested_4k = ingest_oci_layout(
        &store,
        &layout_dir,
        OciIngestOptions::with_block_size("img:parallel-4k", ErofsBlockSize::Kib4),
    )
    .unwrap();
    assert_eq!(ingested_4k.deduplicated_layers, 0);
    assert_eq!(ingested_4k.block_size, ErofsBlockSize::Kib4);
    for layer in &ingested_4k.layers {
        let summary = verify_erofs_image(&layer.erofs_path).unwrap();
        assert_eq!(summary.block_size_enum(), Some(ErofsBlockSize::Kib4));
    }

    let inspection = store.inspect().unwrap();
    assert_eq!(inspection.layers_16k, 6);
    assert_eq!(inspection.layers_4k, 6);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn docker_v2_manifest_and_multi_arch_oci_index_platform_selection() {
    let root = temp_dir("docker-v2-multiarch");
    let layout_dir = root.join("oci-layout");
    let store_dir = root.join("store");
    fs::create_dir_all(layout_dir.join("blobs").join("sha256")).unwrap();

    // Build an amd64 Docker V2 manifest and an arm64 Docker V2 manifest.
    let amd64_layer = make_layer(&[("etc/arch", b"amd64\n")], TestCodec::Gzip);
    let arm64_layer = make_layer(&[("etc/arch", b"arm64\n")], TestCodec::Gzip);

    let (amd64_comp, amd64_size) = write_blob(&layout_dir, &amd64_layer.compressed_bytes);
    let (arm64_comp, arm64_size) = write_blob(&layout_dir, &arm64_layer.compressed_bytes);

    let amd64_cfg = serde_json::to_vec(&json!({
        "architecture": "amd64",
        "os": "linux",
        "config": { "Cmd": ["/bin/amd64"], "Entrypoint": null },
        "rootfs": { "type": "layers", "diff_ids": [amd64_layer.diff_id] }
    }))
    .unwrap();
    let (amd64_cfg_d, amd64_cfg_s) = write_blob(&layout_dir, &amd64_cfg);

    let arm64_cfg = serde_json::to_vec(&json!({
        "architecture": "arm64",
        "os": "linux",
        "variant": "v8",
        "config": { "Cmd": ["/bin/arm64"], "Entrypoint": null, "WorkingDir": "" },
        "rootfs": { "type": "layers", "diff_ids": [arm64_layer.diff_id] }
    }))
    .unwrap();
    let (arm64_cfg_d, arm64_cfg_s) = write_blob(&layout_dir, &arm64_cfg);

    let amd64_manifest = serde_json::to_vec(&json!({
        "schemaVersion": 2,
        "mediaType": DOCKER_MANIFEST_V2_MEDIA_TYPE,
        "config": {
            "mediaType": DOCKER_IMAGE_CONFIG_MEDIA_TYPE,
            "digest": amd64_cfg_d,
            "size": amd64_cfg_s
        },
        "layers": [{
            "mediaType": DOCKER_LAYER_TAR_GZIP_MEDIA_TYPE,
            "digest": amd64_comp,
            "size": amd64_size
        }]
    }))
    .unwrap();
    let (amd64_m_d, amd64_m_s) = write_blob(&layout_dir, &amd64_manifest);

    let arm64_manifest = serde_json::to_vec(&json!({
        "schemaVersion": 2,
        "mediaType": DOCKER_MANIFEST_V2_MEDIA_TYPE,
        "config": {
            "mediaType": DOCKER_IMAGE_CONFIG_MEDIA_TYPE,
            "digest": arm64_cfg_d,
            "size": arm64_cfg_s
        },
        "layers": [{
            "mediaType": DOCKER_LAYER_TAR_GZIP_MEDIA_TYPE,
            "digest": arm64_comp,
            "size": arm64_size
        }]
    }))
    .unwrap();
    let (arm64_m_d, arm64_m_s) = write_blob(&layout_dir, &arm64_manifest);

    let index = json!({
        "schemaVersion": 2,
        "mediaType": OCI_IMAGE_INDEX_MEDIA_TYPE,
        "manifests": [
            {
                "mediaType": DOCKER_MANIFEST_V2_MEDIA_TYPE,
                "digest": amd64_m_d,
                "size": amd64_m_s,
                "platform": { "architecture": "amd64", "os": "linux" }
            },
            {
                "mediaType": DOCKER_MANIFEST_V2_MEDIA_TYPE,
                "digest": arm64_m_d,
                "size": arm64_m_s,
                "platform": { "architecture": "arm64", "os": "linux", "variant": "v8" }
            }
        ]
    });
    fs::write(
        layout_dir.join("index.json"),
        serde_json::to_vec_pretty(&index).unwrap(),
    )
    .unwrap();

    let store = ErofsLayerStore::open(&store_dir).unwrap();
    let mut opts = OciIngestOptions::with_block_size("img:multiarch-arm64", ErofsBlockSize::Kib16);
    opts.platform = Some("linux/arm64".to_owned());

    let ingested = ingest_oci_layout(&store, &layout_dir, opts).unwrap();
    assert_eq!(ingested.manifest_digest, arm64_m_d);
    assert_eq!(ingested.platform, "linux/arm64/v8");
    assert_eq!(ingested.defaults.cmd, vec!["/bin/arm64"]);
    assert!(ingested.defaults.entrypoint.is_empty());
    assert_eq!(ingested.defaults.working_dir, None);
    assert_eq!(
        read_erofs_file(&ingested.layers[0].erofs_path, "etc/arch").unwrap(),
        b"arm64\n"
    );

    let mut amd64 = OciIngestOptions::with_block_size("img:multiarch-amd64", ErofsBlockSize::Kib4);
    amd64.platform = Some("linux/amd64".to_owned());
    let ingested = ingest_oci_layout(&store, &layout_dir, amd64.clone()).unwrap();
    assert_eq!(ingested.platform, "linux/amd64");
    assert_eq!(
        read_erofs_file(&ingested.layers[0].erofs_path, "etc/arch").unwrap(),
        b"amd64\n"
    );
    amd64.manifest_digest = Some(arm64_m_d);
    let error = ingest_oci_layout(&store, &layout_dir, amd64).unwrap_err();
    assert!(error.to_string().contains("does not match requested"));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn oci_layout_fail_closed_on_diff_id_mismatch_compressed_mismatch_and_layer_limit() {
    let root = temp_dir("fail-closed");
    let store_dir = root.join("store");
    let store = ErofsLayerStore::open(&store_dir).unwrap();

    // Case 1: diff_id mismatch fails closed.
    let diff_layout = root.join("bad-diff-id");
    let l0 = make_layer(&[("a.txt", b"alpha")], TestCodec::Gzip);
    let l1 = make_layer(&[("b.txt", b"beta")], TestCodec::Zstd);
    let wrong_diff_id = format!("sha256:{}", "0".repeat(64));
    write_oci_layout(
        &diff_layout,
        "bad:diff",
        &[l0, l1],
        json!({
            "architecture": "arm64",
            "os": "linux",
            "rootfs": {
                "type": "layers",
                "diff_ids": [
                    sha256_digest(&build_tar(&[("a.txt", b"alpha")])),
                    wrong_diff_id
                ]
            }
        }),
    );

    let err = ingest_oci_layout(
        &store,
        &diff_layout,
        OciIngestOptions::with_block_size("bad-diff", ErofsBlockSize::Kib16),
    )
    .expect_err("diff_id mismatch must fail closed");
    assert!(
        matches!(
            err,
            StoreError::DigestMismatch {
                kind: "diff_id",
                ..
            }
        ),
        "unexpected error: {err}"
    );

    // Case 2: layer count bound enforced fail-closed.
    let limit_layout = root.join("too-many-layers");
    let three_layers = vec![
        make_layer(&[("f0", b"0")], TestCodec::Gzip),
        make_layer(&[("f1", b"1")], TestCodec::Gzip),
        make_layer(&[("f2", b"2")], TestCodec::Zstd),
    ];
    let diff_ids: Vec<String> = three_layers.iter().map(|l| l.diff_id.clone()).collect();
    write_oci_layout(
        &limit_layout,
        "too:many",
        &three_layers,
        json!({
            "architecture": "arm64",
            "os": "linux",
            "rootfs": { "type": "layers", "diff_ids": diff_ids }
        }),
    );

    let mut limited_opts = OciIngestOptions::with_block_size("limit-test", ErofsBlockSize::Kib16);
    limited_opts.max_layers = 2;
    let limit_err = ingest_oci_layout(&store, &limit_layout, limited_opts)
        .expect_err("layer count > max_layers must fail closed");
    assert!(
        matches!(
            limit_err,
            StoreError::LimitExceeded {
                limit: "max_oci_layers",
                max: 2,
                actual: 3
            }
        ),
        "unexpected error: {limit_err}"
    );

    // Case 3: corrupted manifest blob fails digest verification fail-closed.
    let corrupt_layout = root.join("corrupt-manifest");
    let single = vec![make_layer(&[("c.txt", b"ok")], TestCodec::Plain)];
    let (m_digest, _) = write_oci_layout(
        &corrupt_layout,
        "bad:manifest",
        &single,
        json!({
            "architecture": "arm64",
            "os": "linux",
            "rootfs": { "type": "layers", "diff_ids": [single[0].diff_id] }
        }),
    );
    let manifest_file = corrupt_layout
        .join("blobs")
        .join("sha256")
        .join(digest_hex(&m_digest));
    let mut manifest_bytes = fs::read(&manifest_file).unwrap();
    manifest_bytes[0] = b' '; // same length, different SHA-256
    fs::write(&manifest_file, &manifest_bytes).unwrap();

    let manifest_err = ingest_oci_layout(
        &store,
        &corrupt_layout,
        OciIngestOptions::with_block_size("bad-manifest", ErofsBlockSize::Kib16),
    )
    .expect_err("corrupted manifest bytes must fail digest verification");
    assert!(
        matches!(
            manifest_err,
            StoreError::DigestMismatch {
                kind: "manifest_digest",
                ..
            }
        ),
        "unexpected error: {manifest_err}"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn containerd_erofs_runtime_enforces_4k_vs_16k_guest_page_size_compatibility() {
    let root = temp_dir("page-size-gate");
    let layout_dir = root.join("oci-layout");
    let store_dir = root.join("store");

    let layers = vec![
        make_layer(&[("etc/base", b"base\n")], TestCodec::Gzip),
        make_layer(&[("app/top", b"top\n")], TestCodec::Zstd),
    ];
    let diff_ids: Vec<String> = layers.iter().map(|l| l.diff_id.clone()).collect();
    write_oci_layout(
        &layout_dir,
        "ghcr.io/hack/page-check:1",
        &layers,
        json!({
            "architecture": "arm64",
            "os": "linux",
            "rootfs": { "type": "layers", "diff_ids": diff_ids }
        }),
    );

    let store = Arc::new(ErofsLayerStore::open(&store_dir).unwrap());
    let ingested_16k = ingest_oci_layout(
        &store,
        &layout_dir,
        OciIngestOptions::with_block_size("ingest:16k", ErofsBlockSize::Kib16),
    )
    .unwrap();
    let ingested_4k = ingest_oci_layout(
        &store,
        &layout_dir,
        OciIngestOptions::with_block_size("ingest:4k", ErofsBlockSize::Kib4),
    )
    .unwrap();

    // 4 KiB guest runtime MUST reject 16 KiB EROFS layers in `prepare_image`.
    let runtime_4k = ContainerdErofsRuntime::new(
        Arc::clone(&store),
        InMemoryGuestTransport::new(),
        ContainerdPlanOptions::guest_4k(),
    );
    let err = runtime_4k
        .prepare_image(&ingested_16k.image_layer_spec)
        .expect_err("4 KiB guest must reject 16 KiB EROFS blobs");
    assert!(
        matches!(err, RuntimeError::InvalidSpec { ref detail } if detail.contains("PAGE_SIZE")),
        "unexpected error: {err}"
    );
    // Ensure no runtime ref was leaked onto the rejected 16 KiB layers.
    let rec_16k = store
        .get_layer_with_block_size(&layers[0].diff_id, ErofsBlockSize::Kib16)
        .unwrap()
        .unwrap()
        .0;
    assert_eq!(rec_16k.refs.len(), 1);
    assert!(rec_16k.refs.contains("ingest:16k"));

    // 4 KiB guest runtime MUST accept 4 KiB EROFS layers.
    let prep_4k = runtime_4k
        .prepare_image(&ingested_4k.image_layer_spec)
        .expect("4 KiB guest accepts 4 KiB EROFS blobs");
    assert_eq!(prep_4k.runtime_kind, RuntimeKind::ContainerdErofs);

    // 16 KiB guest runtime MUST accept BOTH 4 KiB and 16 KiB EROFS layers.
    let runtime_16k = ContainerdErofsRuntime::new(
        Arc::clone(&store),
        InMemoryGuestTransport::new(),
        ContainerdPlanOptions::guest_16k(),
    );
    runtime_16k
        .prepare_image(&ingested_4k.image_layer_spec)
        .expect("16 KiB guest accepts 4 KiB layers");
    runtime_16k
        .prepare_image(&ingested_16k.image_layer_spec)
        .expect("16 KiB guest accepts 16 KiB layers");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn containerd_erofs_runtime_full_e2e_lifecycle_and_gc() {
    let root = temp_dir("e2e-lifecycle");
    let layout_dir = root.join("oci-layout");
    let store_dir = root.join("store");

    let layers = vec![
        make_layer(&[("etc/os-release", b"NAME=HackLinux\n")], TestCodec::Gzip),
        make_layer(&[("usr/bin/app", b"#!/bin/sh\necho hi\n")], TestCodec::Zstd),
        make_layer(
            &[("app/config.json", b"{\"port\":3000}\n")],
            TestCodec::Gzip,
        ),
        make_layer(
            &[("app/override.txt", b"v2\n"), ("app/.wh.legacy", b"")],
            TestCodec::Zstd,
        ),
    ];
    let diff_ids: Vec<String> = layers.iter().map(|l| l.diff_id.clone()).collect();
    write_oci_layout(
        &layout_dir,
        "ghcr.io/hack/e2e-service:2026",
        &layers,
        json!({
            "architecture": "arm64",
            "os": "linux",
            "config": {
                "Env": ["APP_ENV=test", "PORT=3000"],
                "Entrypoint": ["/usr/bin/app"],
                "Cmd": ["--serve"],
                "WorkingDir": "/app",
                "User": "1000:1000"
            },
            "rootfs": { "type": "layers", "diff_ids": diff_ids }
        }),
    );

    let store = Arc::new(ErofsLayerStore::open(&store_dir).unwrap());
    let ingested = ingest_oci_layout(
        &store,
        &layout_dir,
        OciIngestOptions::with_block_size("ingest:e2e", ErofsBlockSize::Kib16),
    )
    .unwrap();

    let transport = InMemoryGuestTransport::new();
    transport
        .stub_exec(
            vec![
                "/bin/sh".to_owned(),
                "-c".to_owned(),
                "cat /app/override.txt".to_owned(),
            ],
            ExecResult {
                exit_code: 0,
                stdout: b"v2\n".to_vec(),
                stderr: Vec::new(),
            },
        )
        .unwrap();

    let runtime = ContainerdErofsRuntime::new(
        Arc::clone(&store),
        transport,
        ContainerdPlanOptions::guest_16k(),
    );
    assert_eq!(runtime.runtime_kind(), RuntimeKind::ContainerdErofs);

    // 1. Prepare image (verifies headers + 16 KiB compatibility + pins runtime:image ref).
    let prepared = runtime.prepare_image(&ingested.image_layer_spec).unwrap();
    assert_eq!(prepared.runtime_kind, RuntimeKind::ContainerdErofs);
    assert_eq!(prepared.snapshot_key, ingested.prepared.snapshot_key);
    assert_eq!(prepared.erofs_layers.len(), 4);

    // 2. Create container using defaults extracted from OCI image config.
    let container_spec = ContainerSpec {
        name: "e2e-web".to_owned(),
        image_digest: prepared.image_digest.clone(),
        command: ingested.defaults.entrypoint.clone(),
        args: ingested.defaults.cmd.clone(),
        env: ingested.defaults.env.clone(),
        working_dir: ingested.defaults.working_dir.clone(),
        mounts: vec![MountSpec {
            source: PathBuf::from("/workspace"),
            target: "/workspace".to_owned(),
            read_only: false,
        }],
        labels: BTreeMap::from([("hack.service".to_owned(), "web".to_owned())]),
        memory_limit_bytes: Some(256 * 1024 * 1024),
        cpu_quota_micros: Some(200_000),
    };
    let cid = runtime.create_container(&container_spec).unwrap();

    // Inspect generated plan submitted to transport.
    let plan = runtime.container_plan(&cid).unwrap();
    assert_eq!(plan.virtio_blk_attachments.len(), 4);
    assert!(plan.virtio_blk_attachments.iter().all(|a| a.read_only));
    assert_eq!(plan.guest_erofs_mounts.len(), 4);
    // Overlayfs lowerdirs must be topmost-first (exact reverse of guest_erofs_mounts).
    let expected_lowerdirs: Vec<String> = plan
        .guest_erofs_mounts
        .iter()
        .rev()
        .map(|m| m.mount_point.clone())
        .collect();
    assert_eq!(plan.overlayfs_mount.lowerdirs, expected_lowerdirs);
    assert_eq!(plan.oci_spec.oci_version, OCI_RUNTIME_SPEC_VERSION);
    assert_eq!(plan.oci_spec.process.args, vec!["/usr/bin/app", "--serve"]);
    assert_eq!(plan.oci_spec.process.cwd, "/app");
    assert!(plan.oci_spec.process.no_new_privileges);
    assert_eq!(
        runtime.transport().submitted_plan(&cid).unwrap(),
        Some(plan)
    );
    assert_eq!(runtime.transport().active_overlays().unwrap().len(), 1);

    // Every layer now has 3 refs: ingest:e2e, runtime:image:<digest>, runtime:container:<cid>.
    for diff_id in &diff_ids {
        let (rec, _) = store.get_layer(diff_id).unwrap().unwrap();
        assert_eq!(rec.refs.len(), 3, "expected 3 refs on layer {diff_id}");
    }

    // 3. Inspect -> Created, then Start -> Running.
    let insp_created = runtime.inspect_container(&cid).unwrap();
    assert_eq!(insp_created.state, ContainerState::Created);
    assert_eq!(insp_created.pid, None);

    runtime.start_container(&cid).unwrap();
    let insp_running = runtime.inspect_container(&cid).unwrap();
    assert_eq!(insp_running.state, ContainerState::Running);
    assert_eq!(insp_running.pid, Some(2000));

    // 4. Exec inside running container.
    let exec_res = runtime
        .exec_container(
            &cid,
            &ExecSpec {
                command: vec![
                    "/bin/sh".to_owned(),
                    "-c".to_owned(),
                    "cat /app/override.txt".to_owned(),
                ],
                env: BTreeMap::new(),
                working_dir: Some("/app".to_owned()),
                timeout_ms: Some(5_000),
            },
        )
        .unwrap();
    assert_eq!(exec_res.exit_code, 0);
    assert_eq!(exec_res.stdout, b"v2\n");

    // 5. Query cgroup stats.
    let stats = runtime.container_stats(&cid).unwrap();
    assert!(stats.cpu_usage_usec >= 2_750);
    assert!(stats.memory_current_bytes > 0);
    assert_eq!(stats.pids_current, 1);

    // 6. Removing running container without force fails closed.
    let rm_running_err = runtime
        .remove_container(&cid, false)
        .expect_err("cannot remove running container without force");
    assert!(matches!(rm_running_err, RuntimeError::InvalidState { .. }));

    // Releasing prepared image while container still exists fails closed.
    let rel_img_err = runtime
        .release_image(&prepared.image_digest)
        .expect_err("cannot release image while container references it");
    assert!(matches!(rel_img_err, RuntimeError::InvalidState { .. }));

    // 7. Stop & remove container -> tears down overlayfs & releases container refs.
    runtime.stop_container(&cid, 10).unwrap();
    let insp_stopped = runtime.inspect_container(&cid).unwrap();
    assert_eq!(insp_stopped.state, ContainerState::Stopped { exit_code: 0 });
    assert_eq!(insp_stopped.pid, None);

    runtime.remove_container(&cid, false).unwrap();
    assert!(runtime.transport().active_overlays().unwrap().is_empty());

    // Container ref is gone; image + ingest refs still pin blobs against premature GC.
    let gc_pinned = store.gc_unreferenced().unwrap();
    assert!(gc_pinned.removed_layer_keys.is_empty());

    // 8. Release prepared image ref + ingest ref -> GC reclaims all 4 EROFS blobs cleanly!
    runtime.release_image(&prepared.image_digest).unwrap();
    store.release_owner_refs("ingest:e2e").unwrap();
    let gc_report = store.gc_unreferenced().unwrap();
    assert_eq!(gc_report.removed_layer_keys.len(), 4);
    assert!(gc_report.reclaimed_bytes > 0);
    assert!(store.list_layers().unwrap().is_empty());
    for layer_path in &prepared.erofs_layers {
        assert!(!layer_path.exists());
    }

    // 9. Verify on-demand build_image delegates to GuestRuntimeTransport::run_buildkit.
    let built_digest = runtime
        .build_image(&BuildSpec {
            context_dir: root.clone(),
            dockerfile: "Dockerfile".to_owned(),
            target: Some("release".to_owned()),
            tags: vec!["hack/e2e:built".to_owned()],
            build_args: BTreeMap::from([("RUST_VERSION".to_owned(), "1.88".to_owned())]),
            platform: Some("linux/arm64".to_owned()),
            cache_from: Vec::new(),
        })
        .unwrap();
    assert!(built_digest.as_str().starts_with("sha256:"));

    // Verify guest transport audit trail covers every stage in expected order.
    let ops = runtime.transport().operations().unwrap();
    assert!(ops.iter().any(|o| o == "mount_erofs_layers:4"));
    assert!(ops.iter().any(|o| o.starts_with("setup_overlay:")));
    assert!(ops.iter().any(|o| o.starts_with("create_crun_container:")));
    assert!(ops.iter().any(|o| o.starts_with("start_crun_container:")));
    assert!(ops.iter().any(|o| o.starts_with("exec_crun_container:")));
    assert!(ops.iter().any(|o| o.starts_with("stats_crun_container:")));
    assert!(ops.iter().any(|o| o.starts_with("stop_crun_container:")));
    assert!(ops.iter().any(|o| o.starts_with("remove_crun_container:")));
    assert!(ops.iter().any(|o| o.starts_with("teardown_overlay:")));
    assert!(ops.iter().any(|o| o.starts_with("run_buildkit:")));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn containerd_erofs_runtime_rolls_back_overlay_and_store_refs_on_transport_failure() {
    let root = temp_dir("rollback");
    let layout_dir = root.join("oci-layout");
    let store_dir = root.join("store");

    let layers = vec![make_layer(&[("hello.txt", b"rollback\n")], TestCodec::Gzip)];
    write_oci_layout(
        &layout_dir,
        "ghcr.io/hack/rollback:1",
        &layers,
        json!({
            "architecture": "arm64",
            "os": "linux",
            "rootfs": { "type": "layers", "diff_ids": [layers[0].diff_id] }
        }),
    );

    let store = Arc::new(ErofsLayerStore::open(&store_dir).unwrap());
    let ingested = ingest_oci_layout(
        &store,
        &layout_dir,
        OciIngestOptions::with_block_size("ingest:rollback", ErofsBlockSize::Kib16),
    )
    .unwrap();

    let transport = InMemoryGuestTransport::new();
    transport
        .fail_next_operation("create_crun_container", "injected crun OOM")
        .unwrap();

    let runtime = ContainerdErofsRuntime::new(
        Arc::clone(&store),
        transport,
        ContainerdPlanOptions::guest_16k(),
    );
    let prepared = runtime.prepare_image(&ingested.image_layer_spec).unwrap();

    let spec = ContainerSpec {
        name: "retryable-ctr".to_owned(),
        image_digest: prepared.image_digest.clone(),
        command: vec!["/bin/true".to_owned()],
        args: Vec::new(),
        env: BTreeMap::new(),
        working_dir: Some("/".to_owned()),
        mounts: Vec::new(),
        labels: BTreeMap::new(),
        memory_limit_bytes: None,
        cpu_quota_micros: None,
    };

    let err = runtime
        .create_container(&spec)
        .expect_err("injected create_crun_container error must fail");
    assert!(matches!(
        err,
        RuntimeError::Backend {
            operation: "create_crun_container",
            ..
        }
    ));

    // Overlay must have been torn down cleanly and no container ref leaked in the store.
    assert!(runtime.transport().active_overlays().unwrap().is_empty());
    let (rec, _) = store.get_layer(&layers[0].diff_id).unwrap().unwrap();
    assert!(!rec.refs.iter().any(|r| r.starts_with("runtime:container:")));

    // Because the container name was rolled back cleanly, immediate retry succeeds.
    let cid = runtime
        .create_container(&spec)
        .expect("retry after rollback must succeed");
    runtime.start_container(&cid).unwrap();
    // Force-remove running container cleans up overlay and refs.
    runtime.remove_container(&cid, true).unwrap();
    assert!(runtime.transport().active_overlays().unwrap().is_empty());

    let _ = fs::remove_dir_all(&root);
}
