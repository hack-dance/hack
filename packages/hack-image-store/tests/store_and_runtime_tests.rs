use flate2::Compression;
use flate2::write::GzEncoder;
use hack_image_store::{
    BuildSpec, ContainerId, ContainerRuntime, ContainerSpec, ContainerState, ContainerdErofsPlan,
    ContainerdPlanOptions, DEFAULT_NON_ROOT_GID, DEFAULT_NON_ROOT_UID, EROFS_BLOCK_SIZE,
    EROFS_BLOCK_SIZE_4K, ErofsBlockSize, ErofsBuildLimits, ErofsBuildOptions, ErofsLayerInput,
    ErofsLayerStore, ErofsMountMode, ErofsMountSource, ExecResult, ExecSpec, ImageDigest,
    ImageLayerSpec, IngestLayerRequest, LAYER_INDEX_SCHEMA_VERSION, LayerCompression,
    MAX_PLAN_LAYERS, MockContainerRuntime, MountSpec, OCI_RUNTIME_SPEC_VERSION, OciImageRecord,
    OciRlimit, OciRuntimeSpec, RuntimeError, RuntimeKind, StoreError, build_erofs_from_tar_reader,
    format_sha256_digest, layer_index_key, read_erofs_file, verify_erofs_image,
    virtio_blk_device_path,
};
use ruzstd::encoding::{CompressionLevel, compress_to_vec};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

static TEST_STORE_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_store_dir(name: &str) -> PathBuf {
    let seq = TEST_STORE_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "hack-image-store-e2e-{name}-{}-{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp store dir");
    dir
}

fn build_layer_tar(files: &[(&str, &[u8])]) -> Vec<u8> {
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
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

fn zstd_compress(data: &[u8]) -> Vec<u8> {
    compress_to_vec(data, CompressionLevel::Fastest)
}

fn sha256_digest(data: &[u8]) -> String {
    format_sha256_digest(&Sha256::digest(data))
}

/// Reader that counts total bytes read to prove single-pass ingestion and zero reads on dedup hit.
struct CountingReader<R> {
    inner: R,
    bytes_read: Arc<AtomicU64>,
}

impl<R: Read> Read for CountingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.bytes_read.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

/// A store opened through a symlinked root (macOS `/var` -> `/private/var` temp dirs) must
/// canonicalize its root so every blob path it returns is canonical.
#[cfg(unix)]
#[test]
fn open_canonicalizes_symlinked_root_so_blob_paths_are_canonical() {
    let real = temp_store_dir("symlinked-root-real");
    let alias = real.with_file_name(format!(
        "{}-alias",
        real.file_name().unwrap().to_string_lossy()
    ));
    let _ = fs::remove_file(&alias);
    std::os::unix::fs::symlink(&real, &alias).expect("create symlinked store root");

    let store = ErofsLayerStore::open(&alias).expect("open store through symlinked root");
    let canonical_root = fs::canonicalize(&real).unwrap();
    assert_eq!(store.root(), canonical_root.as_path());

    let tar = build_layer_tar(&[("etc/canonical.txt", b"canonical\n")]);
    let diff_id = sha256_digest(&tar);
    let mut req = IngestLayerRequest::new("img:ghcr.io/hack/canonical@sha256:root");
    req.expected_diff_id = Some(diff_id.clone());
    let res = store
        .ingest_layer_stream(&tar[..], &req)
        .expect("ingest layer through symlinked root");

    assert!(res.blob_path.starts_with(&canonical_root));
    assert_eq!(res.blob_path, fs::canonicalize(&res.blob_path).unwrap());
    let (_, looked_up) = store.get_layer(&diff_id).unwrap().expect("layer indexed");
    assert_eq!(looked_up, res.blob_path);
    assert_eq!(store.blob_path(&diff_id).unwrap(), res.blob_path);

    let _ = fs::remove_file(&alias);
    let _ = fs::remove_dir_all(&real);
}

#[test]
fn end_to_end_oci_gzip_zstd_to_erofs_to_container_runtime_and_gc() {
    let root = temp_store_dir("e2e-flow");
    let store = ErofsLayerStore::open(&root).expect("open store");
    let owner_ref = "img:ghcr.io/hack/demo@sha256:base";

    // Layer 1: gzip-compressed base layer.
    let base_tar = build_layer_tar(&[
        ("etc/os-release", b"NAME=HackLinux\nVERSION=4A\n"),
        ("usr/bin/app", b"#!/bin/sh\necho hello\n"),
    ]);
    let base_diff_id = sha256_digest(&base_tar);
    let base_gz = gzip_compress(&base_tar);
    let base_comp_digest = sha256_digest(&base_gz);

    let mut req1 = IngestLayerRequest::new(owner_ref);
    req1.expected_diff_id = Some(base_diff_id.clone());
    req1.expected_compressed_digest = Some(base_comp_digest.clone());

    let bytes_read_1 = Arc::new(AtomicU64::new(0));
    let reader1 = CountingReader {
        inner: &base_gz[..],
        bytes_read: Arc::clone(&bytes_read_1),
    };
    let res1 = store
        .ingest_layer_stream(reader1, &req1)
        .expect("ingest gzip layer");
    assert!(!res1.deduplicated);
    assert_eq!(bytes_read_1.load(Ordering::Relaxed), base_gz.len() as u64);
    assert_eq!(res1.record.diff_id, base_diff_id);
    assert_eq!(res1.record.compressed_digest, base_comp_digest);
    assert_eq!(res1.record.erofs_bytes % (EROFS_BLOCK_SIZE as u64), 0);

    // Check immutable 0o444 permissions on Unix.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&res1.blob_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o444);
    }

    // Layer 2: zstd-compressed app layer with multi-frame + skippable frame prefix!
    let app_tar = build_layer_tar(&[
        ("app/config.json", b"{\"port\":8080}\n"),
        ("app/.wh.legacy", b""),
        ("app/data.bin", &[0x5Au8; 20_000]),
    ]);
    let app_diff_id = sha256_digest(&app_tar);
    let mid = app_tar.len() / 2;
    let mut app_zstd = Vec::new();
    // Prepend an RFC 8878 skippable frame (magic 0x184D2A50, 4 bytes payload).
    app_zstd.extend_from_slice(&0x184D_2A50u32.to_le_bytes());
    app_zstd.extend_from_slice(&4u32.to_le_bytes());
    app_zstd.extend_from_slice(b"HACK");
    app_zstd.extend_from_slice(&zstd_compress(&app_tar[..mid]));
    app_zstd.extend_from_slice(&zstd_compress(&app_tar[mid..]));

    let mut req2 = IngestLayerRequest::new(owner_ref);
    req2.expected_diff_id = Some(app_diff_id.clone());
    let res2 = store
        .ingest_layer_stream(&app_zstd[..], &req2)
        .expect("ingest multi-frame zstd layer");
    assert!(!res2.deduplicated);
    assert_eq!(res2.record.diff_id, app_diff_id);

    // Verify full EROFS integrity and file contents of both stored layers.
    let s1 = store.verify_layer(&base_diff_id).unwrap();
    assert_eq!(s1.regular_files, 2);
    assert_eq!(
        read_erofs_file(&res1.blob_path, "etc/os-release").unwrap(),
        b"NAME=HackLinux\nVERSION=4A\n"
    );
    let s2 = store.verify_layer(&app_diff_id).unwrap();
    assert_eq!(s2.regular_files, 2);
    assert_eq!(s2.whiteouts, 1);
    assert_eq!(
        read_erofs_file(&res2.blob_path, "app/data.bin").unwrap(),
        vec![0x5Au8; 20_000]
    );

    // Pass both pre-built EROFS layers into ContainerRuntime::prepare_image!
    let runtime = MockContainerRuntime::containerd_erofs();
    assert_eq!(runtime.runtime_kind(), RuntimeKind::ContainerdErofs);

    let image_digest = ImageDigest::parse(sha256_digest(b"demo-image-config-v1")).unwrap();
    let prepared = runtime
        .prepare_image(&ImageLayerSpec {
            image_ref: "ghcr.io/hack/demo:v1".to_owned(),
            image_digest: image_digest.clone(),
            platform: "linux/arm64".to_owned(),
            layers: vec![
                ErofsLayerInput {
                    diff_id: res1.record.diff_id.clone(),
                    compressed_digest: res1.record.compressed_digest.clone(),
                    erofs_path: res1.blob_path.clone(),
                    erofs_sha256: res1.record.erofs_sha256.clone(),
                    erofs_bytes: res1.record.erofs_bytes,
                },
                ErofsLayerInput {
                    diff_id: res2.record.diff_id.clone(),
                    compressed_digest: res2.record.compressed_digest.clone(),
                    erofs_path: res2.blob_path.clone(),
                    erofs_sha256: res2.record.erofs_sha256.clone(),
                    erofs_bytes: res2.record.erofs_bytes,
                },
            ],
        })
        .expect("prepare image from EROFS layers");
    assert_eq!(prepared.erofs_layers.len(), 2);
    assert!(prepared.snapshot_key.starts_with("erofs-snap-"));

    // Create -> inspect -> start -> exec -> stats -> stop -> remove lifecycle.
    let ctr_id = runtime
        .create_container(&ContainerSpec {
            name: "demo-web".to_owned(),
            image_digest: image_digest.clone(),
            command: vec!["/usr/bin/app".to_owned()],
            args: vec![],
            env: BTreeMap::from([("PORT".to_owned(), "8080".to_owned())]),
            working_dir: Some("/app".to_owned()),
            mounts: vec![],
            labels: BTreeMap::from([("hack.service".to_owned(), "web".to_owned())]),
            memory_limit_bytes: Some(256 * 1024 * 1024),
            cpu_quota_micros: Some(100_000),
        })
        .expect("create container");

    let insp = runtime.inspect_container(&ctr_id).unwrap();
    assert_eq!(insp.state, ContainerState::Created);
    assert_eq!(insp.erofs_layers.len(), 2);

    // Exec on non-running container must fail.
    assert!(matches!(
        runtime.exec_container(
            &ctr_id,
            &ExecSpec {
                command: vec!["echo".to_owned(), "hi".to_owned()],
                env: BTreeMap::new(),
                working_dir: None,
                timeout_ms: Some(5000),
            }
        ),
        Err(RuntimeError::InvalidState { .. })
    ));

    runtime.start_container(&ctr_id).unwrap();
    assert_eq!(
        runtime.inspect_container(&ctr_id).unwrap().state,
        ContainerState::Running
    );

    runtime
        .stub_exec(
            vec!["/usr/bin/app".to_owned(), "--health".to_owned()],
            ExecResult {
                exit_code: 0,
                stdout: b"ok\n".to_vec(),
                stderr: Vec::new(),
            },
        )
        .unwrap();
    let exec_res = runtime
        .exec_container(
            &ctr_id,
            &ExecSpec {
                command: vec!["/usr/bin/app".to_owned(), "--health".to_owned()],
                env: BTreeMap::new(),
                working_dir: None,
                timeout_ms: Some(5000),
            },
        )
        .unwrap();
    assert_eq!(exec_res.exit_code, 0);
    assert_eq!(exec_res.stdout, b"ok\n");

    let stats = runtime.container_stats(&ctr_id).unwrap();
    assert_eq!(stats.pids_current, 1);
    assert!(stats.cpu_usage_usec >= 2_000);

    // Non-forced removal of running container must fail.
    assert!(matches!(
        runtime.remove_container(&ctr_id, false),
        Err(RuntimeError::InvalidState { .. })
    ));

    runtime.stop_container(&ctr_id, 5).unwrap();
    runtime.remove_container(&ctr_id, false).unwrap();

    // Test on-demand buildkitd hook determinism.
    let build_spec = BuildSpec {
        context_dir: root.clone(),
        dockerfile: "Dockerfile".to_owned(),
        target: Some("release".to_owned()),
        tags: vec!["hack/local:dev".to_owned()],
        build_args: BTreeMap::from([("NODE_ENV".to_owned(), "development".to_owned())]),
        platform: Some("linux/arm64".to_owned()),
        cache_from: vec![],
    };
    let d1 = runtime.build_image(&build_spec).unwrap();
    let d2 = runtime.build_image(&build_spec).unwrap();
    assert_eq!(d1, d2);

    // Release owner refs and run GC: both blobs must be reclaimed cleanly.
    let touched = store.release_owner_refs(owner_ref).unwrap();
    assert_eq!(touched, 2);
    let gc = store.gc_unreferenced().unwrap();
    assert_eq!(gc.removed_layers.len(), 2);
    assert_eq!(
        gc.reclaimed_bytes,
        res1.record.erofs_bytes + res2.record.erofs_bytes
    );
    assert!(!res1.blob_path.exists());
    assert!(!res2.blob_path.exists());
    assert!(store.list_layers().unwrap().is_empty());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn deduplication_skips_stream_read_on_known_diff_id_and_cross_codec_matches() {
    let root = temp_store_dir("dedup");
    let store = ErofsLayerStore::open(&root).unwrap();

    let tar_bytes = build_layer_tar(&[("lib/libdemo.so", &[0x42u8; 32_768])]);
    let diff_id = sha256_digest(&tar_bytes);
    let gz_bytes = gzip_compress(&tar_bytes);
    let zstd_bytes = zstd_compress(&tar_bytes);

    // First ingest via gzip with owner-a.
    let mut req_a = IngestLayerRequest::new("owner-a");
    req_a.expected_diff_id = Some(diff_id.clone());
    let first = store.ingest_layer_stream(&gz_bytes[..], &req_a).unwrap();
    assert!(!first.deduplicated);

    // Fast-path dedup hit with owner-b: reader MUST NOT be touched at all (0 bytes read).
    let read_counter = Arc::new(AtomicU64::new(0));
    let reader = CountingReader {
        inner: &zstd_bytes[..],
        bytes_read: Arc::clone(&read_counter),
    };
    let mut req_b = IngestLayerRequest::new("owner-b");
    req_b.expected_diff_id = Some(diff_id.clone());
    let second = store.ingest_layer_stream(reader, &req_b).unwrap();
    assert!(second.deduplicated);
    assert_eq!(read_counter.load(Ordering::Relaxed), 0);
    assert_eq!(second.blob_path, first.blob_path);
    assert_eq!(second.record.refs.len(), 2);

    // Streaming dedup hit without expected_diff_id using zstd encoding of same tar.
    let req_c = IngestLayerRequest::new("owner-c");
    let third = store.ingest_layer_stream(&zstd_bytes[..], &req_c).unwrap();
    assert!(third.deduplicated);
    assert_eq!(third.record.refs.len(), 3);
    assert_eq!(third.record.erofs_sha256, first.record.erofs_sha256);

    // Releasing owner-a and owner-b still leaves owner-c pinning the layer.
    store.release_ref(&diff_id, "owner-a").unwrap();
    store.release_ref(&diff_id, "owner-b").unwrap();
    let gc1 = store.gc_unreferenced().unwrap();
    assert!(gc1.removed_layers.is_empty());
    assert!(first.blob_path.exists());

    // Releasing final owner allows GC to reclaim it.
    store.release_ref(&diff_id, "owner-c").unwrap();
    let gc2 = store.gc_unreferenced().unwrap();
    assert_eq!(gc2.removed_layers, vec![diff_id]);
    assert!(!first.blob_path.exists());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn digest_mismatch_and_crash_orphan_recovery_are_clean() {
    let root = temp_store_dir("crash-recovery");
    let store = ErofsLayerStore::open(&root).unwrap();

    let tar_bytes = build_layer_tar(&[("a.txt", b"hello")]);
    let wrong_digest = format!("sha256:{}", "0".repeat(64));

    let mut req = IngestLayerRequest::new("owner-1");
    req.expected_diff_id = Some(wrong_digest);
    req.compression = LayerCompression::Plain;
    let err = store.ingest_layer_stream(&tar_bytes[..], &req).unwrap_err();
    assert!(matches!(
        err,
        StoreError::DigestMismatch {
            kind: "diff_id",
            ..
        }
    ));

    // Verify RAII guard left zero temp files behind on failure.
    let tmp_entries: Vec<_> = fs::read_dir(root.join("tmp")).unwrap().collect();
    assert!(tmp_entries.is_empty());

    // Plant simulated crash orphans: an unindexed blob and a stale temp file.
    let orphan_hex = "a".repeat(64);
    let orphan_blob = root
        .join("blobs")
        .join("sha256")
        .join(format!("{orphan_hex}.erofs"));
    let orphan_tmp = root.join("tmp").join("crashed-ingest.erofs.tmp");
    fs::write(&orphan_blob, vec![0u8; EROFS_BLOCK_SIZE]).unwrap();
    fs::write(&orphan_tmp, b"partial-write").unwrap();

    let gc = store.gc_unreferenced().unwrap();
    assert_eq!(gc.removed_orphan_blobs, 1);
    assert_eq!(gc.removed_orphan_temps, 1);
    assert_eq!(gc.reclaimed_bytes, (EROFS_BLOCK_SIZE as u64) + 13);
    assert!(!orphan_blob.exists());
    assert!(!orphan_tmp.exists());

    // Corrupt index.json must be rejected cleanly on reopen.
    fs::write(
        root.join("index.json"),
        b"{ \"version\": 99, \"layers\": {} }",
    )
    .unwrap();
    let reopen_err = ErofsLayerStore::open(&root).unwrap_err();
    assert!(matches!(reopen_err, StoreError::CorruptIndex { .. }));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn benchmark_multi_mb_oci_layer_ingestion() {
    let root = temp_store_dir("bench-multi-mb");
    let store = ErofsLayerStore::open(&root).unwrap();

    // Synthesize an 8 MiB OCI layer across 64 files (mix of compressible text & binary chunks).
    let file_count = 64usize;
    let file_size = 128 * 1024; // 128 KiB * 64 = 8 MiB
    let mut payloads: Vec<(String, Vec<u8>)> = Vec::with_capacity(file_count);
    for i in 0..file_count {
        let mut buf = vec![0u8; file_size];
        for (j, byte) in buf.iter_mut().enumerate() {
            *byte = ((i * 131 + j / 16 + (j & 0x1F)) & 0xFF) as u8;
        }
        payloads.push((format!("usr/lib/module_{i:03}.bin"), buf));
    }

    let tar_refs: Vec<(&str, &[u8])> = payloads
        .iter()
        .map(|(p, d)| (p.as_str(), d.as_slice()))
        .collect();
    let raw_tar = build_layer_tar(&tar_refs);
    let gz_tar = gzip_compress(&raw_tar);
    let zstd_tar = zstd_compress(&raw_tar);

    // Measure single-pass gzip -> 16 KiB EROFS ingestion.
    let t_gz = Instant::now();
    let gz_res = store
        .ingest_layer_stream(&gz_tar[..], &IngestLayerRequest::new("bench-gz"))
        .expect("ingest 8 MiB gzip layer");
    let gz_elapsed = t_gz.elapsed();
    let gz_mib_s = (raw_tar.len() as f64 / (1024.0 * 1024.0)) / gz_elapsed.as_secs_f64().max(1e-6);

    // Verify the generated 8 MiB EROFS image completely.
    let summary = verify_erofs_image(&gz_res.blob_path).expect("verify 8 MiB EROFS");
    assert_eq!(summary.regular_files, file_count as u64);
    assert_eq!(summary.total_file_bytes, (file_count * file_size) as u64);

    // Release & GC, then measure single-pass zstd -> 16 KiB EROFS ingestion.
    store.release_owner_refs("bench-gz").unwrap();
    store.gc_unreferenced().unwrap();

    let t_zstd = Instant::now();
    let zstd_res = store
        .ingest_layer_stream(&zstd_tar[..], &IngestLayerRequest::new("bench-zstd"))
        .expect("ingest 8 MiB zstd layer");
    let zstd_elapsed = t_zstd.elapsed();
    let zstd_mib_s =
        (raw_tar.len() as f64 / (1024.0 * 1024.0)) / zstd_elapsed.as_secs_f64().max(1e-6);

    // Identical uncompressed tar must produce byte-for-byte identical EROFS image SHA-256!
    assert_eq!(gz_res.record.diff_id, zstd_res.record.diff_id);
    assert_eq!(gz_res.record.erofs_sha256, zstd_res.record.erofs_sha256);

    eprintln!(
        "[bench] 8 MiB OCI layer -> 16 KiB EROFS: gzip={:.2}ms ({:.1} MiB/s), zstd={:.2}ms ({:.1} MiB/s), erofs_bytes={}",
        gz_elapsed.as_secs_f64() * 1000.0,
        gz_mib_s,
        zstd_elapsed.as_secs_f64() * 1000.0,
        zstd_mib_s,
        zstd_res.record.erofs_bytes,
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn dual_block_size_store_deduplicates_independently_and_isolates_gc() {
    let root = temp_store_dir("dual-blksz-store");
    let store = ErofsLayerStore::open(&root).expect("open store");

    let tar_bytes = build_layer_tar(&[
        ("etc/app.conf", b"mode=dual\n"),
        ("usr/lib/payload.bin", &[0x7Eu8; 10_000]),
    ]);
    let diff_id = sha256_digest(&tar_bytes);
    let gz_bytes = gzip_compress(&tar_bytes);

    // Ingest same OCI layer as both 4 KiB (for current 4 KiB guest kernel) and 16 KiB (Wave 3).
    let mut req_4k = IngestLayerRequest::with_block_size("vm:4k-guest", ErofsBlockSize::Kib4);
    req_4k.expected_diff_id = Some(diff_id.clone());
    let res_4k = store
        .ingest_layer_stream(&gz_bytes[..], &req_4k)
        .expect("ingest 4k layer");

    let mut req_16k = IngestLayerRequest::with_block_size("vm:16k-guest", ErofsBlockSize::Kib16);
    req_16k.expected_diff_id = Some(diff_id.clone());
    let res_16k = store
        .ingest_layer_stream(&gz_bytes[..], &req_16k)
        .expect("ingest 16k layer");

    assert!(!res_4k.deduplicated);
    assert!(!res_16k.deduplicated);
    assert_eq!(res_4k.record.block_size, ErofsBlockSize::Kib4);
    assert_eq!(res_16k.record.block_size, ErofsBlockSize::Kib16);
    assert_ne!(res_4k.blob_path, res_16k.blob_path);
    assert!(res_4k.blob_path.to_string_lossy().ends_with(".4k.erofs"));
    assert!(res_16k.blob_path.to_string_lossy().ends_with(".16k.erofs"));
    assert_ne!(res_4k.record.erofs_sha256, res_16k.record.erofs_sha256);
    assert_eq!(res_4k.record.erofs_bytes % (EROFS_BLOCK_SIZE_4K as u64), 0);
    assert_eq!(res_16k.record.erofs_bytes % (EROFS_BLOCK_SIZE as u64), 0);

    // Fast-path dedup hits independently per block size without touching the input reader.
    let zero_reads_4k = Arc::new(AtomicU64::new(0));
    let mut req_4k_2 = IngestLayerRequest::with_block_size("vm:4k-second", ErofsBlockSize::Kib4);
    req_4k_2.expected_diff_id = Some(diff_id.clone());
    let dedup_4k = store
        .ingest_layer_stream(
            CountingReader {
                inner: &gz_bytes[..],
                bytes_read: Arc::clone(&zero_reads_4k),
            },
            &req_4k_2,
        )
        .expect("dedup 4k");
    assert!(dedup_4k.deduplicated);
    assert_eq!(zero_reads_4k.load(Ordering::Relaxed), 0);
    assert_eq!(dedup_4k.blob_path, res_4k.blob_path);
    assert_eq!(dedup_4k.record.refs.len(), 2);

    // Verify both blobs independently and inspect read-only store state.
    let s4 = store
        .verify_layer_with_block_size(&diff_id, ErofsBlockSize::Kib4)
        .unwrap();
    let s16 = store
        .verify_layer_with_block_size(&diff_id, ErofsBlockSize::Kib16)
        .unwrap();
    assert_eq!(s4.block_size, EROFS_BLOCK_SIZE_4K as u32);
    assert_eq!(s16.block_size, EROFS_BLOCK_SIZE as u32);
    assert_eq!(
        read_erofs_file(&res_4k.blob_path, "usr/lib/payload.bin").unwrap(),
        vec![0x7Eu8; 10_000]
    );
    assert_eq!(
        read_erofs_file(&res_16k.blob_path, "usr/lib/payload.bin").unwrap(),
        vec![0x7Eu8; 10_000]
    );

    let inspection = ErofsLayerStore::inspect_root(&root).expect("inspect store");
    assert_eq!(inspection.schema_version, LAYER_INDEX_SCHEMA_VERSION);
    assert_eq!(inspection.layer_count, 2);
    assert_eq!(inspection.layers_4k, 1);
    assert_eq!(inspection.layers_16k, 1);
    assert!(inspection.layers.iter().all(|l| l.blob_exists));
    assert_eq!(
        store
            .list_layers_for_block_size(ErofsBlockSize::Kib4)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .list_layers_for_block_size(ErofsBlockSize::Kib16)
            .unwrap()
            .len(),
        1
    );

    // Releasing all 4k refs + running GC must remove ONLY the 4k blob, preserving the 16k blob.
    store
        .release_ref_with_block_size(&diff_id, ErofsBlockSize::Kib4, "vm:4k-guest")
        .unwrap();
    store
        .release_ref_with_block_size(&diff_id, ErofsBlockSize::Kib4, "vm:4k-second")
        .unwrap();
    let gc_4k = store.gc_unreferenced().unwrap();
    assert_eq!(
        gc_4k.removed_layer_keys,
        vec![layer_index_key(&diff_id, ErofsBlockSize::Kib4)]
    );
    assert_eq!(gc_4k.removed_layers, vec![diff_id.clone()]);
    assert!(!res_4k.blob_path.exists());
    assert!(res_16k.blob_path.exists());
    assert!(
        store
            .get_layer_with_block_size(&diff_id, ErofsBlockSize::Kib4)
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .get_layer_with_block_size(&diff_id, ErofsBlockSize::Kib16)
            .unwrap()
            .is_some()
    );

    // Reopen from disk, release 16k ref, and confirm full GC.
    let reopened = ErofsLayerStore::open(&root).unwrap();
    reopened
        .release_ref_with_block_size(&diff_id, ErofsBlockSize::Kib16, "vm:16k-guest")
        .unwrap();
    let gc_16k = reopened.gc_unreferenced().unwrap();
    assert_eq!(
        gc_16k.removed_layer_keys,
        vec![layer_index_key(&diff_id, ErofsBlockSize::Kib16)]
    );
    assert!(!res_16k.blob_path.exists());
    assert!(reopened.list_layers().unwrap().is_empty());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn v1_index_schema_migrates_transparently_and_preserves_legacy_blob() {
    let root = temp_store_dir("v1-migration");
    let blobs_dir = root.join("blobs").join("sha256");
    fs::create_dir_all(&blobs_dir).unwrap();

    // Build a real legacy 16 KiB blob at `blobs/sha256/<hex>.erofs` (schema v1 naming).
    let tar_bytes = build_layer_tar(&[("etc/legacy.txt", b"from-v1\n")]);
    let diff_id = sha256_digest(&tar_bytes);
    let hex = diff_id.strip_prefix("sha256:").unwrap();
    let legacy_blob = blobs_dir.join(format!("{hex}.erofs"));
    let report =
        build_erofs_from_tar_reader(&tar_bytes[..], &legacy_blob, &ErofsBuildOptions::default())
            .expect("build legacy 16k blob");
    let erofs_sha256 = sha256_digest(&fs::read(&legacy_blob).unwrap());

    // Write a schema v1 `index.json` (keyed by bare `diff_id`, no `block_size` field).
    let v1_json = serde_json::json!({
        "version": 1,
        "layers": {
            diff_id.clone(): {
                "diff_id": diff_id,
                "compressed_digest": diff_id,
                "erofs_sha256": erofs_sha256,
                "erofs_bytes": report.image_bytes,
                "unpacked_bytes": tar_bytes.len() as u64,
                "entry_count": report.inos,
                "refs": ["legacy-owner"],
                "created_unix_s": 1_700_000_000u64
            }
        }
    });
    fs::write(
        root.join("index.json"),
        serde_json::to_vec_pretty(&v1_json).unwrap(),
    )
    .unwrap();

    // Read-only inspect must load v1 cleanly without mutating disk.
    let insp = ErofsLayerStore::inspect_root(&root).expect("inspect v1 store");
    assert_eq!(insp.layer_count, 1);
    assert_eq!(insp.layers_16k, 1);
    assert_eq!(insp.layers_4k, 0);
    assert!(insp.layers[0].blob_exists);
    assert_eq!(insp.layers[0].blob_path, legacy_blob);

    // Open store: legacy 16k record must verify and deduplicate cleanly, and a 4k copy
    // of the same diff_id must coexist while saving v2 index.json.
    let store = ErofsLayerStore::open(&root).expect("open migrated store");
    let verified = store.verify_layer(&diff_id).expect("verify legacy blob");
    assert_eq!(verified.block_size, EROFS_BLOCK_SIZE as u32);

    let mut req_4k = IngestLayerRequest::with_block_size("new-4k-owner", ErofsBlockSize::Kib4);
    req_4k.compression = LayerCompression::Plain;
    let res_4k = store
        .ingest_layer_stream(&tar_bytes[..], &req_4k)
        .expect("ingest 4k alongside v1 16k");
    assert!(!res_4k.deduplicated);
    assert!(res_4k.blob_path.to_string_lossy().ends_with(".4k.erofs"));
    assert!(legacy_blob.exists());

    // GC must NOT treat the migrated legacy `<hex>.erofs` blob as an orphan while pinned!
    let gc = store.gc_unreferenced().unwrap();
    assert_eq!(gc.removed_orphan_blobs, 0);
    assert!(legacy_blob.exists());
    assert!(res_4k.blob_path.exists());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn containerd_erofs_plan_virtio_blk_overlayfs_order_and_oci_1_1_spec() {
    let root = temp_store_dir("containerd-plan-4k");
    let store = ErofsLayerStore::open(&root).unwrap();

    // Ingest 3 ordered OCI layers (base -> runtime -> app) in 4 KiB mode for Hack's 4 KiB kernel.
    let base_tar = build_layer_tar(&[("etc/os-release", b"NAME=Hack\n")]);
    let runtime_tar = build_layer_tar(&[("usr/bin/node", b"node-binary")]);
    let app_tar = build_layer_tar(&[("app/server.js", b"console.log('ok')\n")]);

    let l0 = store
        .ingest_layer_stream(
            &base_tar[..],
            &IngestLayerRequest::with_block_size("img:plan", ErofsBlockSize::Kib4),
        )
        .unwrap();
    let l1 = store
        .ingest_layer_stream(
            &runtime_tar[..],
            &IngestLayerRequest::with_block_size("img:plan", ErofsBlockSize::Kib4),
        )
        .unwrap();
    let l2 = store
        .ingest_layer_stream(
            &app_tar[..],
            &IngestLayerRequest::with_block_size("img:plan", ErofsBlockSize::Kib4),
        )
        .unwrap();

    let runtime = MockContainerRuntime::containerd_erofs();
    let image_digest = ImageDigest::parse(sha256_digest(b"plan-image-v1")).unwrap();
    let prepared = runtime
        .prepare_image(&ImageLayerSpec {
            image_ref: "ghcr.io/hack/app:dev".to_owned(),
            image_digest: image_digest.clone(),
            platform: "linux/arm64".to_owned(),
            layers: [&l0, &l1, &l2]
                .into_iter()
                .map(|r| ErofsLayerInput {
                    diff_id: r.record.diff_id.clone(),
                    compressed_digest: r.record.compressed_digest.clone(),
                    erofs_path: r.blob_path.clone(),
                    erofs_sha256: r.record.erofs_sha256.clone(),
                    erofs_bytes: r.record.erofs_bytes,
                })
                .collect(),
        })
        .expect("prepare 4k image");

    let ctr_id = ContainerId::new("ctr-web-01").unwrap();
    let spec = ContainerSpec {
        name: "web-01".to_owned(),
        image_digest,
        command: vec!["/usr/bin/node".to_owned()],
        args: vec!["/app/server.js".to_owned(), "--port=3000".to_owned()],
        env: BTreeMap::from([
            ("NODE_ENV".to_owned(), "production".to_owned()),
            ("PORT".to_owned(), "3000".to_owned()),
        ]),
        working_dir: Some("/app".to_owned()),
        mounts: vec![MountSpec {
            source: PathBuf::from("/workspace"),
            target: "/app/src".to_owned(),
            read_only: true,
        }],
        labels: BTreeMap::from([("hack.service".to_owned(), "web".to_owned())]),
        memory_limit_bytes: Some(512 * 1024 * 1024),
        cpu_quota_micros: Some(200_000),
    };

    let options = ContainerdPlanOptions::guest_4k();
    let plan = ContainerdErofsPlan::plan_verified(&prepared, &ctr_id, &spec, &options)
        .expect("plan verified 4k container");
    let plan2 = ContainerdErofsPlan::plan_verified(&prepared, &ctr_id, &spec, &options)
        .expect("plan deterministic repeat");
    assert_eq!(
        serde_json::to_string(&plan).unwrap(),
        serde_json::to_string(&plan2).unwrap(),
        "ContainerdErofsPlan must be byte-for-byte deterministic"
    );

    // 1. Read-only virtio-blk attachments (`erofs-0`..`erofs-2`, `/dev/vdb`..`/dev/vdd`).
    assert_eq!(plan.virtio_blk_attachments.len(), 3);
    for (idx, att) in plan.virtio_blk_attachments.iter().enumerate() {
        assert_eq!(att.id, format!("erofs-{idx}"));
        assert!(att.read_only);
        assert_eq!(att.guest_device, virtio_blk_device_path(idx + 1));
    }
    assert_eq!(plan.virtio_blk_attachments[0].guest_device, "/dev/vdb");
    assert_eq!(plan.virtio_blk_attachments[1].guest_device, "/dev/vdc");
    assert_eq!(plan.virtio_blk_attachments[2].guest_device, "/dev/vdd");
    assert_eq!(plan.virtio_blk_attachments[0].path, l0.blob_path);
    assert_eq!(plan.virtio_blk_attachments[2].path, l2.blob_path);

    // 2. Guest EROFS mounts (base -> top) with colon-free `/run/hack-erofs/<layer_id>`.
    assert_eq!(plan.guest_erofs_mounts.len(), 3);
    for m in &plan.guest_erofs_mounts {
        assert_eq!(m.fs_type, "erofs");
        assert_eq!(m.options, vec!["ro"]);
        assert!(m.mount_point.starts_with("/run/hack-erofs/"));
        assert!(!m.mount_point.contains(':'));
        assert!(matches!(m.source, ErofsMountSource::BlockDevice { .. }));
    }

    // 3. OverlayFS lowerdirs MUST be topmost-first (exact reverse of guest_erofs_mounts).
    let expected_lowerdirs: Vec<String> = plan
        .guest_erofs_mounts
        .iter()
        .rev()
        .map(|m| m.mount_point.clone())
        .collect();
    assert_eq!(plan.overlayfs_mount.lowerdirs, expected_lowerdirs);
    assert_eq!(
        plan.overlayfs_mount.upperdir,
        "/storage/overlay/ctr-web-01/upper"
    );
    assert_eq!(
        plan.overlayfs_mount.workdir,
        "/storage/overlay/ctr-web-01/work"
    );
    assert_eq!(
        plan.overlayfs_mount.merged_dir,
        "/storage/overlay/ctr-web-01/merged"
    );
    assert_eq!(
        plan.overlayfs_mount.mount_options,
        format!(
            "lowerdir={},upperdir=/storage/overlay/ctr-web-01/upper,workdir=/storage/overlay/ctr-web-01/work",
            expected_lowerdirs.join(":")
        )
    );

    // 4. OCI 1.1 `config.json` for `crun`.
    assert_eq!(plan.oci_spec.oci_version, OCI_RUNTIME_SPEC_VERSION);
    assert_eq!(plan.oci_spec.root.path, plan.overlayfs_mount.merged_dir);
    assert_eq!(plan.oci_spec.process.user.uid, DEFAULT_NON_ROOT_UID);
    assert_eq!(plan.oci_spec.process.user.gid, DEFAULT_NON_ROOT_GID);
    assert!(plan.oci_spec.process.no_new_privileges);
    assert!(plan.oci_spec.process.capabilities.effective.is_empty());
    assert!(plan.oci_spec.process.capabilities.bounding.is_empty());
    assert_eq!(
        plan.oci_spec.process.args,
        vec!["/usr/bin/node", "/app/server.js", "--port=3000"]
    );
    assert_eq!(plan.oci_spec.process.cwd, "/app");
    assert!(
        plan.oci_spec
            .process
            .env
            .contains(&"NODE_ENV=production".to_owned())
    );
    assert!(plan.oci_spec.process.env.contains(&"PORT=3000".to_owned()));
    assert!(
        plan.oci_spec
            .process
            .env
            .iter()
            .any(|e| e.starts_with("PATH="))
    );
    assert!(
        plan.oci_spec
            .mounts
            .iter()
            .any(|m| m.destination == "/app/src" && m.options.contains(&"ro".to_owned()))
    );
    let resources = plan
        .oci_spec
        .linux
        .resources
        .as_ref()
        .expect("cgroup resources");
    assert_eq!(resources.memory.as_ref().unwrap().limit, 512 * 1024 * 1024);
    assert_eq!(resources.cpu.as_ref().unwrap().quota, 200_000);

    // JSON round-trip of `config.json`.
    let config_json = plan.oci_spec.to_json_pretty().unwrap();
    let reparsed: OciRuntimeSpec = serde_json::from_str(&config_json).unwrap();
    assert_eq!(reparsed, plan.oci_spec);

    // Deterministic crun commands.
    assert_eq!(
        plan.crun_create_argv(),
        vec![
            "crun",
            "create",
            "--bundle",
            "/run/hack-containers/ctr-web-01",
            "ctr-web-01"
        ]
    );
    assert_eq!(plan.crun_start_argv(), vec!["crun", "start", "ctr-web-01"]);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn containerd_erofs_plan_enforces_kernel_page_size_compatibility_and_fscache_mode() {
    let root = temp_store_dir("containerd-plan-compat");
    let store = ErofsLayerStore::open(&root).unwrap();
    let tar_bytes = build_layer_tar(&[("bin/hello", b"hi")]);

    let res_4k = store
        .ingest_layer_stream(
            &tar_bytes[..],
            &IngestLayerRequest::with_block_size("img:4k", ErofsBlockSize::Kib4),
        )
        .unwrap();
    let res_16k = store
        .ingest_layer_stream(
            &tar_bytes[..],
            &IngestLayerRequest::with_block_size("img:16k", ErofsBlockSize::Kib16),
        )
        .unwrap();

    let runtime = MockContainerRuntime::containerd_erofs();
    let dig_4k = ImageDigest::parse(sha256_digest(b"img-4k")).unwrap();
    let dig_16k = ImageDigest::parse(sha256_digest(b"img-16k")).unwrap();

    let prep_4k = runtime
        .prepare_image(&ImageLayerSpec {
            image_ref: "hack/test:4k".to_owned(),
            image_digest: dig_4k.clone(),
            platform: "linux/arm64".to_owned(),
            layers: vec![ErofsLayerInput {
                diff_id: res_4k.record.diff_id.clone(),
                compressed_digest: res_4k.record.compressed_digest.clone(),
                erofs_path: res_4k.blob_path.clone(),
                erofs_sha256: res_4k.record.erofs_sha256.clone(),
                erofs_bytes: res_4k.record.erofs_bytes,
            }],
        })
        .unwrap();
    let prep_16k = runtime
        .prepare_image(&ImageLayerSpec {
            image_ref: "hack/test:16k".to_owned(),
            image_digest: dig_16k.clone(),
            platform: "linux/arm64".to_owned(),
            layers: vec![ErofsLayerInput {
                diff_id: res_16k.record.diff_id.clone(),
                compressed_digest: res_16k.record.compressed_digest.clone(),
                erofs_path: res_16k.blob_path.clone(),
                erofs_sha256: res_16k.record.erofs_sha256.clone(),
                erofs_bytes: res_16k.record.erofs_bytes,
            }],
        })
        .unwrap();

    let ctr_id = ContainerId::new("ctr-compat").unwrap();
    let make_spec = |digest: ImageDigest| ContainerSpec {
        name: "compat".to_owned(),
        image_digest: digest,
        command: vec!["/bin/hello".to_owned()],
        args: vec![],
        env: BTreeMap::new(),
        working_dir: None,
        mounts: vec![],
        labels: BTreeMap::new(),
        memory_limit_bytes: None,
        cpu_quota_micros: None,
    };

    // 1. 16 KiB layer on 4 KiB guest kernel MUST be rejected cleanly!
    let err = ContainerdErofsPlan::plan_verified(
        &prep_16k,
        &ctr_id,
        &make_spec(dig_16k.clone()),
        &ContainerdPlanOptions::guest_4k(),
    )
    .expect_err("16 KiB EROFS must fail on 4 KiB guest kernel");
    assert!(
        matches!(err, RuntimeError::InvalidSpec { ref detail } if detail.contains("block_size <= PAGE_SIZE")),
        "unexpected error: {err}"
    );

    // 2. 4 KiB layer on 16 KiB guest kernel MUST succeed (block_size <= PAGE_SIZE).
    ContainerdErofsPlan::plan_verified(
        &prep_4k,
        &ctr_id,
        &make_spec(dig_4k.clone()),
        &ContainerdPlanOptions::guest_16k(),
    )
    .expect("4 KiB EROFS must be allowed on 16 KiB guest kernel");

    // 3. 16 KiB layer on 16 KiB guest kernel with Fscache mode.
    let fscache_opts = ContainerdPlanOptions {
        mount_mode: ErofsMountMode::Fscache {
            fsid_prefix: "hack-".to_owned(),
        },
        ..ContainerdPlanOptions::guest_16k()
    };
    let fscache_plan = ContainerdErofsPlan::plan_verified(
        &prep_16k,
        &ctr_id,
        &make_spec(dig_16k.clone()),
        &fscache_opts,
    )
    .expect("16k fscache plan");
    assert!(fscache_plan.virtio_blk_attachments.is_empty());
    assert_eq!(fscache_plan.guest_erofs_mounts.len(), 1);
    match &fscache_plan.guest_erofs_mounts[0].source {
        ErofsMountSource::Fscache { fsid } => assert!(fsid.starts_with("hack-")),
        other => panic!("expected fscache mount source, got {other:?}"),
    }
    assert!(
        fscache_plan.guest_erofs_mounts[0]
            .options
            .iter()
            .any(|o| o.starts_with("fsid=hack-"))
    );

    // 4. Validation bounds: bad container_id (`:`), relative mount target, bad rlimit, > MAX_PLAN_LAYERS.
    let bad_ctr_id = ContainerId::new("bad:id").unwrap();
    assert!(
        ContainerdErofsPlan::plan(
            &prep_4k,
            &bad_ctr_id,
            &make_spec(dig_4k.clone()),
            &ContainerdPlanOptions::guest_4k()
        )
        .is_err()
    );

    let mut bad_mount_spec = make_spec(dig_4k.clone());
    bad_mount_spec.mounts.push(MountSpec {
        source: PathBuf::from("/workspace"),
        target: "relative/path".to_owned(),
        read_only: true,
    });
    assert!(
        ContainerdErofsPlan::plan(
            &prep_4k,
            &ctr_id,
            &bad_mount_spec,
            &ContainerdPlanOptions::guest_4k()
        )
        .is_err()
    );

    let mut bad_rlimit_opts = ContainerdPlanOptions::guest_4k();
    bad_rlimit_opts.rlimits = vec![OciRlimit {
        rlimit_type: "RLIMIT_NOFILE".to_owned(),
        hard: 100,
        soft: 200,
    }];
    assert!(
        ContainerdErofsPlan::plan(
            &prep_4k,
            &ctr_id,
            &make_spec(dig_4k.clone()),
            &bad_rlimit_opts
        )
        .is_err()
    );

    let mut too_many_layers = prep_4k.clone();
    too_many_layers.erofs_layers = vec![res_4k.blob_path.clone(); MAX_PLAN_LAYERS + 1];
    assert!(
        ContainerdErofsPlan::plan(
            &too_many_layers,
            &ctr_id,
            &make_spec(dig_4k),
            &ContainerdPlanOptions::guest_4k()
        )
        .is_err()
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn warm_cache_hit_verifies_compressed_stream_digest_and_length_before_attaching_ref() {
    let root = temp_store_dir("b31-warm-cache-verify");
    let store = ErofsLayerStore::open(&root).expect("open store");

    let tar = build_layer_tar(&[("etc/app.conf", b"mode=prod\n")]);
    let diff_id = sha256_digest(&tar);
    let gz = gzip_compress(&tar);
    let comp_digest = sha256_digest(&gz);
    let comp_len = gz.len() as u64;

    // 1. Cold ingest populates the warm cache.
    let mut cold_req = IngestLayerRequest::new("owner:initial");
    cold_req.compression = LayerCompression::Gzip;
    cold_req.expected_diff_id = Some(diff_id.clone());
    cold_req.expected_compressed_digest = Some(comp_digest.clone());
    cold_req.expected_compressed_bytes = Some(comp_len);
    let first = store
        .ingest_layer_stream(&gz[..], &cold_req)
        .expect("cold ingest");
    assert!(!first.deduplicated);

    // 2. Warm-cache hit with a SAME-LENGTH corrupted compressed blob MUST fail with DigestMismatch
    //    and MUST NOT attach the caller's owner_ref.
    let mut corrupted = gz.clone();
    corrupted[0] ^= 0xFF;
    assert_eq!(corrupted.len(), gz.len());

    let mut bad_req = IngestLayerRequest::new("owner:corrupt");
    bad_req.compression = LayerCompression::Gzip;
    bad_req.expected_diff_id = Some(diff_id.clone());
    bad_req.expected_compressed_digest = Some(comp_digest.clone());
    bad_req.expected_compressed_bytes = Some(comp_len);
    let err = store
        .ingest_layer_stream(&corrupted[..], &bad_req)
        .expect_err("corrupted warm-cache compressed stream must fail");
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
    let (rec_after_corrupt, _) = store.get_layer(&diff_id).unwrap().unwrap();
    assert!(
        !rec_after_corrupt.refs.contains("owner:corrupt"),
        "corrupted warm-cache call must NOT attach owner ref"
    );

    // 3. Warm-cache hit with mismatched expected_compressed_bytes MUST fail and NOT attach ref.
    let mut bad_len_req = IngestLayerRequest::new("owner:badlen");
    bad_len_req.compression = LayerCompression::Gzip;
    bad_len_req.expected_diff_id = Some(diff_id.clone());
    bad_len_req.expected_compressed_digest = Some(comp_digest.clone());
    bad_len_req.expected_compressed_bytes = Some(comp_len + 1);
    let err = store
        .ingest_layer_stream(&gz[..], &bad_len_req)
        .expect_err("length mismatch on warm-cache hit must fail");
    assert!(
        matches!(err, StoreError::InvalidManifest { .. }),
        "unexpected error: {err}"
    );
    let (rec_after_len, _) = store.get_layer(&diff_id).unwrap().unwrap();
    assert!(!rec_after_len.refs.contains("owner:badlen"));

    // 4. Valid warm-cache hit streams and verifies digest + length, deduplicates cleanly,
    //    and attaches the new owner_ref without rebuilding EROFS.
    let mut valid_req = IngestLayerRequest::new("owner:verified");
    valid_req.compression = LayerCompression::Gzip;
    valid_req.expected_diff_id = Some(diff_id.clone());
    valid_req.expected_compressed_digest = Some(comp_digest);
    valid_req.expected_compressed_bytes = Some(comp_len);
    let second = store
        .ingest_layer_stream(&gz[..], &valid_req)
        .expect("verified warm-cache hit");
    assert!(second.deduplicated);
    assert_eq!(second.blob_path, first.blob_path);
    let (rec_after_valid, _) = store.get_layer(&diff_id).unwrap().unwrap();
    assert!(rec_after_valid.refs.contains("owner:initial"));
    assert!(rec_after_valid.refs.contains("owner:verified"));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn multi_handle_concurrent_updates_preserve_all_layers_refs_and_images() {
    let root = temp_store_dir("b32-multi-handle-locking");
    let setup_store = ErofsLayerStore::open(&root).expect("open setup store");

    // Seed one shared layer that all 8 handles will concurrently attach refs to.
    let shared_tar = build_layer_tar(&[("shared.txt", b"shared-content")]);
    let shared_diff_id = sha256_digest(&shared_tar);
    let mut seed_req = IngestLayerRequest::new("owner:seed");
    seed_req.compression = LayerCompression::Plain;
    setup_store
        .ingest_layer_stream(&shared_tar[..], &seed_req)
        .expect("seed shared layer");

    let workers = 8usize;
    let mut handles = Vec::with_capacity(workers);
    for worker_id in 0..workers {
        let root_clone = root.clone();
        let shared_id = shared_diff_id.clone();
        handles.push(std::thread::spawn(move || {
            // Each worker opens its OWN independent ErofsLayerStore handle to test cross-handle
            // interprocess file locking on index.json.
            let store = ErofsLayerStore::open(&root_clone).expect("open worker store");
            let owner = format!("owner:worker-{worker_id}");
            let unique_tar = build_layer_tar(&[(
                &format!("worker-{worker_id}.txt"),
                format!("payload-{worker_id}").as_bytes(),
            )]);
            let mut worker_req = IngestLayerRequest::new(&owner);
            worker_req.compression = LayerCompression::Plain;
            let res = store
                .ingest_layer_stream(&unique_tar[..], &worker_req)
                .expect("ingest unique layer");

            store
                .add_ref(&shared_id, &owner)
                .expect("add ref to shared layer");

            store
                .record_image(OciImageRecord {
                    image_ref: format!("ghcr.io/hack/concurrent:{worker_id}"),
                    block_size: ErofsBlockSize::Kib16,
                    layer_diff_ids: vec![shared_id, res.record.diff_id.clone()],
                    manifest_digest: None,
                    config_digest: None,
                    platform: Some("linux/arm64".to_owned()),
                    defaults: None,
                    created_unix_s: 1_700_000_000 + worker_id as u64,
                })
                .expect("record worker image");

            res.record.diff_id
        }));
    }

    let mut unique_diff_ids = Vec::with_capacity(workers);
    for handle in handles {
        unique_diff_ids.push(handle.join().expect("worker thread panicked"));
    }

    // Re-open fresh handle and verify zero lost updates across layers, refs, and images.
    let verifier = ErofsLayerStore::open(&root).expect("open verifier store");
    let layers = verifier.list_layers().expect("list layers");
    assert_eq!(
        layers.len(),
        1 + workers,
        "all unique + shared layers present"
    );

    let (shared_rec, _) = verifier.get_layer(&shared_diff_id).unwrap().unwrap();
    assert_eq!(
        shared_rec.refs.len(),
        1 + workers,
        "all concurrent add_ref calls must survive without lost updates"
    );
    for (worker_id, expected_diff_id) in unique_diff_ids.iter().enumerate() {
        assert!(
            shared_rec
                .refs
                .contains(&format!("owner:worker-{worker_id}"))
        );
        let img = verifier
            .get_image(
                &format!("ghcr.io/hack/concurrent:{worker_id}"),
                ErofsBlockSize::Kib16,
            )
            .expect("get image")
            .expect("image record must not be lost");
        assert_eq!(&img.layer_diff_ids[1], expected_diff_id);
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn gc_preserves_locked_active_staging_temp_files_and_sweeps_unlocked_orphans() {
    let root = temp_store_dir("b32-gc-staging-lock");
    let _store = ErofsLayerStore::open(&root).expect("open store");
    let tmp_dir = root.join("tmp");

    // Create an active staging temp file holding an exclusive OS file lock.
    let active_staging = tmp_dir.join("active-writer.tmp");
    let active_file = File::create(&active_staging).expect("create active staging");
    active_file.lock().expect("lock active staging file");

    // Create an abandoned orphan temp file with no holder lock.
    let orphan_staging = tmp_dir.join("abandoned-writer.tmp");
    fs::write(&orphan_staging, b"stale partial blob").expect("write orphan staging");

    // Run GC from a second independent store handle (simulating another process).
    let gc_store = ErofsLayerStore::open(&root).expect("open gc store");
    let report = gc_store.gc_unreferenced().expect("gc run");

    assert!(
        active_staging.exists(),
        "GC must NOT unlink a live locked staging file"
    );
    assert!(
        !orphan_staging.exists(),
        "GC must sweep unlocked orphan temp files"
    );
    assert_eq!(report.removed_orphan_temps, 1);

    // Once the writer finishes and releases its lock, a subsequent GC can sweep it if abandoned.
    active_file.unlock().expect("unlock active staging file");
    drop(active_file);
    let report2 = gc_store.gc_unreferenced().expect("second gc run");
    assert!(!active_staging.exists());
    assert_eq!(report2.removed_orphan_temps, 1);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn gc_preserves_afsc_sibling_while_parent_staging_file_is_locked_across_handles() {
    let root = temp_store_dir("gc-afsc-parent-lock");
    let _writer_store = ErofsLayerStore::open(&root).expect("open writer store");
    let gc_store = ErofsLayerStore::open(&root).expect("open independent gc store");
    let tmp_dir = root.join("tmp");

    // Writer handle holds an exclusive flock on the parent staging file while macOS APFS
    // compression (`ditto`) writes an unlocked `<staging>.afsc` sibling file.
    let parent_staging = tmp_dir.join("stage-4k-live.erofs.tmp");
    let afsc_sibling = tmp_dir.join("stage-4k-live.erofs.tmp.afsc");
    let parent_file = File::create(&parent_staging).expect("create parent staging");
    parent_file.lock().expect("lock parent staging");
    fs::write(&afsc_sibling, b"in-flight-apfs-compressed-stream").expect("write afsc sibling");

    let live_gc = gc_store.gc_unreferenced().expect("gc while parent locked");
    assert_eq!(
        live_gc.removed_orphan_temps, 0,
        "independent GC handle must not sweep live .afsc sibling while parent staging is locked"
    );
    assert!(parent_staging.exists());
    assert!(afsc_sibling.exists());

    // After a writer crash releases the parent lock, GC sweeps both the parent and orphaned .afsc.
    parent_file.unlock().expect("unlock parent staging");
    drop(parent_file);
    let post_crash_gc = gc_store.gc_unreferenced().expect("gc after lock release");
    assert_eq!(post_crash_gc.removed_orphan_temps, 2);
    assert!(!parent_staging.exists());
    assert!(!afsc_sibling.exists());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn store_rejects_gzip_and_zstd_decompression_bombs_at_decoded_tar_ceiling() {
    let root = temp_store_dir("b35-decompression-bomb");
    let store = ErofsLayerStore::open(&root).expect("open store");

    // Build a 1 MiB zero-filled tar-like payload that compresses down to a few KiB.
    let mut bomb_tar = build_layer_tar(&[("zero.bin", &vec![0u8; 512 * 1024])]);
    bomb_tar.extend(std::iter::repeat_n(0u8, 512 * 1024));
    let gz_bomb = gzip_compress(&bomb_tar);
    let zstd_bomb = zstd_compress(&bomb_tar);
    assert!(
        gz_bomb.len() < 16 * 1024,
        "gzip bomb should be tiny on wire"
    );
    assert!(
        zstd_bomb.len() < 16 * 1024,
        "zstd bomb should be tiny on wire"
    );

    let tight_limits = ErofsBuildLimits {
        max_decoded_tar_bytes: 64 * 1024,
        ..ErofsBuildLimits::default()
    };

    let mut gz_req = IngestLayerRequest::new("owner:gz-bomb");
    gz_req.compression = LayerCompression::Gzip;
    gz_req.build_options.limits = tight_limits.clone();
    let gz_err = store
        .ingest_layer_stream(&gz_bomb[..], &gz_req)
        .expect_err("gzip decompression bomb must be rejected");
    assert!(
        matches!(
            gz_err,
            StoreError::LimitExceeded {
                limit: "max_decoded_tar_bytes",
                ..
            }
        ),
        "unexpected gzip bomb error: {gz_err}"
    );

    let mut zstd_req = IngestLayerRequest::new("owner:zstd-bomb");
    zstd_req.compression = LayerCompression::Zstd;
    zstd_req.build_options.limits = tight_limits;
    let zstd_err = store
        .ingest_layer_stream(&zstd_bomb[..], &zstd_req)
        .expect_err("zstd decompression bomb must be rejected");
    assert!(
        matches!(
            zstd_err,
            StoreError::LimitExceeded {
                limit: "max_decoded_tar_bytes",
                ..
            }
        ),
        "unexpected zstd bomb error: {zstd_err}"
    );

    // No layers or orphaned staging artifacts should remain.
    assert!(store.list_layers().unwrap().is_empty());

    let _ = fs::remove_dir_all(&root);
}
