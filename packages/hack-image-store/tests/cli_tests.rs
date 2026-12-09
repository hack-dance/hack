use flate2::Compression;
use flate2::write::GzEncoder;
use hack_image_store::{
    ErofsBlockSize, ErofsLayerStore, LAYER_INDEX_SCHEMA_VERSION, OCI_IMAGE_CONFIG_MEDIA_TYPE,
    OCI_IMAGE_INDEX_MEDIA_TYPE, OCI_IMAGE_MANIFEST_MEDIA_TYPE, OCI_LAYER_TAR_GZIP_MEDIA_TYPE,
    OCI_LAYER_TAR_ZSTD_MEDIA_TYPE, format_sha256_digest,
};
use ruzstd::encoding::{CompressionLevel, compress_to_vec};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static CLI_TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn cli_bin() -> &'static str {
    env!("CARGO_BIN_EXE_hack-image-store")
}

fn temp_cli_dir(name: &str) -> PathBuf {
    let seq = CLI_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "hack-image-store-cli-{name}-{}-{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create cli temp dir");
    dir
}

fn build_fixture_tar(files: &[(&str, &[u8])]) -> Vec<u8> {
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

#[test]
fn cli_end_to_end_ingest_4k_and_16k_verify_inspect_and_gc() {
    let root = temp_cli_dir("e2e");
    let store_dir = root.join("store");
    let plain_tar_path = root.join("layer.tar");
    let gz_tar_path = root.join("layer.tar.gz");

    let tar_bytes = build_fixture_tar(&[
        ("etc/hello.txt", b"hello-cli\n"),
        ("etc/.wh.old", b""),
        ("usr/share/blob.bin", &[0x33u8; 6_000]),
    ]);
    fs::write(&plain_tar_path, &tar_bytes).unwrap();
    fs::write(&gz_tar_path, gzip_bytes(&tar_bytes)).unwrap();

    // 1. Ingest gzip tar as 4 KiB EROFS.
    let out_4k = Command::new(cli_bin())
        .args([
            "ingest",
            "--tar",
            gz_tar_path.to_str().unwrap(),
            "--store",
            store_dir.to_str().unwrap(),
            "--block-size",
            "4k",
            "--ref",
            "img:cli-4k",
            "--json",
        ])
        .output()
        .expect("run ingest 4k");
    assert!(
        out_4k.status.success(),
        "ingest 4k failed: {}",
        String::from_utf8_lossy(&out_4k.stderr)
    );
    let json_4k: Value = serde_json::from_slice(&out_4k.stdout).expect("parse ingest 4k JSON");
    assert_eq!(json_4k["block_size"], "4k");
    assert_eq!(json_4k["block_size_bytes"], 4096);
    assert_eq!(json_4k["deduplicated"], false);
    let path_4k = PathBuf::from(json_4k["erofs_path"].as_str().unwrap());
    let diff_id = json_4k["diff_id"].as_str().unwrap().to_owned();
    assert!(path_4k.to_string_lossy().ends_with(".4k.erofs"));
    assert!(path_4k.exists());

    // 2. Ingest plain tar of the exact same layer as 16 KiB EROFS (default block size).
    let out_16k = Command::new(cli_bin())
        .args([
            "ingest",
            "--tar",
            plain_tar_path.to_str().unwrap(),
            "--store",
            store_dir.to_str().unwrap(),
            "--ref",
            "img:cli-16k",
            "--json",
        ])
        .output()
        .expect("run ingest 16k");
    assert!(
        out_16k.status.success(),
        "ingest 16k failed: {}",
        String::from_utf8_lossy(&out_16k.stderr)
    );
    let json_16k: Value = serde_json::from_slice(&out_16k.stdout).expect("parse ingest 16k JSON");
    assert_eq!(json_16k["block_size"], "16k");
    assert_eq!(json_16k["block_size_bytes"], 16384);
    assert_eq!(json_16k["deduplicated"], false);
    assert_eq!(json_16k["diff_id"], diff_id);
    let path_16k = PathBuf::from(json_16k["erofs_path"].as_str().unwrap());
    assert!(path_16k.to_string_lossy().ends_with(".16k.erofs"));
    assert!(path_16k.exists());

    // 3. Re-ingesting 4k with a second ref must deduplicate.
    let out_4k_dup = Command::new(cli_bin())
        .args([
            "ingest",
            "--tar",
            plain_tar_path.to_str().unwrap(),
            "--store",
            store_dir.to_str().unwrap(),
            "--block-size=4k",
            "--ref=img:cli-4k-second",
            "--json",
        ])
        .output()
        .expect("run ingest 4k dedup");
    assert!(out_4k_dup.status.success());
    let json_4k_dup: Value = serde_json::from_slice(&out_4k_dup.stdout).unwrap();
    assert_eq!(json_4k_dup["deduplicated"], true);
    assert_eq!(json_4k_dup["refs"].as_array().unwrap().len(), 2);

    // 4. Verify both 4k and 16k images via CLI.
    let ver_4k = Command::new(cli_bin())
        .args(["verify", "--image", path_4k.to_str().unwrap(), "--json"])
        .output()
        .expect("run verify 4k");
    assert!(ver_4k.status.success());
    let v4: Value = serde_json::from_slice(&ver_4k.stdout).unwrap();
    assert_eq!(v4["valid"], true);
    assert_eq!(v4["block_size"], "4k");
    assert_eq!(v4["blkszbits"], 12);
    assert_eq!(v4["regular_files"], 2);
    assert_eq!(v4["whiteouts"], 1);

    let ver_16k = Command::new(cli_bin())
        .args(["verify", "--image", path_16k.to_str().unwrap(), "--json"])
        .output()
        .expect("run verify 16k");
    assert!(ver_16k.status.success());
    let v16: Value = serde_json::from_slice(&ver_16k.stdout).unwrap();
    assert_eq!(v16["valid"], true);
    assert_eq!(v16["block_size"], "16k");
    assert_eq!(v16["blkszbits"], 14);
    assert_eq!(v16["regular_files"], 2);
    assert_eq!(v16["whiteouts"], 1);

    // 5. Corrupt a copy of the 4k image and confirm CLI verify fails with exit 1.
    let corrupt_path = root.join("corrupt.4k.erofs");
    fs::copy(&path_4k, &corrupt_path).unwrap();
    {
        let mut perms = fs::metadata(&corrupt_path).unwrap().permissions();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            perms.set_mode(0o644);
            fs::set_permissions(&corrupt_path, perms).unwrap();
        }
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&corrupt_path)
            .unwrap();
        f.seek(SeekFrom::Start(1024 + 64)).unwrap();
        f.write_all(&[0xEE]).unwrap();
    }
    let bad_ver = Command::new(cli_bin())
        .args(["verify", "--image", corrupt_path.to_str().unwrap()])
        .output()
        .expect("run verify corrupt");
    assert_eq!(bad_ver.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&bad_ver.stderr).contains("CRC32C"),
        "stderr: {}",
        String::from_utf8_lossy(&bad_ver.stderr)
    );

    // 6. Inspect store (JSON + human) and confirm both 4k and 16k layers appear.
    let insp_out = Command::new(cli_bin())
        .args(["inspect", "--store", store_dir.to_str().unwrap(), "--json"])
        .output()
        .expect("run inspect json");
    assert!(insp_out.status.success());
    let insp: Value = serde_json::from_slice(&insp_out.stdout).unwrap();
    assert_eq!(insp["schema_version"], LAYER_INDEX_SCHEMA_VERSION);
    assert_eq!(insp["layer_count"], 2);
    assert_eq!(insp["layers_4k"], 1);
    assert_eq!(insp["layers_16k"], 1);

    let insp_human = Command::new(cli_bin())
        .args(["inspect", "--store", store_dir.to_str().unwrap()])
        .output()
        .expect("run inspect human");
    assert!(insp_human.status.success());
    let human_stdout = String::from_utf8_lossy(&insp_human.stdout);
    assert!(human_stdout.contains("layers=2 (4k=1 16k=1)"));

    // 7. Release 4k refs via library + plant an orphan blob, then run CLI `gc`.
    let store = ErofsLayerStore::open(&store_dir).unwrap();
    store
        .release_ref_with_block_size(&diff_id, ErofsBlockSize::Kib4, "img:cli-4k")
        .unwrap();
    store
        .release_ref_with_block_size(&diff_id, ErofsBlockSize::Kib4, "img:cli-4k-second")
        .unwrap();
    let orphan = store_dir
        .join("blobs")
        .join("sha256")
        .join(format!("{}.4k.erofs", "f".repeat(64)));
    fs::write(&orphan, vec![0u8; 4096]).unwrap();

    let gc_out = Command::new(cli_bin())
        .args(["gc", "--store", store_dir.to_str().unwrap(), "--json"])
        .output()
        .expect("run gc json");
    assert!(gc_out.status.success());
    let gc: Value = serde_json::from_slice(&gc_out.stdout).unwrap();
    assert_eq!(gc["removed_layer_keys"].as_array().unwrap().len(), 1);
    assert_eq!(gc["removed_orphan_blobs"], 1);
    assert!(!path_4k.exists());
    assert!(!orphan.exists());
    assert!(path_16k.exists());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cli_inspect_is_readonly_and_usage_errors_return_exit_code_2() {
    let root = temp_cli_dir("readonly-and-usage");
    let nonexistent_store = root.join("does-not-exist-yet");

    // Read-only `inspect` on a nonexistent directory must fail cleanly AND NOT create it.
    let missing = Command::new(cli_bin())
        .args([
            "inspect",
            "--store",
            nonexistent_store.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run inspect nonexistent");
    assert_eq!(missing.status.code(), Some(1));
    assert!(
        !nonexistent_store.exists(),
        "inspect must remain strictly read-only and never create missing directories"
    );

    // Read-only `inspect` on an empty existing directory must succeed without creating blobs/tmp/index.json.
    let empty_store = root.join("empty-store");
    fs::create_dir_all(&empty_store).unwrap();
    let insp = Command::new(cli_bin())
        .args([
            "inspect",
            "--store",
            empty_store.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run inspect empty");
    assert!(insp.status.success());
    assert!(!empty_store.join("blobs").exists());
    assert!(!empty_store.join("tmp").exists());
    assert!(!empty_store.join("index.json").exists());
    let parsed: Value = serde_json::from_slice(&insp.stdout).unwrap();
    assert_eq!(parsed["layer_count"], 0);

    // Usage errors must return exit code 2.
    let bad_sub = Command::new(cli_bin()).arg("nope").output().unwrap();
    assert_eq!(bad_sub.status.code(), Some(2));

    let bad_blksz = Command::new(cli_bin())
        .args([
            "ingest",
            "--tar",
            "x.tar",
            "--store",
            root.to_str().unwrap(),
            "--block-size",
            "8k",
        ])
        .output()
        .unwrap();
    assert_eq!(bad_blksz.status.code(), Some(2));

    let missing_flag = Command::new(cli_bin()).args(["verify"]).output().unwrap();
    assert_eq!(missing_flag.status.code(), Some(2));

    // Help and version succeed cleanly.
    let help = Command::new(cli_bin()).arg("--help").output().unwrap();
    assert!(help.status.success());
    let ver = Command::new(cli_bin())
        .args(["version", "--json"])
        .output()
        .unwrap();
    assert!(ver.status.success());
    let ver_json: Value = serde_json::from_slice(&ver.stdout).unwrap();
    assert_eq!(ver_json["name"], "hack-image-store");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cli_ingest_oci_parallel_multi_layer_and_dedup() {
    let root = temp_cli_dir("ingest-oci");
    let layout_dir = root.join("oci-layout");
    let blobs_dir = layout_dir.join("blobs").join("sha256");
    let store_dir = root.join("store");
    fs::create_dir_all(&blobs_dir).unwrap();

    let sha = |b: &[u8]| format_sha256_digest(&Sha256::digest(b));
    let hex = |d: &str| d.strip_prefix("sha256:").unwrap().to_owned();

    let tar0 = build_tar_fixture_cli(&[("etc/base.txt", b"base-layer\n")]);
    let tar1 = build_tar_fixture_cli(&[("app/main.js", b"console.log('hi');\n")]);
    let tar2 = build_tar_fixture_cli(&[("app/config.json", b"{\"ok\":true}\n")]);

    let diff0 = sha(&tar0);
    let diff1 = sha(&tar1);
    let diff2 = sha(&tar2);

    let gz0 = gzip_bytes(&tar0);
    let zst1 = compress_to_vec(tar1.as_slice(), CompressionLevel::Fastest);
    let gz2 = gzip_bytes(&tar2);

    let comp0 = sha(&gz0);
    let comp1 = sha(&zst1);
    let comp2 = sha(&gz2);

    fs::write(blobs_dir.join(hex(&comp0)), &gz0).unwrap();
    fs::write(blobs_dir.join(hex(&comp1)), &zst1).unwrap();
    fs::write(blobs_dir.join(hex(&comp2)), &gz2).unwrap();

    let cfg_bytes = serde_json::to_vec_pretty(&json!({
        "architecture": "arm64",
        "os": "linux",
        "config": {
            "Env": ["MODE=cli"],
            "Entrypoint": ["/usr/bin/node"],
            "Cmd": ["/app/main.js"],
            "WorkingDir": "/app",
            "User": "1000:1000"
        },
        "rootfs": {
            "type": "layers",
            "diff_ids": [diff0, diff1, diff2]
        }
    }))
    .unwrap();
    let cfg_digest = sha(&cfg_bytes);
    fs::write(blobs_dir.join(hex(&cfg_digest)), &cfg_bytes).unwrap();

    let manifest_bytes = serde_json::to_vec_pretty(&json!({
        "schemaVersion": 2,
        "mediaType": OCI_IMAGE_MANIFEST_MEDIA_TYPE,
        "config": {
            "mediaType": OCI_IMAGE_CONFIG_MEDIA_TYPE,
            "digest": cfg_digest,
            "size": cfg_bytes.len()
        },
        "layers": [
            { "mediaType": OCI_LAYER_TAR_GZIP_MEDIA_TYPE, "digest": comp0, "size": gz0.len() },
            { "mediaType": OCI_LAYER_TAR_ZSTD_MEDIA_TYPE, "digest": comp1, "size": zst1.len() },
            { "mediaType": OCI_LAYER_TAR_GZIP_MEDIA_TYPE, "digest": comp2, "size": gz2.len() }
        ]
    }))
    .unwrap();
    let manifest_digest = sha(&manifest_bytes);
    fs::write(blobs_dir.join(hex(&manifest_digest)), &manifest_bytes).unwrap();

    fs::write(
        layout_dir.join("oci-layout"),
        serde_json::to_vec_pretty(&json!({ "imageLayoutVersion": "1.0.0" })).unwrap(),
    )
    .unwrap();
    fs::write(
        layout_dir.join("index.json"),
        serde_json::to_vec_pretty(&json!({
            "schemaVersion": 2,
            "mediaType": OCI_IMAGE_INDEX_MEDIA_TYPE,
            "manifests": [{
                "mediaType": OCI_IMAGE_MANIFEST_MEDIA_TYPE,
                "digest": manifest_digest,
                "size": manifest_bytes.len(),
                "annotations": {
                    "org.opencontainers.image.ref.name": "ghcr.io/hack/cli-oci:v1"
                }
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    // 1. Run `hack-image-store ingest-oci` with 4k block size and --json.
    let out = Command::new(cli_bin())
        .args([
            "ingest-oci",
            "--layout",
            layout_dir.to_str().unwrap(),
            "--store",
            store_dir.to_str().unwrap(),
            "--block-size",
            "4k",
            "--ref",
            "img:cli-oci",
            "--platform",
            "linux/arm64",
            "--json",
        ])
        .output()
        .expect("run ingest-oci");
    assert!(
        out.status.success(),
        "ingest-oci failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: Value = serde_json::from_slice(&out.stdout).expect("parse ingest-oci JSON");
    assert_eq!(parsed["image_ref"], "ghcr.io/hack/cli-oci:v1");
    assert_eq!(parsed["manifest_digest"], manifest_digest);
    assert_eq!(parsed["platform"], "linux/arm64");
    assert_eq!(parsed["block_size"], "4k");
    assert_eq!(parsed["block_size_bytes"], 4096);
    assert_eq!(parsed["layer_count"], 3);
    assert_eq!(parsed["deduplicated_layers"], 0);
    assert_eq!(parsed["defaults"]["working_dir"], "/app");
    assert_eq!(parsed["defaults"]["user"], "1000:1000");
    assert_eq!(parsed["defaults"]["env"]["MODE"], "cli");
    assert_eq!(parsed["layers"][0]["diff_id"], diff0);
    assert_eq!(parsed["layers"][1]["diff_id"], diff1);
    assert_eq!(parsed["layers"][2]["diff_id"], diff2);

    // 2. Verify each emitted EROFS image via `hack-image-store verify`.
    for layer_path in parsed["erofs_layers"].as_array().unwrap() {
        let ver = Command::new(cli_bin())
            .args(["verify", "--image", layer_path.as_str().unwrap(), "--json"])
            .output()
            .expect("verify oci layer");
        assert!(ver.status.success());
        let ver_json: Value = serde_json::from_slice(&ver.stdout).unwrap();
        assert_eq!(ver_json["valid"], true);
        assert_eq!(ver_json["block_size"], "4k");
    }

    // 3. Re-run `ingest-oci` in human mode with a second ref -> all 3 layers deduplicate.
    let out_dup = Command::new(cli_bin())
        .args([
            "ingest-oci",
            "--layout",
            layout_dir.to_str().unwrap(),
            "--store",
            store_dir.to_str().unwrap(),
            "--block-size=4k",
            "--ref=img:cli-oci-2",
            "--platform=linux/arm64",
        ])
        .output()
        .expect("run ingest-oci dedup");
    assert!(out_dup.status.success());
    let human = String::from_utf8_lossy(&out_dup.stdout);
    assert!(human.contains("layers=3 deduplicated=3"), "stdout: {human}");

    // 4. Plan VMM rootfs directly from the ingested OCI image by both manifest ref and owner ref.
    for ref_name in ["ghcr.io/hack/cli-oci:v1", "img:cli-oci"] {
        let plan_out = Command::new(cli_bin())
            .args([
                "plan-vmm",
                "--store",
                store_dir.to_str().unwrap(),
                "--ref",
                ref_name,
                "--block-size",
                "4k",
                "--verify-full",
                "--json",
            ])
            .output()
            .expect("run plan-vmm after ingest-oci");
        assert!(
            plan_out.status.success(),
            "plan-vmm for '{ref_name}' failed: {}",
            String::from_utf8_lossy(&plan_out.stderr)
        );
        let plan: Value = serde_json::from_slice(&plan_out.stdout).expect("parse plan-vmm JSON");
        assert_eq!(plan["image_ref"], ref_name);
        assert_eq!(plan["block_size"], "4k");
        assert_eq!(plan["layer_count"], 3);
        assert_eq!(
            plan["erofs_devices"],
            json!(["/dev/vdc", "/dev/vdb", "/dev/vda"])
        );
        assert_eq!(plan["disks"][0]["id"], "layer-0");
        assert_eq!(plan["disks"][0]["diff_id"], diff0);
        assert_eq!(plan["disks"][1]["id"], "layer-1");
        assert_eq!(plan["disks"][1]["diff_id"], diff1);
        assert_eq!(plan["disks"][2]["id"], "layer-2");
        assert_eq!(plan["disks"][2]["diff_id"], diff2);
    }

    // 5. Missing required `--layout` returns usage exit code 2.
    let bad = Command::new(cli_bin())
        .args(["ingest-oci", "--store", store_dir.to_str().unwrap()])
        .output()
        .expect("run ingest-oci missing layout");
    assert_eq!(bad.status.code(), Some(2));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cli_plan_vmm_multi_tar_ref_lookup_and_fail_closed() {
    let root = temp_cli_dir("plan-vmm");
    let store_dir = root.join("store");

    let tar_base = build_fixture_tar(&[
        ("etc/app.conf", b"version=base\n"),
        ("etc/obsolete.conf", b"remove-me\n"),
        ("usr/share/base.txt", b"base-only\n"),
    ]);
    let tar_mid = build_fixture_tar(&[
        ("etc/app.conf", b"version=mid\n"),
        ("etc/.wh.obsolete.conf", b""),
        ("app/mid.txt", b"middle-layer\n"),
    ]);
    let tar_top = build_fixture_tar(&[
        ("etc/app.conf", b"version=top\n"),
        ("app/top.txt", b"top-layer\n"),
    ]);

    let base_path = root.join("00-base.tar.gz");
    let mid_path = root.join("01-mid.tar.zst");
    let top_path = root.join("02-top.tar");
    fs::write(&base_path, gzip_bytes(&tar_base)).unwrap();
    fs::write(
        &mid_path,
        compress_to_vec(tar_mid.as_slice(), CompressionLevel::Fastest),
    )
    .unwrap();
    fs::write(&top_path, &tar_top).unwrap();

    // 1. Direct multi-tar `plan-vmm --tar ... --ref app:multi --block-size 4k --verify-full --json`.
    let out = Command::new(cli_bin())
        .args([
            "plan-vmm",
            "--store",
            store_dir.to_str().unwrap(),
            "--tar",
            base_path.to_str().unwrap(),
            "--tar",
            mid_path.to_str().unwrap(),
            "--tar",
            top_path.to_str().unwrap(),
            "--ref",
            "app:multi",
            "--block-size",
            "4k",
            "--verify-full",
            "--json",
        ])
        .output()
        .expect("run plan-vmm multi-tar");
    assert!(
        out.status.success(),
        "plan-vmm multi-tar failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let plan: Value = serde_json::from_slice(&out.stdout).expect("parse multi-tar plan JSON");
    assert_eq!(plan["image_ref"], "app:multi");
    assert_eq!(plan["block_size"], "4k");
    assert_eq!(plan["block_size_bytes"], 4096);
    assert_eq!(plan["start_device_index"], 0);
    assert_eq!(plan["layer_count"], 3);
    assert_eq!(
        plan["erofs_devices"],
        json!(["/dev/vdc", "/dev/vdb", "/dev/vda"])
    );

    let disks = plan["disks"].as_array().unwrap();
    assert_eq!(disks.len(), 3);
    for (idx, dev) in ["/dev/vda", "/dev/vdb", "/dev/vdc"].iter().enumerate() {
        assert_eq!(disks[idx]["id"], format!("layer-{idx}"));
        assert_eq!(disks[idx]["format"], "raw");
        assert_eq!(disks[idx]["read_only"], true);
        assert_eq!(disks[idx]["guest_device"], *dev);
        assert_eq!(disks[idx]["oci_layer_index"], idx);
        let p = PathBuf::from(disks[idx]["path"].as_str().unwrap());
        assert!(p.is_absolute());
        assert!(p.exists());
        assert!(p.to_string_lossy().ends_with(".4k.erofs"));
    }

    let lower = plan["overlay_lowerdir_order"].as_array().unwrap();
    assert_eq!(lower.len(), 3);
    assert_eq!(lower[0]["lowerdir_index"], 0);
    assert_eq!(lower[0]["oci_layer_index"], 2);
    assert_eq!(lower[0]["disk_id"], "layer-2");
    assert_eq!(lower[0]["guest_device"], "/dev/vdc");
    assert_eq!(lower[2]["lowerdir_index"], 2);
    assert_eq!(lower[2]["oci_layer_index"], 0);
    assert_eq!(lower[2]["disk_id"], "layer-0");
    assert_eq!(lower[2]["guest_device"], "/dev/vda");

    // 2. Subsequent `plan-vmm --ref app:multi` without `--tar` produces the identical plan.
    let ref_out = Command::new(cli_bin())
        .args([
            "plan-vmm",
            "--store",
            store_dir.to_str().unwrap(),
            "--ref",
            "app:multi",
            "--block-size=4k",
            "--json",
        ])
        .output()
        .expect("run plan-vmm by ref");
    assert!(
        ref_out.status.success(),
        "plan-vmm by ref failed: {}",
        String::from_utf8_lossy(&ref_out.stderr)
    );
    let plan_by_ref: Value = serde_json::from_slice(&ref_out.stdout).expect("parse ref plan JSON");
    assert_eq!(plan_by_ref, plan);

    // 3. Offset `--start-device-index=3` shifts guest devices to /dev/vdd..vdf and reverses erofs_devices.
    let shifted_out = Command::new(cli_bin())
        .args([
            "plan-vmm",
            "--store",
            store_dir.to_str().unwrap(),
            "--ref",
            "app:multi",
            "--block-size",
            "4k",
            "--start-device-index",
            "3",
            "--json",
        ])
        .output()
        .expect("run plan-vmm shifted");
    assert!(shifted_out.status.success());
    let shifted: Value = serde_json::from_slice(&shifted_out.stdout).unwrap();
    assert_eq!(shifted["start_device_index"], 3);
    assert_eq!(
        shifted["erofs_devices"],
        json!(["/dev/vdf", "/dev/vde", "/dev/vdd"])
    );

    // 4. Human output mode prints topmost-first erofs_devices.
    let human_out = Command::new(cli_bin())
        .args([
            "plan-vmm",
            "--store",
            store_dir.to_str().unwrap(),
            "--ref",
            "app:multi",
            "--block-size",
            "4k",
        ])
        .output()
        .expect("run plan-vmm human");
    assert!(human_out.status.success());
    let human = String::from_utf8_lossy(&human_out.stdout);
    assert!(
        human.contains("erofs_devices=/dev/vdc,/dev/vdb,/dev/vda"),
        "human output: {human}"
    );

    // 5. Fail-closed: block-size mismatch (16k requested when only 4k exists).
    let wrong_bs = Command::new(cli_bin())
        .args([
            "plan-vmm",
            "--store",
            store_dir.to_str().unwrap(),
            "--ref",
            "app:multi",
            "--block-size",
            "16k",
        ])
        .output()
        .expect("run plan-vmm wrong block size");
    assert_eq!(wrong_bs.status.code(), Some(1));

    // 6. Fail-closed: unknown ref.
    let unknown_ref = Command::new(cli_bin())
        .args([
            "plan-vmm",
            "--store",
            store_dir.to_str().unwrap(),
            "--ref",
            "does-not-exist:v0",
            "--block-size",
            "4k",
        ])
        .output()
        .expect("run plan-vmm unknown ref");
    assert_eq!(unknown_ref.status.code(), Some(1));

    // 7. Fail-closed: nonexistent store dir must fail AND not create the directory.
    let missing_store = root.join("nonexistent-plan-store");
    let no_store = Command::new(cli_bin())
        .args([
            "plan-vmm",
            "--store",
            missing_store.to_str().unwrap(),
            "--ref",
            "app:multi",
        ])
        .output()
        .expect("run plan-vmm missing store");
    assert_eq!(no_store.status.code(), Some(1));
    assert!(!missing_store.exists());

    // 8. Fail-closed: >26 --tar layers rejected before ingestion.
    let mut too_many_args = vec![
        "plan-vmm".to_owned(),
        "--store".to_owned(),
        store_dir.to_str().unwrap().to_owned(),
        "--block-size".to_owned(),
        "4k".to_owned(),
    ];
    for _ in 0..27 {
        too_many_args.push("--tar".to_owned());
        too_many_args.push(top_path.to_str().unwrap().to_owned());
    }
    let too_many = Command::new(cli_bin())
        .args(&too_many_args)
        .output()
        .expect("run plan-vmm >26 layers");
    assert_eq!(too_many.status.code(), Some(1));

    // 9. Fail-closed: missing EROFS blob on disk fails closed.
    let mid_blob = PathBuf::from(disks[1]["path"].as_str().unwrap());
    fs::remove_file(&mid_blob).expect("remove middle EROFS blob");
    let missing_blob = Command::new(cli_bin())
        .args([
            "plan-vmm",
            "--store",
            store_dir.to_str().unwrap(),
            "--ref",
            "app:multi",
            "--block-size",
            "4k",
        ])
        .output()
        .expect("run plan-vmm missing blob");
    assert_eq!(missing_blob.status.code(), Some(1));

    let _ = fs::remove_dir_all(&root);
}

fn build_tar_fixture_cli(files: &[(&str, &[u8])]) -> Vec<u8> {
    build_fixture_tar(files)
}
