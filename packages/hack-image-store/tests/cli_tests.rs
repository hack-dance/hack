use flate2::Compression;
use flate2::write::GzEncoder;
use hack_image_store::{ErofsBlockSize, ErofsLayerStore, LAYER_INDEX_SCHEMA_VERSION};
use serde_json::Value;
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
