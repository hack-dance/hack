use flate2::Compression;
use flate2::write::GzEncoder;
use hack_image_store::{
    BuildSpec, ContainerRuntime, ContainerSpec, ContainerState, ContainerdErofsRuntime,
    ContainerdPlanOptions, DOCKER_IMAGE_CONFIG_MEDIA_TYPE, DOCKER_LAYER_TAR_GZIP_MEDIA_TYPE,
    DOCKER_MANIFEST_V2_MEDIA_TYPE, ErofsBlockSize, ErofsLayerStore, ExecResult, ExecSpec,
    GuestRuntimeTransport, InMemoryGuestTransport, IngestLayerRequest, LayerCompression,
    MAX_LAYER_CONCURRENCY, MountSpec, OCI_IMAGE_CONFIG_MEDIA_TYPE, OCI_IMAGE_INDEX_MEDIA_TYPE,
    OCI_IMAGE_MANIFEST_MEDIA_TYPE, OCI_LAYER_TAR_GZIP_MEDIA_TYPE, OCI_LAYER_TAR_MEDIA_TYPE,
    OCI_LAYER_TAR_ZSTD_MEDIA_TYPE, OCI_RUNTIME_SPEC_VERSION, OciIngestOptions, RuntimeError,
    RuntimeKind, StoreError, format_sha256_digest, ingest_oci_layout, layer_index_key,
    read_erofs_file, verify_erofs_image,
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

#[test]
fn oci_warm_cache_rejects_same_length_corrupted_blob_without_attaching_refs_or_images() {
    let root = temp_dir("b31-oci-warm-corrupt");
    let layout_dir = root.join("oci-layout");
    let store_dir = root.join("store");

    let layer0 = make_layer(&[("etc/base.txt", b"base-v1\n")], TestCodec::Gzip);
    let layer1 = make_layer(&[("app/bin.txt", b"app-v1\n")], TestCodec::Zstd);
    let layers = vec![layer0, layer1];
    let diff_ids: Vec<String> = layers.iter().map(|l| l.diff_id.clone()).collect();
    write_oci_layout(
        &layout_dir,
        "ghcr.io/hack/warm:1",
        &layers,
        json!({
            "architecture": "arm64",
            "os": "linux",
            "rootfs": { "type": "layers", "diff_ids": diff_ids }
        }),
    );

    let store = ErofsLayerStore::open(&store_dir).unwrap();
    ingest_oci_layout(
        &store,
        &layout_dir,
        OciIngestOptions::with_block_size("owner:initial", ErofsBlockSize::Kib16),
    )
    .expect("cold OCI ingest succeeds");

    // Corrupt layer 1's compressed blob on disk WITHOUT changing its byte length.
    let layer1_blob = layout_dir
        .join("blobs")
        .join("sha256")
        .join(digest_hex(&layers[1].compressed_digest));
    let mut corrupted = fs::read(&layer1_blob).unwrap();
    corrupted[0] ^= 0xFF;
    assert_eq!(corrupted.len(), layers[1].compressed_bytes.len());
    fs::write(&layer1_blob, &corrupted).unwrap();

    let mut second_opts = OciIngestOptions::with_block_size("owner:corrupt", ErofsBlockSize::Kib16);
    second_opts.image_ref = Some("ghcr.io/hack/warm-corrupt:1".to_owned());
    let err = ingest_oci_layout(&store, &layout_dir, second_opts)
        .expect_err("corrupted warm-cache OCI blob must be rejected");
    assert!(
        matches!(
            err,
            StoreError::DigestMismatch {
                kind: "compressed_digest",
                ..
            }
        ),
        "unexpected error: {err}"
    );

    // Neither layer may receive `owner:corrupt` or leaked `txn:` refs, and no image alias published.
    for diff_id in &diff_ids {
        let (rec, _) = store.get_layer(diff_id).unwrap().unwrap();
        assert!(rec.refs.contains("owner:initial"));
        assert!(!rec.refs.contains("owner:corrupt"));
        assert!(!rec.refs.iter().any(|r| r.starts_with("txn:")));
    }
    assert!(
        store
            .get_image("ghcr.io/hack/warm-corrupt:1", ErofsBlockSize::Kib16)
            .unwrap()
            .is_none()
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn oci_ingest_transaction_preserves_preexisting_owner_refs_and_recovers_abandoned_txns_on_gc() {
    let root = temp_dir("b33-txn-rollback-and-gc");
    let layout_dir = root.join("oci-layout");
    let store_dir = root.join("store");

    let layer0 = make_layer(&[("base.txt", b"shared-base")], TestCodec::Gzip);
    let layer1 = make_layer(&[("mid.txt", b"new-middle-layer")], TestCodec::Zstd);
    let layer2 = make_layer(&[("top.txt", b"corrupt-top-layer")], TestCodec::Plain);
    let layers = vec![layer0, layer1, layer2];
    let diff_ids: Vec<String> = layers.iter().map(|l| l.diff_id.clone()).collect();

    write_oci_layout(
        &layout_dir,
        "ghcr.io/hack/txn:fail",
        &layers,
        json!({
            "architecture": "arm64",
            "os": "linux",
            "rootfs": { "type": "layers", "diff_ids": diff_ids }
        }),
    );

    let store = ErofsLayerStore::open(&store_dir).unwrap();

    // Pre-pin layer 0 under `owner:shared` BEFORE ingesting the failing layout under the SAME owner.
    let mut pre_req = IngestLayerRequest::new("owner:shared");
    pre_req.compression = LayerCompression::Gzip;
    pre_req.expected_diff_id = Some(layers[0].diff_id.clone());
    pre_req.expected_compressed_digest = Some(layers[0].compressed_digest.clone());
    pre_req.expected_compressed_bytes = Some(layers[0].compressed_bytes.len() as u64);
    store
        .ingest_layer_stream(&layers[0].compressed_bytes[..], &pre_req)
        .expect("pre-pin shared base layer");

    // Corrupt layer 2 payload byte (past the 512-byte tar header) on disk so OCI ingest fails
    // with DigestMismatch partway through.
    let layer2_blob = layout_dir
        .join("blobs")
        .join("sha256")
        .join(digest_hex(&layers[2].compressed_digest));
    let mut bad_top = fs::read(&layer2_blob).unwrap();
    bad_top[512] ^= 0xFF;
    fs::write(&layer2_blob, &bad_top).unwrap();

    let err = ingest_oci_layout(
        &store,
        &layout_dir,
        OciIngestOptions::with_block_size("owner:shared", ErofsBlockSize::Kib16),
    )
    .expect_err("failing 3-layer ingest must return error");
    assert!(
        matches!(err, StoreError::DigestMismatch { .. }),
        "unexpected error: {err}"
    );

    // 1. Pre-existing `owner:shared` ref on layer 0 MUST be preserved!
    let (rec0, _) = store.get_layer(&layers[0].diff_id).unwrap().unwrap();
    assert!(
        rec0.refs.contains("owner:shared"),
        "pre-existing owner ref must NOT be stripped on failed ingest"
    );
    assert!(!rec0.refs.iter().any(|r| r.starts_with("txn:")));

    // 2. If layer 1 was ingested by a concurrent worker before layer 2 failed, it MUST have
    //    zero `owner:shared` and zero `txn:` refs so GC reclaims it completely.
    if let Some((rec1, _)) = store.get_layer(&layers[1].diff_id).unwrap() {
        assert!(
            rec1.refs.is_empty(),
            "rolled-back new layer must have no remaining refs, got {:?}",
            rec1.refs
        );
    }
    assert!(
        store
            .get_image("ghcr.io/hack/txn:fail", ErofsBlockSize::Kib16)
            .unwrap()
            .is_none(),
        "no image record may be published on failed transactional ingest"
    );

    let gc_after_rollback = store.gc_unreferenced().unwrap();
    assert!(
        store.get_layer(&layers[1].diff_id).unwrap().is_none(),
        "GC must reclaim rolled-back layer 1"
    );
    assert!(
        store.get_layer(&layers[0].diff_id).unwrap().is_some(),
        "pre-owned layer 0 must survive GC"
    );
    let _ = gc_after_rollback;

    // 3. Reserved `txn:*` namespace enforcement & abandoned txn recovery on GC:
    //    - Public `ErofsLayerStore` APIs MUST reject caller-supplied `txn:*` owner refs.
    //    - Create a LIVE transaction staging a new layer via `StoreTransaction::ingest_layer_stream`
    //      (must NOT be reclaimed by GC).
    //    - Simulate a crashed/abandoned txn (`txn:orphan-crash-1` persisted in `index.json`
    //      with an unlocked lock file) holding both a pre-owned layer and an orphan-only layer.
    let live_txn = store.begin_transaction("live").unwrap();
    let live_layer = make_layer(&[("live.txt", b"live-txn-data")], TestCodec::Plain);

    // Public store APIs reject reserved `txn:*` owner refs.
    let mut forbidden_req = IngestLayerRequest::new("txn:caller-spoof");
    forbidden_req.compression = LayerCompression::Plain;
    assert!(matches!(
        store.ingest_layer_stream(&live_layer.compressed_bytes[..], &forbidden_req),
        Err(StoreError::InvalidOwnerRef { .. })
    ));
    assert!(matches!(
        store.add_ref(&layers[0].diff_id, "txn:caller-spoof"),
        Err(StoreError::InvalidOwnerRef { .. })
    ));
    let (rec0_meta, _) = store.get_layer(&layers[0].diff_id).unwrap().unwrap();
    assert!(matches!(
        store.pin_verified_layer(
            &layers[0].diff_id,
            ErofsBlockSize::Kib16,
            &rec0_meta.erofs_sha256,
            rec0_meta.erofs_bytes,
            "txn:caller-spoof"
        ),
        Err(StoreError::InvalidOwnerRef { .. })
    ));

    // Live transaction stages cleanly through `StoreTransaction::ingest_layer_stream`.
    let mut live_req = IngestLayerRequest::new("ignored-for-txn");
    live_req.compression = LayerCompression::Plain;
    live_txn
        .ingest_layer_stream(&live_layer.compressed_bytes[..], &live_req)
        .expect("ingest under live txn");

    // Ingest an orphan layer under a temporary regular owner, then patch `index.json`
    // to simulate an unclean crash mid-transaction (`txn:orphan-crash-1`) with an unlocked
    // lock file in `<store>/txns/`.
    let orphan_layer = make_layer(&[("orphan.txt", b"crashed-txn-data")], TestCodec::Plain);
    let mut orphan_req = IngestLayerRequest::new("temp:seed");
    orphan_req.compression = LayerCompression::Plain;
    store
        .ingest_layer_stream(&orphan_layer.compressed_bytes[..], &orphan_req)
        .expect("seed orphan layer blob");

    let orphan_txn_ref = "txn:orphan-crash-1";
    let orphan_lock = store_dir.join("txns").join("orphan-crash-1.lock");
    fs::create_dir_all(orphan_lock.parent().unwrap()).unwrap();
    fs::write(&orphan_lock, b"abandoned").unwrap();

    let index_path = store_dir.join("index.json");
    let mut index_json: serde_json::Value =
        serde_json::from_slice(&fs::read(&index_path).unwrap()).unwrap();
    let orphan_key = layer_index_key(&orphan_layer.diff_id, ErofsBlockSize::Kib16);
    let layer0_key = layer_index_key(&layers[0].diff_id, ErofsBlockSize::Kib16);
    index_json["layers"][&orphan_key]["refs"] = json!([orphan_txn_ref]);
    let layer0_refs = index_json["layers"][&layer0_key]["refs"]
        .as_array_mut()
        .unwrap();
    layer0_refs.push(json!(orphan_txn_ref));
    fs::write(&index_path, serde_json::to_vec_pretty(&index_json).unwrap()).unwrap();

    // Run GC from another handle while `live_txn` is still active.
    let gc_store = ErofsLayerStore::open(&store_dir).unwrap();
    let gc_report = gc_store.gc_unreferenced().unwrap();

    // Abandoned `orphan_layer` is reclaimed and its lock file removed.
    assert!(
        gc_report.removed_layer_keys.contains(&layer_index_key(
            &orphan_layer.diff_id,
            ErofsBlockSize::Kib16
        )),
        "GC must reclaim layer held only by an abandoned transaction"
    );
    assert!(
        !orphan_lock.exists(),
        "GC must remove abandoned txn lock file"
    );
    // Pre-owned layer 0 keeps `owner:shared` and loses `txn:orphan-crash-1`.
    let (rec0_after, _) = gc_store.get_layer(&layers[0].diff_id).unwrap().unwrap();
    assert!(rec0_after.refs.contains("owner:shared"));
    assert!(!rec0_after.refs.contains(orphan_txn_ref));

    // Live transaction's layer and ref MUST survive GC untouched!
    let (live_rec, _) = gc_store
        .get_layer(&live_layer.diff_id)
        .unwrap()
        .expect("live txn layer must NOT be reclaimed by GC");
    assert!(live_rec.refs.contains(live_txn.owner_ref()));

    // Dropping `live_txn` rolls back its ref cleanly so a follow-up GC reclaims it.
    drop(live_txn);
    let gc_after_live_drop = gc_store.gc_unreferenced().unwrap();
    assert!(
        gc_after_live_drop
            .removed_layer_keys
            .contains(&layer_index_key(&live_layer.diff_id, ErofsBlockSize::Kib16))
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn containerd_runtime_removal_is_resumable_idempotent_unmounts_shared_layers_and_serializes_ops() {
    let root = temp_dir("b36-removal-and-shared-layers");
    let layout_dir = root.join("oci-layout");
    let store_dir = root.join("store");

    let layers = vec![
        make_layer(&[("base.txt", b"base\n")], TestCodec::Gzip),
        make_layer(&[("app.txt", b"app\n")], TestCodec::Zstd),
    ];
    let diff_ids: Vec<String> = layers.iter().map(|l| l.diff_id.clone()).collect();
    write_oci_layout(
        &layout_dir,
        "ghcr.io/hack/b36:1",
        &layers,
        json!({
            "architecture": "arm64",
            "os": "linux",
            "rootfs": { "type": "layers", "diff_ids": diff_ids }
        }),
    );

    let store = Arc::new(ErofsLayerStore::open(&store_dir).unwrap());
    let ingested = ingest_oci_layout(
        &store,
        &layout_dir,
        OciIngestOptions::with_block_size("ingest:b36", ErofsBlockSize::Kib16),
    )
    .unwrap();

    let runtime = Arc::new(ContainerdErofsRuntime::new(
        Arc::clone(&store),
        InMemoryGuestTransport::new(),
        ContainerdPlanOptions::guest_16k(),
    ));
    let prepared = runtime.prepare_image(&ingested.image_layer_spec).unwrap();

    let make_spec = |name: &str| ContainerSpec {
        name: name.to_owned(),
        image_digest: prepared.image_digest.clone(),
        command: vec!["/bin/sh".to_owned()],
        args: vec!["-c".to_owned(), "sleep 1".to_owned()],
        env: BTreeMap::new(),
        working_dir: Some("/".to_owned()),
        mounts: Vec::new(),
        labels: BTreeMap::new(),
        memory_limit_bytes: None,
        cpu_quota_micros: None,
    };

    // 1. Partial failure during `teardown_overlay` leaves removal resumable and blocks `start_container`.
    let cid1 = runtime
        .create_container(&make_spec("resumable-overlay"))
        .unwrap();
    assert_eq!(runtime.transport().attached_virtio_blk().unwrap().len(), 2);
    assert_eq!(runtime.transport().mounted_erofs_mounts().unwrap().len(), 2);

    runtime
        .transport()
        .fail_next_operation("teardown_overlay", "transient EBUSY")
        .unwrap();
    let err = runtime
        .remove_container(&cid1, false)
        .expect_err("injected teardown_overlay error must surface");
    assert!(matches!(
        err,
        RuntimeError::Backend {
            operation: "teardown_overlay",
            ..
        }
    ));

    // Container must still be tracked for retry, and `start_container` must fail closed.
    let start_err = runtime
        .start_container(&cid1)
        .expect_err("partially removed container must not be startable");
    assert!(matches!(start_err, RuntimeError::InvalidState { .. }));

    // Retrying `remove_container` succeeds (already-deleted crun skipped, overlay torn down,
    // lower layers unmounted, virtio-blk detached, and store refs released).
    runtime
        .remove_container(&cid1, false)
        .expect("retry remove_container after teardown_overlay failure must succeed");
    assert!(runtime.transport().active_overlays().unwrap().is_empty());
    assert!(
        runtime
            .transport()
            .mounted_erofs_mounts()
            .unwrap()
            .is_empty()
    );
    assert!(
        runtime
            .transport()
            .attached_virtio_blk()
            .unwrap()
            .is_empty()
    );
    for diff_id in &diff_ids {
        let (rec, _) = store.get_layer(diff_id).unwrap().unwrap();
        assert!(!rec.refs.contains(&format!("runtime:container:{cid1}")));
    }

    // 2. Partial failure during `unmount_erofs_layers` is also cleanly resumable.
    let cid2 = runtime
        .create_container(&make_spec("resumable-unmount"))
        .unwrap();
    runtime
        .transport()
        .fail_next_operation("unmount_erofs_layers", "transient unmount error")
        .unwrap();
    let err = runtime
        .remove_container(&cid2, false)
        .expect_err("injected unmount_erofs_layers error must surface");
    assert!(matches!(
        err,
        RuntimeError::Backend {
            operation: "unmount_erofs_layers",
            ..
        }
    ));
    runtime
        .remove_container(&cid2, false)
        .expect("retry remove_container after unmount failure must succeed");
    assert!(
        runtime
            .transport()
            .mounted_erofs_mounts()
            .unwrap()
            .is_empty()
    );
    assert!(
        runtime
            .transport()
            .attached_virtio_blk()
            .unwrap()
            .is_empty()
    );

    // 3. External `ContainerNotFound` from `remove_crun_container` still completes full cleanup.
    let cid3 = runtime
        .create_container(&make_spec("external-delete"))
        .unwrap();
    runtime
        .transport()
        .remove_crun_container(&cid3, false)
        .expect("simulate out-of-band crun delete");
    runtime
        .remove_container(&cid3, false)
        .expect("remove_container must treat already-deleted crun as idempotent");
    assert!(runtime.transport().active_overlays().unwrap().is_empty());
    assert!(
        runtime
            .transport()
            .mounted_erofs_mounts()
            .unwrap()
            .is_empty()
    );
    assert!(
        runtime
            .transport()
            .attached_virtio_blk()
            .unwrap()
            .is_empty()
    );

    // 4. Shared lower layers across two containers: removing container A keeps lower layers
    //    mounted for container B; removing container B unmounts and detaches everything.
    let shared_a = runtime.create_container(&make_spec("shared-a")).unwrap();
    let shared_b = runtime.create_container(&make_spec("shared-b")).unwrap();
    assert_eq!(runtime.transport().mounted_erofs_mounts().unwrap().len(), 2);
    assert_eq!(runtime.transport().attached_virtio_blk().unwrap().len(), 2);

    runtime.remove_container(&shared_a, false).unwrap();
    assert_eq!(
        runtime.transport().mounted_erofs_mounts().unwrap().len(),
        2,
        "shared lower layers must stay mounted while shared-b is still alive"
    );
    assert_eq!(
        runtime.transport().attached_virtio_blk().unwrap().len(),
        2,
        "shared virtio-blk devices must stay attached while shared-b is still alive"
    );

    runtime.remove_container(&shared_b, false).unwrap();
    assert!(
        runtime
            .transport()
            .mounted_erofs_mounts()
            .unwrap()
            .is_empty()
    );
    assert!(
        runtime
            .transport()
            .attached_virtio_blk()
            .unwrap()
            .is_empty()
    );

    // 5. Concurrent start/stop/remove serialization on the same container never corrupts state.
    let race_cid = runtime
        .create_container(&make_spec("concurrent-ops"))
        .unwrap();
    let r_start = Arc::clone(&runtime);
    let c_start = race_cid.clone();
    let r_stop = Arc::clone(&runtime);
    let c_stop = race_cid.clone();
    let r_rm = Arc::clone(&runtime);
    let c_rm = race_cid.clone();

    let t1 = std::thread::spawn(move || r_start.start_container(&c_start));
    let t2 = std::thread::spawn(move || r_stop.stop_container(&c_stop, 5));
    let t3 = std::thread::spawn(move || r_rm.remove_container(&c_rm, true));

    let _ = t1.join().expect("start thread panicked");
    let _ = t2.join().expect("stop thread panicked");
    t3.join()
        .expect("remove thread panicked")
        .expect("force remove must succeed cleanly");
    assert!(runtime.transport().active_overlays().unwrap().is_empty());
    assert!(
        runtime
            .transport()
            .mounted_erofs_mounts()
            .unwrap()
            .is_empty()
    );
    assert!(
        runtime
            .transport()
            .attached_virtio_blk()
            .unwrap()
            .is_empty()
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn prepare_image_verifies_canonical_store_blob_and_rejects_tampered_hash_or_spoofed_path() {
    let root = temp_dir("b37-canonical-store-verification");
    let layout_dir = root.join("oci-layout");
    let store_dir = root.join("store");

    let layers = vec![make_layer(
        &[("etc/hello.txt", b"canonical\n")],
        TestCodec::Gzip,
    )];
    write_oci_layout(
        &layout_dir,
        "ghcr.io/hack/b37:1",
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
        OciIngestOptions::with_block_size("ingest:b37", ErofsBlockSize::Kib16),
    )
    .unwrap();

    let runtime = ContainerdErofsRuntime::new(
        Arc::clone(&store),
        InMemoryGuestTransport::new(),
        ContainerdPlanOptions::guest_16k(),
    );

    // 1. Tampered `erofs_sha256` must be rejected and pin ZERO runtime refs.
    let mut bad_hash_spec = ingested.image_layer_spec.clone();
    bad_hash_spec.layers[0].erofs_sha256 = format!("sha256:{}", "0".repeat(64));
    let err = runtime
        .prepare_image(&bad_hash_spec)
        .expect_err("tampered erofs_sha256 must be rejected");
    assert!(
        matches!(
            err,
            RuntimeError::InvalidLayer {
                source: StoreError::DigestMismatch {
                    kind: "erofs_sha256",
                    ..
                },
                ..
            }
        ),
        "unexpected error for tampered hash: {err}"
    );
    let (rec_after_hash, _) = store.get_layer(&layers[0].diff_id).unwrap().unwrap();
    assert!(
        !rec_after_hash
            .refs
            .iter()
            .any(|r| r.starts_with("runtime:"))
    );

    // 2. Spoofed external `erofs_path` (even with byte-for-byte identical valid EROFS content!)
    //    must be rejected and pin ZERO runtime refs.
    let external_copy = root.join("spoofed-outside-store.erofs");
    fs::copy(
        &ingested.image_layer_spec.layers[0].erofs_path,
        &external_copy,
    )
    .unwrap();
    let mut spoofed_path_spec = ingested.image_layer_spec.clone();
    spoofed_path_spec.layers[0].erofs_path = external_copy.clone();
    let err = runtime
        .prepare_image(&spoofed_path_spec)
        .expect_err("external spoofed erofs_path must be rejected");
    assert!(
        matches!(err, RuntimeError::InvalidSpec { ref detail } if detail.contains("canonical")),
        "unexpected error for spoofed path: {err}"
    );
    let (rec_after_spoof, _) = store.get_layer(&layers[0].diff_id).unwrap().unwrap();
    assert!(
        !rec_after_spoof
            .refs
            .iter()
            .any(|r| r.starts_with("runtime:"))
    );

    // 3. Valid canonical ImageLayerSpec pins verified canonical store blob and mounts ONLY it.
    let canonical_blob_path =
        fs::canonicalize(&ingested.image_layer_spec.layers[0].erofs_path).unwrap();
    let prepared = runtime
        .prepare_image(&ingested.image_layer_spec)
        .expect("canonical image spec must succeed");
    assert_eq!(prepared.erofs_layers, vec![canonical_blob_path.clone()]);

    let cid = runtime
        .create_container(&ContainerSpec {
            name: "canonical-ctr".to_owned(),
            image_digest: prepared.image_digest.clone(),
            command: vec!["/bin/true".to_owned()],
            args: Vec::new(),
            env: BTreeMap::new(),
            working_dir: Some("/".to_owned()),
            mounts: Vec::new(),
            labels: BTreeMap::new(),
            memory_limit_bytes: None,
            cpu_quota_micros: None,
        })
        .expect("create container with canonical blob");
    let plan = runtime.container_plan(&cid).unwrap();
    assert_eq!(plan.virtio_blk_attachments.len(), 1);
    assert_eq!(plan.virtio_blk_attachments[0].path, canonical_blob_path);
    assert_ne!(plan.virtio_blk_attachments[0].path, external_copy);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn containerd_runtime_allocates_distinct_blk_slots_and_separates_4k_and_16k_mountpoints() {
    let root = temp_dir("b3-r2-slots-and-blocksize");
    let layout_dir = root.join("oci-layout");
    let store_dir = root.join("store");

    let layer = make_layer(&[("etc/dual.txt", b"dual-block-size\n")], TestCodec::Gzip);
    write_oci_layout(
        &layout_dir,
        "ghcr.io/hack/dual:1",
        std::slice::from_ref(&layer),
        json!({
            "architecture": "arm64",
            "os": "linux",
            "rootfs": { "type": "layers", "diff_ids": [layer.diff_id] }
        }),
    );

    let store = Arc::new(ErofsLayerStore::open(&store_dir).unwrap());
    let ingested_4k = ingest_oci_layout(
        &store,
        &layout_dir,
        OciIngestOptions::with_block_size("ingest:dual-4k", ErofsBlockSize::Kib4),
    )
    .unwrap();
    let ingested_16k = ingest_oci_layout(
        &store,
        &layout_dir,
        OciIngestOptions::with_block_size("ingest:dual-16k", ErofsBlockSize::Kib16),
    )
    .unwrap();

    // Give the two prepared images distinct digests so both can be prepared concurrently
    // on a 16 KiB guest runtime (where both 4 KiB and 16 KiB layers are valid `<= PAGE_SIZE`).
    let mut spec_4k = ingested_4k.image_layer_spec.clone();
    spec_4k.image_digest =
        hack_image_store::ImageDigest::parse(sha256_digest(b"image-4k")).unwrap();
    let mut spec_16k = ingested_16k.image_layer_spec.clone();
    spec_16k.image_digest =
        hack_image_store::ImageDigest::parse(sha256_digest(b"image-16k")).unwrap();

    let runtime = ContainerdErofsRuntime::new(
        Arc::clone(&store),
        InMemoryGuestTransport::new(),
        ContainerdPlanOptions::guest_16k(),
    );
    let prep_4k = runtime.prepare_image(&spec_4k).unwrap();
    let prep_16k = runtime.prepare_image(&spec_16k).unwrap();

    let c_4k = runtime
        .create_container(&ContainerSpec {
            name: "ctr-4k".to_owned(),
            image_digest: prep_4k.image_digest.clone(),
            command: vec!["/bin/true".to_owned()],
            args: Vec::new(),
            env: BTreeMap::new(),
            working_dir: Some("/".to_owned()),
            mounts: Vec::new(),
            labels: BTreeMap::new(),
            memory_limit_bytes: None,
            cpu_quota_micros: None,
        })
        .expect("create 4k container");

    let c_16k = runtime
        .create_container(&ContainerSpec {
            name: "ctr-16k".to_owned(),
            image_digest: prep_16k.image_digest.clone(),
            command: vec!["/bin/true".to_owned()],
            args: Vec::new(),
            env: BTreeMap::new(),
            working_dir: Some("/".to_owned()),
            mounts: Vec::new(),
            labels: BTreeMap::new(),
            memory_limit_bytes: None,
            cpu_quota_micros: None,
        })
        .expect("create 16k container concurrently without colliding");

    let plan_4k = runtime.container_plan(&c_4k).unwrap();
    let plan_16k = runtime.container_plan(&c_16k).unwrap();

    assert!(plan_4k.guest_erofs_mounts[0].layer_id.ends_with("-4k"));
    assert!(plan_16k.guest_erofs_mounts[0].layer_id.ends_with("-16k"));
    assert_ne!(
        plan_4k.guest_erofs_mounts[0].mount_point, plan_16k.guest_erofs_mounts[0].mount_point,
        "4k and 16k variants of the same diff_id must have distinct guest mountpoints"
    );
    assert_ne!(
        plan_4k.virtio_blk_attachments[0].guest_device,
        plan_16k.virtio_blk_attachments[0].guest_device,
        "concurrent containers with distinct layers must receive distinct guest virtio-blk devices"
    );
    assert_ne!(
        plan_4k.virtio_blk_attachments[0].id,
        plan_16k.virtio_blk_attachments[0].id,
    );
    assert_eq!(runtime.transport().mounted_erofs_mounts().unwrap().len(), 2);
    assert_eq!(runtime.transport().attached_virtio_blk().unwrap().len(), 2);

    // Removing the 4k container must unmount only the 4k mountpoint and keep the 16k mount intact.
    runtime.remove_container(&c_4k, true).unwrap();
    let remaining_mounts = runtime.transport().mounted_erofs_mounts().unwrap();
    assert_eq!(remaining_mounts.len(), 1);
    assert_eq!(
        remaining_mounts[0].mount_point,
        plan_16k.guest_erofs_mounts[0].mount_point
    );

    // Creating a new 4k container reuses the freed device slot cleanly.
    let c_4k_reused = runtime
        .create_container(&ContainerSpec {
            name: "ctr-4k-reused".to_owned(),
            image_digest: prep_4k.image_digest.clone(),
            command: vec!["/bin/true".to_owned()],
            args: Vec::new(),
            env: BTreeMap::new(),
            working_dir: Some("/".to_owned()),
            mounts: Vec::new(),
            labels: BTreeMap::new(),
            memory_limit_bytes: None,
            cpu_quota_micros: None,
        })
        .expect("recreate 4k container reusing freed slot");
    let plan_reused = runtime.container_plan(&c_4k_reused).unwrap();
    assert_eq!(
        plan_reused.virtio_blk_attachments[0].guest_device,
        plan_4k.virtio_blk_attachments[0].guest_device
    );

    runtime.remove_container(&c_4k_reused, true).unwrap();
    runtime.remove_container(&c_16k, true).unwrap();
    assert!(
        runtime
            .transport()
            .mounted_erofs_mounts()
            .unwrap()
            .is_empty()
    );
    assert!(
        runtime
            .transport()
            .attached_virtio_blk()
            .unwrap()
            .is_empty()
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn containerd_runtime_release_image_retries_after_store_failure_and_blocks_during_inflight_create()
{
    use hack_image_store::{
        ContainerId, ContainerStats, ContainerdErofsPlan, GuestContainerStatus, GuestErofsMount,
        ImageDigest, OverlayfsMountSpec, VirtioBlkAttachment,
    };
    use std::sync::Barrier;

    struct BarrierTransport {
        inner: InMemoryGuestTransport,
        enter_mount: Arc<Barrier>,
        resume_mount: Arc<Barrier>,
        block_once: std::sync::atomic::AtomicBool,
    }

    impl GuestRuntimeTransport for BarrierTransport {
        fn mount_erofs_layers(
            &self,
            attachments: &[VirtioBlkAttachment],
            mounts: &[GuestErofsMount],
        ) -> Result<(), RuntimeError> {
            if self
                .block_once
                .swap(false, std::sync::atomic::Ordering::AcqRel)
            {
                self.enter_mount.wait();
                self.resume_mount.wait();
            }
            self.inner.mount_erofs_layers(attachments, mounts)
        }
        fn unmount_erofs_layers(
            &self,
            attachments: &[VirtioBlkAttachment],
            mounts: &[GuestErofsMount],
        ) -> Result<(), RuntimeError> {
            self.inner.unmount_erofs_layers(attachments, mounts)
        }
        fn setup_overlay(
            &self,
            container_id: &ContainerId,
            overlay: &OverlayfsMountSpec,
        ) -> Result<(), RuntimeError> {
            self.inner.setup_overlay(container_id, overlay)
        }
        fn create_crun_container(&self, plan: &ContainerdErofsPlan) -> Result<(), RuntimeError> {
            self.inner.create_crun_container(plan)
        }
        fn start_crun_container(&self, container_id: &ContainerId) -> Result<u32, RuntimeError> {
            self.inner.start_crun_container(container_id)
        }
        fn stop_crun_container(
            &self,
            container_id: &ContainerId,
            timeout_secs: u32,
        ) -> Result<i32, RuntimeError> {
            self.inner.stop_crun_container(container_id, timeout_secs)
        }
        fn remove_crun_container(
            &self,
            container_id: &ContainerId,
            force: bool,
        ) -> Result<(), RuntimeError> {
            self.inner.remove_crun_container(container_id, force)
        }
        fn inspect_crun_container(
            &self,
            container_id: &ContainerId,
        ) -> Result<GuestContainerStatus, RuntimeError> {
            self.inner.inspect_crun_container(container_id)
        }
        fn exec_crun_container(
            &self,
            container_id: &ContainerId,
            spec: &ExecSpec,
        ) -> Result<ExecResult, RuntimeError> {
            self.inner.exec_crun_container(container_id, spec)
        }
        fn stats_crun_container(
            &self,
            container_id: &ContainerId,
        ) -> Result<ContainerStats, RuntimeError> {
            self.inner.stats_crun_container(container_id)
        }
        fn teardown_overlay(
            &self,
            container_id: &ContainerId,
            overlay: &OverlayfsMountSpec,
        ) -> Result<(), RuntimeError> {
            self.inner.teardown_overlay(container_id, overlay)
        }
        fn run_buildkit(&self, spec: &BuildSpec) -> Result<ImageDigest, RuntimeError> {
            self.inner.run_buildkit(spec)
        }
    }

    let root = temp_dir("b3-r2-release-retry-inflight");
    let layout_dir = root.join("oci-layout");
    let store_dir = root.join("store");

    let layer = make_layer(&[("etc/release.txt", b"release-test\n")], TestCodec::Gzip);
    write_oci_layout(
        &layout_dir,
        "ghcr.io/hack/release-retry:1",
        std::slice::from_ref(&layer),
        json!({
            "architecture": "arm64",
            "os": "linux",
            "rootfs": { "type": "layers", "diff_ids": [layer.diff_id] }
        }),
    );

    let store = Arc::new(ErofsLayerStore::open(&store_dir).unwrap());
    let ingested = ingest_oci_layout(
        &store,
        &layout_dir,
        OciIngestOptions::with_block_size("ingest:release", ErofsBlockSize::Kib16),
    )
    .unwrap();

    let enter_mount = Arc::new(Barrier::new(2));
    let resume_mount = Arc::new(Barrier::new(2));
    let transport = BarrierTransport {
        inner: InMemoryGuestTransport::new(),
        enter_mount: Arc::clone(&enter_mount),
        resume_mount: Arc::clone(&resume_mount),
        block_once: std::sync::atomic::AtomicBool::new(true),
    };
    let runtime = Arc::new(ContainerdErofsRuntime::new(
        Arc::clone(&store),
        transport,
        ContainerdPlanOptions::guest_16k(),
    ));

    let prepared = runtime.prepare_image(&ingested.image_layer_spec).unwrap();
    // Release the ingest owner so only the runtime's generation-scoped image ref pins the layer.
    store.release_owner_refs("ingest:release").unwrap();

    // 1. While `create_container` is in flight, `release_image` MUST fail closed.
    let rt_clone = Arc::clone(&runtime);
    let digest_clone = prepared.image_digest.clone();
    let create_handle = std::thread::spawn(move || {
        rt_clone.create_container(&ContainerSpec {
            name: "inflight-ctr".to_owned(),
            image_digest: digest_clone,
            command: vec!["/bin/true".to_owned()],
            args: Vec::new(),
            env: BTreeMap::new(),
            working_dir: Some("/".to_owned()),
            mounts: Vec::new(),
            labels: BTreeMap::new(),
            memory_limit_bytes: None,
            cpu_quota_micros: None,
        })
    });

    enter_mount.wait();
    let err = runtime
        .release_image(&prepared.image_digest)
        .expect_err("release_image must refuse while create_container is in flight");
    assert!(matches!(err, RuntimeError::InvalidState { .. }));
    resume_mount.wait();

    let cid = create_handle.join().unwrap().unwrap();
    runtime.remove_container(&cid, true).unwrap();

    // 2. If store ref release fails during `release_image`, the image stays registered in a
    //    releasing state (rejecting new creates) and retrying `release_image` succeeds cleanly.
    let index_path = store_dir.join("index.json");
    let backup_path = store_dir.join("index.json.bak");
    fs::rename(&index_path, &backup_path).unwrap();
    fs::create_dir(&index_path).unwrap();

    let err = runtime
        .release_image(&prepared.image_digest)
        .expect_err("release_image must surface store error when index.json is unreadable");
    assert!(matches!(
        err,
        RuntimeError::Backend {
            operation: "release_image",
            ..
        }
    ));

    // New creates are refused while image is releasing.
    let create_err = runtime
        .create_container(&ContainerSpec {
            name: "blocked-during-release".to_owned(),
            image_digest: prepared.image_digest.clone(),
            command: vec!["/bin/true".to_owned()],
            args: Vec::new(),
            env: BTreeMap::new(),
            working_dir: Some("/".to_owned()),
            mounts: Vec::new(),
            labels: BTreeMap::new(),
            memory_limit_bytes: None,
            cpu_quota_micros: None,
        })
        .expect_err("create_container must reject an image that is releasing");
    assert!(matches!(create_err, RuntimeError::InvalidState { .. }));

    // Restore index.json and retry release_image -> succeeds and GC reclaims the blob.
    fs::remove_dir(&index_path).unwrap();
    fs::rename(&backup_path, &index_path).unwrap();

    runtime
        .release_image(&prepared.image_digest)
        .expect("retried release_image must succeed");
    let gc = store.gc_unreferenced().unwrap();
    assert_eq!(gc.removed_layers, vec![layer.diff_id]);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn containerd_runtime_rolls_back_partial_mount_failure_and_retains_retryable_cleanup_when_unmount_fails()
 {
    use hack_image_store::{
        ContainerId, ContainerStats, ContainerdErofsPlan, GuestContainerStatus, GuestErofsMount,
        ImageDigest, OverlayfsMountSpec, VirtioBlkAttachment,
    };

    struct PartialMountTransport {
        inner: InMemoryGuestTransport,
        fail_after_first_layer: std::sync::atomic::AtomicBool,
    }

    impl GuestRuntimeTransport for PartialMountTransport {
        fn mount_erofs_layers(
            &self,
            attachments: &[VirtioBlkAttachment],
            mounts: &[GuestErofsMount],
        ) -> Result<(), RuntimeError> {
            if self
                .fail_after_first_layer
                .swap(false, std::sync::atomic::Ordering::AcqRel)
                && !mounts.is_empty()
            {
                // Partially mount the first layer before failing on the remaining layers.
                self.inner
                    .mount_erofs_layers(&attachments[..1], &mounts[..1])?;
                return Err(RuntimeError::Backend {
                    operation: "mount_erofs_layers",
                    detail: "injected mid-batch mount failure".to_owned(),
                });
            }
            self.inner.mount_erofs_layers(attachments, mounts)
        }
        fn unmount_erofs_layers(
            &self,
            attachments: &[VirtioBlkAttachment],
            mounts: &[GuestErofsMount],
        ) -> Result<(), RuntimeError> {
            self.inner.unmount_erofs_layers(attachments, mounts)
        }
        fn setup_overlay(
            &self,
            container_id: &ContainerId,
            overlay: &OverlayfsMountSpec,
        ) -> Result<(), RuntimeError> {
            self.inner.setup_overlay(container_id, overlay)
        }
        fn create_crun_container(&self, plan: &ContainerdErofsPlan) -> Result<(), RuntimeError> {
            self.inner.create_crun_container(plan)
        }
        fn start_crun_container(&self, container_id: &ContainerId) -> Result<u32, RuntimeError> {
            self.inner.start_crun_container(container_id)
        }
        fn stop_crun_container(
            &self,
            container_id: &ContainerId,
            timeout_secs: u32,
        ) -> Result<i32, RuntimeError> {
            self.inner.stop_crun_container(container_id, timeout_secs)
        }
        fn remove_crun_container(
            &self,
            container_id: &ContainerId,
            force: bool,
        ) -> Result<(), RuntimeError> {
            self.inner.remove_crun_container(container_id, force)
        }
        fn inspect_crun_container(
            &self,
            container_id: &ContainerId,
        ) -> Result<GuestContainerStatus, RuntimeError> {
            self.inner.inspect_crun_container(container_id)
        }
        fn exec_crun_container(
            &self,
            container_id: &ContainerId,
            spec: &ExecSpec,
        ) -> Result<ExecResult, RuntimeError> {
            self.inner.exec_crun_container(container_id, spec)
        }
        fn stats_crun_container(
            &self,
            container_id: &ContainerId,
        ) -> Result<ContainerStats, RuntimeError> {
            self.inner.stats_crun_container(container_id)
        }
        fn teardown_overlay(
            &self,
            container_id: &ContainerId,
            overlay: &OverlayfsMountSpec,
        ) -> Result<(), RuntimeError> {
            self.inner.teardown_overlay(container_id, overlay)
        }
        fn run_buildkit(&self, spec: &BuildSpec) -> Result<ImageDigest, RuntimeError> {
            self.inner.run_buildkit(spec)
        }
    }

    let root = temp_dir("b3-r2-partial-mount-rollback");
    let layout_dir = root.join("oci-layout");
    let store_dir = root.join("store");

    let layer0 = make_layer(&[("base.txt", b"layer0\n")], TestCodec::Gzip);
    let layer1 = make_layer(&[("top.txt", b"layer1\n")], TestCodec::Zstd);
    let layers = vec![layer0, layer1];
    write_oci_layout(
        &layout_dir,
        "ghcr.io/hack/partial-mount:1",
        &layers,
        json!({
            "architecture": "arm64",
            "os": "linux",
            "rootfs": { "type": "layers", "diff_ids": [layers[0].diff_id, layers[1].diff_id] }
        }),
    );

    let store = Arc::new(ErofsLayerStore::open(&store_dir).unwrap());
    let ingested = ingest_oci_layout(
        &store,
        &layout_dir,
        OciIngestOptions::with_block_size("ingest:partial", ErofsBlockSize::Kib16),
    )
    .unwrap();
    store.release_owner_refs("ingest:partial").unwrap();

    let transport = PartialMountTransport {
        inner: InMemoryGuestTransport::new(),
        fail_after_first_layer: std::sync::atomic::AtomicBool::new(true),
    };
    let runtime = ContainerdErofsRuntime::new(
        Arc::clone(&store),
        transport,
        ContainerdPlanOptions::guest_16k(),
    );
    let prepared = runtime.prepare_image(&ingested.image_layer_spec).unwrap();

    // Part A: partial mount fails, rollback unmount succeeds -> guest mounts cleaned up and no pins leaked.
    let err = runtime
        .create_container(&ContainerSpec {
            name: "partial-ok-rollback".to_owned(),
            image_digest: prepared.image_digest.clone(),
            command: vec!["/bin/true".to_owned()],
            args: Vec::new(),
            env: BTreeMap::new(),
            working_dir: Some("/".to_owned()),
            mounts: Vec::new(),
            labels: BTreeMap::new(),
            memory_limit_bytes: None,
            cpu_quota_micros: None,
        })
        .expect_err("mid-batch mount failure must fail create_container");
    assert!(matches!(
        err,
        RuntimeError::Backend {
            operation: "mount_erofs_layers",
            ..
        }
    ));
    assert!(
        runtime
            .transport()
            .inner
            .mounted_erofs_mounts()
            .unwrap()
            .is_empty(),
        "partial mount must be rolled back immediately on failure"
    );
    assert!(runtime.pending_cleanup_containers().unwrap().is_empty());
    let (rec0, _) = store.get_layer(&layers[0].diff_id).unwrap().unwrap();
    assert!(
        !rec0
            .refs
            .iter()
            .any(|r| r.starts_with("runtime:container:"))
    );

    // Part B: partial mount fails AND rollback unmount ALSO fails -> runtime must retain
    // store pins, mount claims, and a retryable cleanup record until removal succeeds.
    runtime
        .transport()
        .fail_after_first_layer
        .store(true, std::sync::atomic::Ordering::Release);
    runtime
        .transport()
        .inner
        .fail_next_operation("unmount_erofs_layers", "transient guest unmount EBUSY")
        .unwrap();

    let err = runtime
        .create_container(&ContainerSpec {
            name: "partial-failed-rollback".to_owned(),
            image_digest: prepared.image_digest.clone(),
            command: vec!["/bin/true".to_owned()],
            args: Vec::new(),
            env: BTreeMap::new(),
            working_dir: Some("/".to_owned()),
            mounts: Vec::new(),
            labels: BTreeMap::new(),
            memory_limit_bytes: None,
            cpu_quota_micros: None,
        })
        .expect_err("mid-batch mount failure with failed rollback must return error");
    assert!(matches!(
        err,
        RuntimeError::Backend {
            operation: "mount_erofs_layers",
            ..
        }
    ));

    // Layer 0 is still mounted in guest; store pin and pending cleanup record MUST be retained!
    assert_eq!(
        runtime
            .transport()
            .inner
            .mounted_erofs_mounts()
            .unwrap()
            .len(),
        1
    );
    let (rec0, _) = store.get_layer(&layers[0].diff_id).unwrap().unwrap();
    assert!(
        rec0.refs
            .iter()
            .any(|r| r.starts_with("runtime:container:")),
        "store pin must remain held while failed rollback leaves guest mounts active"
    );
    assert!(
        matches!(
            runtime.release_image(&prepared.image_digest),
            Err(RuntimeError::InvalidState { .. })
        ),
        "release_image must fail closed while pending cleanup holds mounted layers"
    );

    let pending = runtime.pending_cleanup_containers().unwrap();
    assert_eq!(pending.len(), 1);

    // While the failed partial mount awaits rollback reconciliation, a second container using
    // those layers MUST be refused instead of falsely reusing an unverified/unmounted layer.
    let reuse_err = runtime
        .create_container(&ContainerSpec {
            name: "must-not-reuse-dirty-mount".to_owned(),
            image_digest: prepared.image_digest.clone(),
            command: vec!["/bin/true".to_owned()],
            args: Vec::new(),
            env: BTreeMap::new(),
            working_dir: Some("/".to_owned()),
            mounts: Vec::new(),
            labels: BTreeMap::new(),
            memory_limit_bytes: None,
            cpu_quota_micros: None,
        })
        .expect_err("create_container must refuse reusing unreconciled mounts");
    assert!(
        matches!(
            reuse_err,
            RuntimeError::InvalidState { ref detail, .. }
                if detail.contains("awaiting rollback cleanup")
        ),
        "expected InvalidState refusing unreconciled mount reuse, got: {reuse_err}"
    );

    // Retry cleanup via `remove_container` once guest transport recovers -> cleans everything up.
    runtime.remove_container(&pending[0], true).unwrap();
    assert!(runtime.pending_cleanup_containers().unwrap().is_empty());
    assert!(
        runtime
            .transport()
            .inner
            .mounted_erofs_mounts()
            .unwrap()
            .is_empty()
    );
    assert!(
        runtime
            .transport()
            .inner
            .attached_virtio_blk()
            .unwrap()
            .is_empty()
    );

    // Once reconciled, creating a new container with the same layers succeeds cleanly.
    let healthy_cid = runtime
        .create_container(&ContainerSpec {
            name: "healthy-after-reconcile".to_owned(),
            image_digest: prepared.image_digest.clone(),
            command: vec!["/bin/true".to_owned()],
            args: Vec::new(),
            env: BTreeMap::new(),
            working_dir: Some("/".to_owned()),
            mounts: Vec::new(),
            labels: BTreeMap::new(),
            memory_limit_bytes: None,
            cpu_quota_micros: None,
        })
        .expect("create_container must succeed once dirty mount is reconciled");
    runtime.remove_container(&healthy_cid, true).unwrap();

    runtime.release_image(&prepared.image_digest).unwrap();
    let gc = store.gc_unreferenced().unwrap();
    assert_eq!(gc.removed_layers.len(), 2);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn containerd_runtime_reconciles_lost_reply_failures_in_setup_overlay_and_create_crun() {
    use hack_image_store::{
        ContainerId, ContainerStats, ContainerdErofsPlan, GuestContainerStatus, GuestErofsMount,
        ImageDigest, OverlayfsMountSpec, VirtioBlkAttachment,
    };

    struct LostReplyTransport {
        inner: InMemoryGuestTransport,
        lost_reply_setup_overlay: std::sync::atomic::AtomicBool,
        lost_reply_create_crun: std::sync::atomic::AtomicBool,
    }

    impl GuestRuntimeTransport for LostReplyTransport {
        fn mount_erofs_layers(
            &self,
            attachments: &[VirtioBlkAttachment],
            mounts: &[GuestErofsMount],
        ) -> Result<(), RuntimeError> {
            self.inner.mount_erofs_layers(attachments, mounts)
        }
        fn unmount_erofs_layers(
            &self,
            attachments: &[VirtioBlkAttachment],
            mounts: &[GuestErofsMount],
        ) -> Result<(), RuntimeError> {
            self.inner.unmount_erofs_layers(attachments, mounts)
        }
        fn setup_overlay(
            &self,
            container_id: &ContainerId,
            overlay: &OverlayfsMountSpec,
        ) -> Result<(), RuntimeError> {
            self.inner.setup_overlay(container_id, overlay)?;
            if self
                .lost_reply_setup_overlay
                .swap(false, std::sync::atomic::Ordering::AcqRel)
            {
                return Err(RuntimeError::Backend {
                    operation: "setup_overlay",
                    detail: "simulated lost reply after guest overlay mounted".to_owned(),
                });
            }
            Ok(())
        }
        fn create_crun_container(&self, plan: &ContainerdErofsPlan) -> Result<(), RuntimeError> {
            self.inner.create_crun_container(plan)?;
            if self
                .lost_reply_create_crun
                .swap(false, std::sync::atomic::Ordering::AcqRel)
            {
                return Err(RuntimeError::Backend {
                    operation: "create_crun_container",
                    detail: "simulated lost reply after guest crun create".to_owned(),
                });
            }
            Ok(())
        }
        fn start_crun_container(&self, container_id: &ContainerId) -> Result<u32, RuntimeError> {
            self.inner.start_crun_container(container_id)
        }
        fn stop_crun_container(
            &self,
            container_id: &ContainerId,
            timeout_secs: u32,
        ) -> Result<i32, RuntimeError> {
            self.inner.stop_crun_container(container_id, timeout_secs)
        }
        fn remove_crun_container(
            &self,
            container_id: &ContainerId,
            force: bool,
        ) -> Result<(), RuntimeError> {
            self.inner.remove_crun_container(container_id, force)
        }
        fn inspect_crun_container(
            &self,
            container_id: &ContainerId,
        ) -> Result<GuestContainerStatus, RuntimeError> {
            self.inner.inspect_crun_container(container_id)
        }
        fn exec_crun_container(
            &self,
            container_id: &ContainerId,
            spec: &ExecSpec,
        ) -> Result<ExecResult, RuntimeError> {
            self.inner.exec_crun_container(container_id, spec)
        }
        fn stats_crun_container(
            &self,
            container_id: &ContainerId,
        ) -> Result<ContainerStats, RuntimeError> {
            self.inner.stats_crun_container(container_id)
        }
        fn teardown_overlay(
            &self,
            container_id: &ContainerId,
            overlay: &OverlayfsMountSpec,
        ) -> Result<(), RuntimeError> {
            self.inner.teardown_overlay(container_id, overlay)
        }
        fn run_buildkit(&self, spec: &BuildSpec) -> Result<ImageDigest, RuntimeError> {
            self.inner.run_buildkit(spec)
        }
    }

    let root = temp_dir("b3-r3-lost-reply-reconciliation");
    let layout_dir = root.join("oci-layout");
    let store_dir = root.join("store");

    let layer = make_layer(&[("etc/app.txt", b"lost-reply\n")], TestCodec::Gzip);
    write_oci_layout(
        &layout_dir,
        "ghcr.io/hack/lost-reply:1",
        std::slice::from_ref(&layer),
        json!({
            "architecture": "arm64",
            "os": "linux",
            "rootfs": { "type": "layers", "diff_ids": [layer.diff_id] }
        }),
    );

    let store = Arc::new(ErofsLayerStore::open(&store_dir).unwrap());
    let ingested = ingest_oci_layout(
        &store,
        &layout_dir,
        OciIngestOptions::with_block_size("ingest:lost-reply", ErofsBlockSize::Kib16),
    )
    .unwrap();
    store.release_owner_refs("ingest:lost-reply").unwrap();

    let runtime = ContainerdErofsRuntime::new(
        Arc::clone(&store),
        LostReplyTransport {
            inner: InMemoryGuestTransport::new(),
            lost_reply_setup_overlay: std::sync::atomic::AtomicBool::new(false),
            lost_reply_create_crun: std::sync::atomic::AtomicBool::new(false),
        },
        ContainerdPlanOptions::guest_16k(),
    );
    let prepared = runtime.prepare_image(&ingested.image_layer_spec).unwrap();
    let make_spec = |name: &str| ContainerSpec {
        name: name.to_owned(),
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

    // 1. `setup_overlay` lost reply + healthy `teardown_overlay` -> overlay & lower layers cleaned up.
    runtime
        .transport()
        .lost_reply_setup_overlay
        .store(true, std::sync::atomic::Ordering::Release);
    let err = runtime
        .create_container(&make_spec("overlay-lost-reply-ok"))
        .expect_err("lost reply on setup_overlay must fail create_container");
    assert!(matches!(
        err,
        RuntimeError::Backend {
            operation: "setup_overlay",
            ..
        }
    ));
    assert!(
        runtime
            .transport()
            .inner
            .active_overlays()
            .unwrap()
            .is_empty(),
        "rollback must tear down overlay mounted before lost reply"
    );
    assert!(
        runtime
            .transport()
            .inner
            .mounted_erofs_mounts()
            .unwrap()
            .is_empty()
    );
    assert!(runtime.pending_cleanup_containers().unwrap().is_empty());

    // 2. `setup_overlay` lost reply + failed `teardown_overlay` -> keep lower layers mounted and
    //    retain pending cleanup + pins until retry `remove_container` succeeds.
    runtime
        .transport()
        .lost_reply_setup_overlay
        .store(true, std::sync::atomic::Ordering::Release);
    runtime
        .transport()
        .inner
        .fail_next_operation("teardown_overlay", "transient overlay EBUSY")
        .unwrap();
    let _ = runtime
        .create_container(&make_spec("overlay-lost-reply-fail-teardown"))
        .expect_err("lost reply on setup_overlay must fail create_container");
    assert_eq!(
        runtime.transport().inner.active_overlays().unwrap().len(),
        1
    );
    assert_eq!(
        runtime
            .transport()
            .inner
            .mounted_erofs_mounts()
            .unwrap()
            .len(),
        1
    );
    let pending = runtime.pending_cleanup_containers().unwrap();
    assert_eq!(pending.len(), 1);
    runtime.remove_container(&pending[0], true).unwrap();
    assert!(runtime.pending_cleanup_containers().unwrap().is_empty());
    assert!(
        runtime
            .transport()
            .inner
            .active_overlays()
            .unwrap()
            .is_empty()
    );
    assert!(
        runtime
            .transport()
            .inner
            .mounted_erofs_mounts()
            .unwrap()
            .is_empty()
    );

    // 3. `create_crun_container` lost reply + healthy `remove_crun_container` -> crun, overlay, and
    //    lower mounts all cleaned up immediately.
    runtime
        .transport()
        .lost_reply_create_crun
        .store(true, std::sync::atomic::Ordering::Release);
    let err = runtime
        .create_container(&make_spec("crun-lost-reply-ok"))
        .expect_err("lost reply on create_crun_container must fail create_container");
    assert!(matches!(
        err,
        RuntimeError::Backend {
            operation: "create_crun_container",
            ..
        }
    ));
    assert!(
        runtime
            .transport()
            .inner
            .active_overlays()
            .unwrap()
            .is_empty()
    );
    assert!(
        runtime
            .transport()
            .inner
            .mounted_erofs_mounts()
            .unwrap()
            .is_empty()
    );
    assert!(runtime.pending_cleanup_containers().unwrap().is_empty());

    // 4. `create_crun_container` lost reply + failed `remove_crun_container` -> retain pending
    //    cleanup (crun_deleted=false), keep it pending even if a subsequent retry also fails at
    //    Step 1, block start_container, and clean up completely once transport recovers.
    runtime
        .transport()
        .lost_reply_create_crun
        .store(true, std::sync::atomic::Ordering::Release);
    runtime
        .transport()
        .inner
        .fail_next_operation("remove_crun_container", "transient crun delete error")
        .unwrap();
    let _ = runtime
        .create_container(&make_spec("crun-lost-reply-fail-delete"))
        .expect_err("lost reply on create_crun_container must fail create_container");
    let pending = runtime.pending_cleanup_containers().unwrap();
    assert_eq!(pending.len(), 1);
    let pending_id = pending[0].clone();
    assert!(
        runtime
            .transport()
            .inner
            .submitted_plan(&pending_id)
            .unwrap()
            .is_some(),
        "guest crun container still exists after failed rollback delete"
    );
    assert_eq!(
        runtime.transport().inner.active_overlays().unwrap().len(),
        1
    );

    // Even if the first retry fails at `remove_crun_container`, the failed-create record must stay
    // in `pending_cleanup_containers` and remain unstartable.
    runtime
        .transport()
        .inner
        .fail_next_operation(
            "remove_crun_container",
            "second transient crun delete error",
        )
        .unwrap();
    let _ = runtime
        .remove_container(&pending_id, true)
        .expect_err("retry with injected failure must return error");
    assert_eq!(
        runtime.pending_cleanup_containers().unwrap(),
        vec![pending_id.clone()]
    );
    assert!(matches!(
        runtime.start_container(&pending_id),
        Err(RuntimeError::InvalidState { .. })
    ));

    // Final retry once guest transport recovers cleans up crun, overlay, lower mounts, and pins.
    runtime.remove_container(&pending_id, true).unwrap();
    assert!(runtime.pending_cleanup_containers().unwrap().is_empty());
    assert!(
        runtime
            .transport()
            .inner
            .submitted_plan(&pending_id)
            .unwrap()
            .is_none()
    );
    assert!(
        runtime
            .transport()
            .inner
            .active_overlays()
            .unwrap()
            .is_empty()
    );
    assert!(
        runtime
            .transport()
            .inner
            .mounted_erofs_mounts()
            .unwrap()
            .is_empty()
    );
    runtime.release_image(&prepared.image_digest).unwrap();
    let gc = store.gc_unreferenced().unwrap();
    assert_eq!(gc.removed_layers, vec![layer.diff_id]);

    let _ = fs::remove_dir_all(&root);
}
