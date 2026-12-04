use flate2::Compression;
use flate2::write::GzEncoder;
use hack_image_store::{
    BuildSpec, ContainerRuntime, ContainerSpec, ContainerState, EROFS_BLOCK_SIZE, ErofsLayerInput,
    ErofsLayerStore, ExecResult, ExecSpec, ImageDigest, ImageLayerSpec, IngestLayerRequest,
    LayerCompression, MockContainerRuntime, RuntimeError, RuntimeKind, StoreError,
    format_sha256_digest, read_erofs_file, verify_erofs_image,
};
use ruzstd::encoding::{CompressionLevel, compress_to_vec};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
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
