use hack_image_store::{
    EROFS_BLKSZBITS_4K, EROFS_BLKSZBITS_16K, EROFS_BLOCK_SIZE, EROFS_BLOCK_SIZE_4K,
    EROFS_BLOCK_SIZE_16K, EROFS_FEATURE_COMPAT_SB_CHKSUM, EROFS_SUPER_MAGIC_V1, EROFS_SUPER_OFFSET,
    ErofsBlockSize, ErofsBuildLimits, ErofsBuildOptions, ErofsReadLimits, ErofsStreamWriter,
    ErofsTreeBuilder, StoreError, WhiteoutMode, build_erofs_from_tar_reader, erofs_crc32c,
    list_erofs_dir, list_erofs_dir_with_limits, read_erofs_file, read_erofs_file_with_limits,
    sanitize_tar_path, verify_erofs_header, verify_erofs_header_with_block_size,
    verify_erofs_image, verify_erofs_image_with_limits,
};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_test_dir(name: &str) -> PathBuf {
    let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "hack-image-store-erofs-{name}-{}-{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn build_tar_bytes(configure: impl FnOnce(&mut tar::Builder<Vec<u8>>)) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    configure(&mut builder);
    builder.into_inner().expect("finish tar")
}

fn append_regular_file(builder: &mut tar::Builder<Vec<u8>>, path: &str, data: &[u8], mode: u32) {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_size(data.len() as u64);
    header.set_mode(mode);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(1_700_000_000);
    header.set_cksum();
    builder
        .append_data(&mut header, path, data)
        .expect("append regular file");
}

#[test]
fn crc32c_matches_rfc3720_standard_test_vector() {
    // RFC 3720 / iSCSI standard Castagnoli CRC32C for ASCII "123456789" is 0xE3069283
    // (with final bitwise inversion). Linux kernel `crc32c(~0, ...)` omits the final XOR.
    let raw = erofs_crc32c(0xFFFF_FFFF, b"123456789");
    assert_eq!(raw ^ 0xFFFF_FFFF, 0xE306_9283);
    assert_eq!(raw, !0xE306_9283);
}

#[test]
fn tree_builder_creates_valid_16k_erofs_and_roundtrips_all_entry_types() {
    let dir = temp_test_dir("tree-roundtrip");
    let img = dir.join("layer.erofs");

    let large_payload: Vec<u8> = (0..(EROFS_BLOCK_SIZE * 3 + 123))
        .map(|i| ((i * 31 + 7) & 0xFF) as u8)
        .collect();
    let exact_block_payload = vec![0xABu8; EROFS_BLOCK_SIZE];

    let mut tree = ErofsTreeBuilder::new();
    tree.add_dir("etc", 0o755, 0, 0)
        .unwrap()
        .add_file("etc/hosts", b"127.0.0.1 localhost\n".to_vec(), 0o644, 0, 0)
        .unwrap()
        .add_file("empty.txt", Vec::new(), 0o644, 0, 0)
        .unwrap()
        .add_file("exact16k.bin", exact_block_payload.clone(), 0o644, 0, 0)
        .unwrap()
        .add_file(
            "usr/share/large.bin",
            large_payload.clone(),
            0o644,
            100_000,
            100_000,
        )
        .unwrap()
        .add_symlink("usr/bin/sh", "/bin/busybox", 0, 0)
        .unwrap()
        .add_whiteout("etc/old.conf")
        .unwrap()
        .mark_opaque_dir("var/cache")
        .unwrap();

    let report = tree
        .write_to_path(&img, &ErofsBuildOptions::default())
        .expect("build EROFS image");
    assert_eq!(report.image_bytes % (EROFS_BLOCK_SIZE as u64), 0);
    assert_eq!(
        report.image_bytes,
        u64::from(report.blocks) * (EROFS_BLOCK_SIZE as u64)
    );

    let summary = verify_erofs_image(&img).expect("verify EROFS image");
    assert_eq!(summary.block_size, EROFS_BLOCK_SIZE as u32);
    assert_eq!(summary.blocks, report.blocks);
    assert_eq!(summary.inos, report.inos);
    assert_eq!(
        summary.feature_compat & EROFS_FEATURE_COMPAT_SB_CHKSUM,
        EROFS_FEATURE_COMPAT_SB_CHKSUM
    );
    assert_eq!(summary.regular_files, 4);
    assert_eq!(summary.symlinks, 1);
    assert_eq!(summary.whiteouts, 1);
    assert_eq!(summary.opaque_dirs, 1);
    assert_eq!(
        summary.total_file_bytes,
        (b"127.0.0.1 localhost\n".len() + exact_block_payload.len() + large_payload.len()) as u64
    );

    // Verify exact byte-for-byte reads through the EROFS reader.
    assert_eq!(
        read_erofs_file(&img, "etc/hosts").unwrap(),
        b"127.0.0.1 localhost\n"
    );
    assert_eq!(read_erofs_file(&img, "empty.txt").unwrap(), b"");
    assert_eq!(
        read_erofs_file(&img, "exact16k.bin").unwrap(),
        exact_block_payload
    );
    assert_eq!(
        read_erofs_file(&img, "usr/share/large.bin").unwrap(),
        large_payload
    );
    assert_eq!(
        read_erofs_file(&img, "usr/bin/sh").unwrap(),
        b"/bin/busybox"
    );

    // Verify sorted directory entries including '.' and '..'.
    let root_entries = list_erofs_dir(&img, "").unwrap();
    let names: Vec<&str> = root_entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(
        names,
        vec![".", "..", "empty.txt", "etc", "exact16k.bin", "usr", "var"]
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn multi_block_directory_with_over_600_entries_verifies_cleanly() {
    let dir = temp_test_dir("multiblock-dir");
    let img = dir.join("many.erofs");

    let mut tree = ErofsTreeBuilder::new();
    // 650 entries * (12 + 32) bytes = ~28.6 KiB -> forces at least 2 16 KiB directory blocks.
    for i in 0..650u32 {
        let name = format!("many/entry_file_with_long_name_{i:04}.txt");
        tree.add_file(&name, format!("v{i}").into_bytes(), 0o644, 0, 0)
            .unwrap();
    }

    tree.write_to_path(&img, &ErofsBuildOptions::default())
        .expect("build multi-block dir image");
    let summary = verify_erofs_image(&img).expect("verify multi-block dir image");
    assert_eq!(summary.regular_files, 650);
    assert_eq!(summary.directories, 2); // root + "many"

    let entries = list_erofs_dir(&img, "many").unwrap();
    assert_eq!(entries.len(), 652); // 650 files + '.' + '..'
    assert_eq!(
        read_erofs_file(&img, "many/entry_file_with_long_name_0649.txt").unwrap(),
        b"v649"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tar_whiteouts_and_hardlinks_build_deterministically() {
    let dir = temp_test_dir("tar-whiteout-det");
    let img_a = dir.join("a.erofs");
    let img_b = dir.join("b.erofs");
    let img_preserve = dir.join("preserve.erofs");

    let tar_bytes = build_tar_bytes(|b| {
        append_regular_file(b, "app/bin/server", b"ELF-mock-binary-payload", 0o755);
        // Hardlink to app/bin/server
        let mut hlink = tar::Header::new_gnu();
        hlink.set_entry_type(tar::EntryType::Link);
        hlink.set_size(0);
        hlink.set_mode(0o755);
        hlink.set_cksum();
        b.append_link(&mut hlink, "app/bin/server-alias", "app/bin/server")
            .unwrap();
        // OCI whiteouts
        append_regular_file(b, "app/.wh.obsolete", b"", 0o644);
        append_regular_file(b, "app/cache/.wh..wh..opq", b"", 0o644);
        append_regular_file(b, "app/cache/fresh.dat", b"fresh", 0o644);
    });

    build_erofs_from_tar_reader(&tar_bytes[..], &img_a, &ErofsBuildOptions::default())
        .expect("build image A");
    build_erofs_from_tar_reader(&tar_bytes[..], &img_b, &ErofsBuildOptions::default())
        .expect("build image B");

    let bytes_a = fs::read(&img_a).unwrap();
    let bytes_b = fs::read(&img_b).unwrap();
    assert_eq!(
        bytes_a, bytes_b,
        "EROFS output must be deterministic byte-for-byte"
    );

    let summary = verify_erofs_image(&img_a).expect("verify overlayfs whiteout image");
    assert_eq!(summary.whiteouts, 1);
    assert_eq!(summary.opaque_dirs, 1);
    // Hardlink shares the exact same inode as app/bin/server!
    assert_eq!(
        read_erofs_file(&img_a, "app/bin/server-alias").unwrap(),
        b"ELF-mock-binary-payload"
    );
    let bin_entries = list_erofs_dir(&img_a, "app/bin").unwrap();
    let server_nid = bin_entries.iter().find(|e| e.name == "server").unwrap().nid;
    let alias_nid = bin_entries
        .iter()
        .find(|e| e.name == "server-alias")
        .unwrap()
        .nid;
    assert_eq!(server_nid, alias_nid);

    // Also verify PreserveOci whiteout mode keeps `.wh.*` entries verbatim.
    let preserve_opts = ErofsBuildOptions {
        whiteout_mode: WhiteoutMode::PreserveOci,
        ..ErofsBuildOptions::default()
    };
    build_erofs_from_tar_reader(&tar_bytes[..], &img_preserve, &preserve_opts)
        .expect("build preserve-oci image");
    let preserve_summary = verify_erofs_image(&img_preserve).unwrap();
    assert_eq!(preserve_summary.whiteouts, 0);
    assert_eq!(preserve_summary.opaque_dirs, 0);
    assert_eq!(
        read_erofs_file(&img_preserve, "app/.wh.obsolete").unwrap(),
        b""
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tree_builder_determinism_is_independent_of_insertion_order() {
    let dir = temp_test_dir("order-indep");
    let img1 = dir.join("1.erofs");
    let img2 = dir.join("2.erofs");

    let mut t1 = ErofsTreeBuilder::new();
    t1.add_file("z/file.txt", b"zeta".to_vec(), 0o644, 0, 0)
        .unwrap()
        .add_file("a/file.txt", b"alpha".to_vec(), 0o644, 0, 0)
        .unwrap()
        .add_symlink("m/link", "../a/file.txt", 0, 0)
        .unwrap();

    let mut t2 = ErofsTreeBuilder::new();
    t2.add_symlink("m/link", "../a/file.txt", 0, 0)
        .unwrap()
        .add_file("a/file.txt", b"alpha".to_vec(), 0o644, 0, 0)
        .unwrap()
        .add_file("z/file.txt", b"zeta".to_vec(), 0o644, 0, 0)
        .unwrap();

    t1.write_to_path(&img1, &ErofsBuildOptions::default())
        .unwrap();
    t2.write_to_path(&img2, &ErofsBuildOptions::default())
        .unwrap();

    let h1 = Sha256::digest(fs::read(&img1).unwrap());
    let h2 = Sha256::digest(fs::read(&img2).unwrap());
    assert_eq!(h1, h2);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn strict_tar_path_sanitization_and_limits_reject_untrusted_inputs() {
    let limits = ErofsBuildLimits::default();
    assert!(matches!(
        sanitize_tar_path("../etc/passwd", &limits),
        Err(StoreError::UnsafeTarPath { .. })
    ));
    assert!(matches!(
        sanitize_tar_path("a/b/../../escape", &limits),
        Err(StoreError::UnsafeTarPath { .. })
    ));
    assert!(matches!(
        sanitize_tar_path("/etc/shadow", &limits),
        Err(StoreError::UnsafeTarPath { .. })
    ));
    assert!(matches!(
        sanitize_tar_path("foo\0bar", &limits),
        Err(StoreError::UnsafeTarPath { .. })
    ));
    assert_eq!(
        sanitize_tar_path("./usr//local/./bin/app", &limits).unwrap(),
        vec!["usr", "local", "bin", "app"]
    );

    // Verify entry count and total size limits trigger on tar build.
    let dir = temp_test_dir("limits");
    let out = dir.join("out.erofs");
    let tar_bytes = build_tar_bytes(|b| {
        append_regular_file(b, "a.bin", &[1u8; 2048], 0o644);
        append_regular_file(b, "b.bin", &[2u8; 2048], 0o644);
    });
    let tiny_limits = ErofsBuildOptions {
        limits: ErofsBuildLimits {
            max_total_unpacked_bytes: 3000,
            ..ErofsBuildLimits::default()
        },
        ..ErofsBuildOptions::default()
    };
    let err = build_erofs_from_tar_reader(&tar_bytes[..], &out, &tiny_limits).unwrap_err();
    assert!(matches!(
        err,
        StoreError::LimitExceeded {
            limit: "max_total_unpacked_bytes",
            ..
        }
    ));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn verifier_detects_superblock_corruption_and_misalignment() {
    let dir = temp_test_dir("corruption");
    let img = dir.join("valid.erofs");

    let mut tree = ErofsTreeBuilder::new();
    tree.add_file("hello.txt", b"world".to_vec(), 0o644, 0, 0)
        .unwrap();
    tree.write_to_path(&img, &ErofsBuildOptions::default())
        .unwrap();

    // Baseline passes both fast header check and full verify.
    let hdr = verify_erofs_header(&img).unwrap();
    assert_eq!(hdr.block_size, EROFS_BLOCK_SIZE as u32);
    verify_erofs_image(&img).unwrap();

    // 1. Flip a byte inside superblock volume_name -> CRC32C checksum mismatch.
    let bad_crc = dir.join("bad_crc.erofs");
    fs::copy(&img, &bad_crc).unwrap();
    {
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&bad_crc)
            .unwrap();
        f.seek(SeekFrom::Start((EROFS_SUPER_OFFSET + 64) as u64))
            .unwrap();
        f.write_all(&[0xFF]).unwrap();
    }
    let err = verify_erofs_image(&bad_crc).unwrap_err();
    assert!(err.to_string().contains("CRC32C mismatch"), "got: {err}");

    // 2. Corrupt magic.
    let bad_magic = dir.join("bad_magic.erofs");
    fs::copy(&img, &bad_magic).unwrap();
    {
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&bad_magic)
            .unwrap();
        f.seek(SeekFrom::Start(EROFS_SUPER_OFFSET as u64)).unwrap();
        f.write_all(&(EROFS_SUPER_MAGIC_V1 ^ 1).to_le_bytes())
            .unwrap();
    }
    let err = verify_erofs_header(&bad_magic).unwrap_err();
    assert!(err.to_string().contains("unexpected magic"), "got: {err}");

    // 3. Unaligned size (append 100 bytes).
    let unaligned = dir.join("unaligned.erofs");
    fs::copy(&img, &unaligned).unwrap();
    {
        let mut f = OpenOptions::new().append(true).open(&unaligned).unwrap();
        f.write_all(&[0u8; 100]).unwrap();
    }
    let err = verify_erofs_header(&unaligned).unwrap_err();
    assert!(
        err.to_string().contains("not a multiple of 16 KiB"),
        "got: {err}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn erofs_block_size_parsing_and_guest_page_size_compatibility() {
    assert_eq!(
        "4k".parse::<ErofsBlockSize>().unwrap(),
        ErofsBlockSize::Kib4
    );
    assert_eq!(
        "4K".parse::<ErofsBlockSize>().unwrap(),
        ErofsBlockSize::Kib4
    );
    assert_eq!(
        "4kib".parse::<ErofsBlockSize>().unwrap(),
        ErofsBlockSize::Kib4
    );
    assert_eq!(
        "4096".parse::<ErofsBlockSize>().unwrap(),
        ErofsBlockSize::Kib4
    );
    assert_eq!(
        "16k".parse::<ErofsBlockSize>().unwrap(),
        ErofsBlockSize::Kib16
    );
    assert_eq!(
        "16KiB".parse::<ErofsBlockSize>().unwrap(),
        ErofsBlockSize::Kib16
    );
    assert_eq!(
        "16384".parse::<ErofsBlockSize>().unwrap(),
        ErofsBlockSize::Kib16
    );
    assert!("8k".parse::<ErofsBlockSize>().is_err());
    assert!("0".parse::<ErofsBlockSize>().is_err());

    assert_eq!(
        ErofsBlockSize::from_blkszbits(EROFS_BLKSZBITS_4K),
        Some(ErofsBlockSize::Kib4)
    );
    assert_eq!(
        ErofsBlockSize::from_blkszbits(EROFS_BLKSZBITS_16K),
        Some(ErofsBlockSize::Kib16)
    );
    assert_eq!(ErofsBlockSize::from_blkszbits(13), None);

    assert_eq!(
        ErofsBlockSize::from_bytes(EROFS_BLOCK_SIZE_4K as u32),
        Some(ErofsBlockSize::Kib4)
    );
    assert_eq!(
        ErofsBlockSize::from_bytes(EROFS_BLOCK_SIZE_16K as u32),
        Some(ErofsBlockSize::Kib16)
    );
    assert_eq!(ErofsBlockSize::from_bytes(8192), None);

    // Linux erofs requires block_size <= guest PAGE_SIZE.
    assert!(ErofsBlockSize::Kib4.is_compatible_with_guest_page_size(ErofsBlockSize::Kib4));
    assert!(!ErofsBlockSize::Kib16.is_compatible_with_guest_page_size(ErofsBlockSize::Kib4));
    assert!(ErofsBlockSize::Kib4.is_compatible_with_guest_page_size(ErofsBlockSize::Kib16));
    assert!(ErofsBlockSize::Kib16.is_compatible_with_guest_page_size(ErofsBlockSize::Kib16));
}

#[test]
fn tree_builder_creates_valid_4k_erofs_and_roundtrips_all_entry_types() {
    let dir = temp_test_dir("tree-roundtrip-4k");
    let img = dir.join("layer.4k.erofs");

    let large_payload: Vec<u8> = (0..(EROFS_BLOCK_SIZE_4K * 3 + 123))
        .map(|i| ((i * 29 + 11) & 0xFF) as u8)
        .collect();
    let exact_block_payload = vec![0xCDu8; EROFS_BLOCK_SIZE_4K];

    let mut tree = ErofsTreeBuilder::new();
    tree.add_dir("etc", 0o755, 0, 0)
        .unwrap()
        .add_file("etc/hosts", b"127.0.0.1 localhost\n".to_vec(), 0o644, 0, 0)
        .unwrap()
        .add_file("empty.txt", Vec::new(), 0o644, 0, 0)
        .unwrap()
        .add_file("exact4k.bin", exact_block_payload.clone(), 0o644, 0, 0)
        .unwrap()
        .add_file(
            "usr/share/large.bin",
            large_payload.clone(),
            0o644,
            100_000,
            100_000,
        )
        .unwrap()
        .add_symlink("usr/bin/sh", "/bin/busybox", 0, 0)
        .unwrap()
        .add_whiteout("etc/old.conf")
        .unwrap()
        .mark_opaque_dir("var/cache")
        .unwrap();

    let opts_4k = ErofsBuildOptions {
        block_size: ErofsBlockSize::Kib4,
        ..ErofsBuildOptions::default()
    };
    let report = tree
        .write_to_path(&img, &opts_4k)
        .expect("build 4 KiB EROFS image");
    assert_eq!(report.block_size, ErofsBlockSize::Kib4);
    assert_eq!(report.image_bytes % (EROFS_BLOCK_SIZE_4K as u64), 0);
    assert_eq!(
        report.image_bytes,
        u64::from(report.blocks) * (EROFS_BLOCK_SIZE_4K as u64)
    );

    // Check raw superblock blkszbits == 12 at offset 1024 + 12.
    let raw = fs::read(&img).unwrap();
    assert_eq!(raw[EROFS_SUPER_OFFSET + 12], EROFS_BLKSZBITS_4K);

    // Verify expected-block-size checks accept 4k and reject 16k.
    let hdr_4k =
        verify_erofs_header_with_block_size(&img, ErofsBlockSize::Kib4).expect("4k header check");
    assert_eq!(hdr_4k.block_size, EROFS_BLOCK_SIZE_4K as u32);
    assert_eq!(hdr_4k.block_size_enum(), Some(ErofsBlockSize::Kib4));

    let mismatch = verify_erofs_header_with_block_size(&img, ErofsBlockSize::Kib16)
        .expect_err("16k check must reject 4k image");
    assert!(
        mismatch.to_string().contains("unexpected EROFS block size"),
        "got: {mismatch}"
    );

    let summary = verify_erofs_image(&img).expect("verify 4 KiB EROFS image");
    assert_eq!(summary.block_size, EROFS_BLOCK_SIZE_4K as u32);
    assert_eq!(summary.block_size_enum(), Some(ErofsBlockSize::Kib4));
    assert_eq!(summary.blocks, report.blocks);
    assert_eq!(summary.inos, report.inos);
    assert_eq!(summary.regular_files, 4);
    assert_eq!(summary.symlinks, 1);
    assert_eq!(summary.whiteouts, 1);
    assert_eq!(summary.opaque_dirs, 1);
    assert_eq!(
        summary.total_file_bytes,
        (b"127.0.0.1 localhost\n".len() + exact_block_payload.len() + large_payload.len()) as u64
    );

    assert_eq!(
        read_erofs_file(&img, "etc/hosts").unwrap(),
        b"127.0.0.1 localhost\n"
    );
    assert_eq!(read_erofs_file(&img, "empty.txt").unwrap(), b"");
    assert_eq!(
        read_erofs_file(&img, "exact4k.bin").unwrap(),
        exact_block_payload
    );
    assert_eq!(
        read_erofs_file(&img, "usr/share/large.bin").unwrap(),
        large_payload
    );
    assert_eq!(
        read_erofs_file(&img, "usr/bin/sh").unwrap(),
        b"/bin/busybox"
    );

    let root_entries = list_erofs_dir(&img, "").unwrap();
    let names: Vec<&str> = root_entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(
        names,
        vec![".", "..", "empty.txt", "etc", "exact4k.bin", "usr", "var"]
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn multi_block_directory_4k_with_200_entries_verifies_cleanly() {
    let dir = temp_test_dir("multiblock-dir-4k");
    let img = dir.join("many.4k.erofs");

    let mut tree = ErofsTreeBuilder::new();
    // 200 entries * (12 + 32) bytes = ~8.8 KiB -> forces 3 separate 4 KiB directory blocks.
    for i in 0..200u32 {
        let name = format!("many/entry_file_with_long_name_{i:04}.txt");
        tree.add_file(&name, format!("v{i}").into_bytes(), 0o644, 0, 0)
            .unwrap();
    }

    let opts = ErofsBuildOptions {
        block_size: ErofsBlockSize::Kib4,
        ..ErofsBuildOptions::default()
    };
    tree.write_to_path(&img, &opts)
        .expect("build 4 KiB multi-block dir image");
    let summary = verify_erofs_image(&img).expect("verify 4 KiB multi-block dir image");
    assert_eq!(summary.block_size, EROFS_BLOCK_SIZE_4K as u32);
    assert_eq!(summary.regular_files, 200);
    assert_eq!(summary.directories, 2);

    let entries = list_erofs_dir(&img, "many").unwrap();
    assert_eq!(entries.len(), 202); // 200 files + '.' + '..'
    assert_eq!(
        read_erofs_file(&img, "many/entry_file_with_long_name_0199.txt").unwrap(),
        b"v199"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tar_whiteouts_hardlinks_and_determinism_in_4k_mode() {
    let dir = temp_test_dir("tar-whiteout-4k");
    let img_4k_a = dir.join("a.4k.erofs");
    let img_4k_b = dir.join("b.4k.erofs");
    let img_16k = dir.join("a.16k.erofs");
    let img_preserve = dir.join("preserve.4k.erofs");

    let tar_bytes = build_tar_bytes(|b| {
        append_regular_file(b, "app/bin/server", b"ELF-mock-binary-payload-4k", 0o755);
        let mut hlink = tar::Header::new_gnu();
        hlink.set_entry_type(tar::EntryType::Link);
        hlink.set_size(0);
        hlink.set_mode(0o755);
        hlink.set_cksum();
        b.append_link(&mut hlink, "app/bin/server-alias", "app/bin/server")
            .unwrap();
        append_regular_file(b, "app/.wh.obsolete", b"", 0o644);
        append_regular_file(b, "app/cache/.wh..wh..opq", b"", 0o644);
        append_regular_file(b, "app/cache/fresh.dat", b"fresh-4k", 0o644);
    });

    let opts_4k = ErofsBuildOptions {
        block_size: ErofsBlockSize::Kib4,
        ..ErofsBuildOptions::default()
    };
    build_erofs_from_tar_reader(&tar_bytes[..], &img_4k_a, &opts_4k).expect("build 4k A");
    build_erofs_from_tar_reader(&tar_bytes[..], &img_4k_b, &opts_4k).expect("build 4k B");
    build_erofs_from_tar_reader(&tar_bytes[..], &img_16k, &ErofsBuildOptions::default())
        .expect("build 16k");

    let bytes_4k_a = fs::read(&img_4k_a).unwrap();
    let bytes_4k_b = fs::read(&img_4k_b).unwrap();
    let bytes_16k = fs::read(&img_16k).unwrap();
    assert_eq!(bytes_4k_a, bytes_4k_b, "4 KiB EROFS must be deterministic");
    assert_ne!(
        bytes_4k_a, bytes_16k,
        "4 KiB and 16 KiB images for same tar must differ"
    );

    let summary = verify_erofs_image(&img_4k_a).expect("verify 4k whiteout image");
    assert_eq!(summary.block_size, EROFS_BLOCK_SIZE_4K as u32);
    assert_eq!(summary.whiteouts, 1);
    assert_eq!(summary.opaque_dirs, 1);
    assert_eq!(
        read_erofs_file(&img_4k_a, "app/bin/server-alias").unwrap(),
        b"ELF-mock-binary-payload-4k"
    );
    let bin_entries = list_erofs_dir(&img_4k_a, "app/bin").unwrap();
    let server_nid = bin_entries.iter().find(|e| e.name == "server").unwrap().nid;
    let alias_nid = bin_entries
        .iter()
        .find(|e| e.name == "server-alias")
        .unwrap()
        .nid;
    assert_eq!(server_nid, alias_nid);

    let preserve_opts = ErofsBuildOptions {
        block_size: ErofsBlockSize::Kib4,
        whiteout_mode: WhiteoutMode::PreserveOci,
        ..ErofsBuildOptions::default()
    };
    build_erofs_from_tar_reader(&tar_bytes[..], &img_preserve, &preserve_opts)
        .expect("build 4k preserve-oci");
    let preserve_summary = verify_erofs_image(&img_preserve).unwrap();
    assert_eq!(preserve_summary.whiteouts, 0);
    assert_eq!(preserve_summary.opaque_dirs, 0);
    assert_eq!(
        read_erofs_file(&img_preserve, "app/.wh.obsolete").unwrap(),
        b""
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn verifier_detects_4k_superblock_corruption_and_misalignment() {
    let dir = temp_test_dir("corruption-4k");
    let img = dir.join("valid.4k.erofs");

    let mut tree = ErofsTreeBuilder::new();
    tree.add_file("hello.txt", b"world-4k".to_vec(), 0o644, 0, 0)
        .unwrap();
    let opts_4k = ErofsBuildOptions {
        block_size: ErofsBlockSize::Kib4,
        ..ErofsBuildOptions::default()
    };
    tree.write_to_path(&img, &opts_4k).unwrap();

    // 1. Flip byte at end of 4 KiB block 0 (offset 4095, inside CRC32C coverage 1024..4096).
    let bad_crc = dir.join("bad_crc.4k.erofs");
    fs::copy(&img, &bad_crc).unwrap();
    {
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&bad_crc)
            .unwrap();
        f.seek(SeekFrom::Start((EROFS_BLOCK_SIZE_4K - 1) as u64))
            .unwrap();
        f.write_all(&[0x01]).unwrap();
    }
    let err = verify_erofs_image(&bad_crc).unwrap_err();
    assert!(err.to_string().contains("CRC32C mismatch"), "got: {err}");

    // 2. Unaligned size (append 100 bytes).
    let unaligned = dir.join("unaligned.4k.erofs");
    fs::copy(&img, &unaligned).unwrap();
    {
        let mut f = OpenOptions::new().append(true).open(&unaligned).unwrap();
        f.write_all(&[0u8; 100]).unwrap();
    }
    let err = verify_erofs_header(&unaligned).unwrap_err();
    assert!(
        err.to_string().contains("not a multiple of 4 KiB"),
        "got: {err}"
    );

    // 3. Unsupported blkszbits (13 = 8 KiB).
    let bad_blksz = dir.join("bad_blksz.erofs");
    fs::copy(&img, &bad_blksz).unwrap();
    {
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&bad_blksz)
            .unwrap();
        f.seek(SeekFrom::Start((EROFS_SUPER_OFFSET + 12) as u64))
            .unwrap();
        f.write_all(&[13u8]).unwrap();
    }
    let err = verify_erofs_header(&bad_blksz).unwrap_err();
    assert!(
        err.to_string().contains("unexpected blkszbits"),
        "got: {err}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn whiteout_resolution_is_order_independent_for_same_layer_replacements() {
    let dir = temp_test_dir("whiteout-order");
    let img_before = dir.join("wh-before.erofs");
    let img_after = dir.join("wh-after.erofs");

    // Case A: `.wh.<name>` appears BEFORE the same-layer replacement.
    let tar_before = build_tar_bytes(|b| {
        append_regular_file(b, "app/.wh.foo", b"", 0o644);
        append_regular_file(b, "app/foo", b"replacement-before", 0o644);
        append_regular_file(b, "app/.wh.sub", b"", 0o644);
        append_regular_file(b, "app/sub/keep.txt", b"sub-kept", 0o644);
        append_regular_file(b, "app/opq/.wh..wh..opq", b"", 0o644);
        append_regular_file(b, "app/opq/a.txt", b"a", 0o644);
        append_regular_file(b, "app/opq/b.txt", b"b", 0o644);
        append_regular_file(b, "app/.wh.gone", b"", 0o644);
    });

    // Case B: `.wh.<name>` appears AFTER the same-layer replacement, and `.wh..wh..opq`
    // appears BETWEEN sibling entries in the same directory.
    let tar_after = build_tar_bytes(|b| {
        append_regular_file(b, "app/foo", b"replacement-after", 0o644);
        append_regular_file(b, "app/.wh.foo", b"", 0o644);
        append_regular_file(b, "app/sub/keep.txt", b"sub-kept", 0o644);
        append_regular_file(b, "app/.wh.sub", b"", 0o644);
        append_regular_file(b, "app/opq/a.txt", b"a", 0o644);
        append_regular_file(b, "app/opq/.wh..wh..opq", b"", 0o644);
        append_regular_file(b, "app/opq/b.txt", b"b", 0o644);
        append_regular_file(b, "app/.wh.gone", b"", 0o644);
    });

    let opts = ErofsBuildOptions::default();
    build_erofs_from_tar_reader(&tar_before[..], &img_before, &opts).expect("build before");
    build_erofs_from_tar_reader(&tar_after[..], &img_after, &opts).expect("build after");

    for (img, expected_foo) in [
        (&img_before, b"replacement-before".as_slice()),
        (&img_after, b"replacement-after".as_slice()),
    ] {
        let summary = verify_erofs_image(img).expect("verify whiteout image");
        // Only `.wh.gone` becomes a 0/0 char device whiteout.
        assert_eq!(summary.whiteouts, 1, "only unmatched whiteout remains");
        // Both `app/sub` (replaced dir with `.wh.sub`) and `app/opq` (`.wh..wh..opq`) are opaque.
        assert_eq!(summary.opaque_dirs, 2, "replaced dir + explicit opaque dir");

        assert_eq!(read_erofs_file(img, "app/foo").unwrap(), expected_foo);
        assert_eq!(
            read_erofs_file(img, "app/sub/keep.txt").unwrap(),
            b"sub-kept"
        );
        assert_eq!(read_erofs_file(img, "app/opq/a.txt").unwrap(), b"a");
        assert_eq!(read_erofs_file(img, "app/opq/b.txt").unwrap(), b"b");

        let app_entries = list_erofs_dir(img, "app").unwrap();
        let gone = app_entries
            .iter()
            .find(|e| e.name == "gone")
            .expect("unmatched whiteout present as char dev `gone`");
        assert_eq!(gone.file_type, 3, "whiteout must be EROFS_FT_CHRDEV");
        assert!(
            !app_entries.iter().any(|e| e.name.starts_with(".wh.")),
            "no raw .wh.* names should leak in Overlayfs mode"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

fn append_raw_tar_entry(out: &mut Vec<u8>, entry_type: tar::EntryType, name: &str, payload: &[u8]) {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(entry_type);
    header.set_size(payload.len() as u64);
    header.set_mode(0o644);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(0);
    header.set_path(name).expect("set tar path");
    header.set_cksum();
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(payload);
    let rem = payload.len() % 512;
    if rem != 0 {
        out.extend(std::iter::repeat_n(0u8, 512 - rem));
    }
}

#[test]
fn tar_ingestion_enforces_extension_implicit_dir_symlink_output_and_decoded_stream_limits() {
    let dir = temp_test_dir("limits-hardening");

    // 1. Oversized PAX XHeader rejected BEFORE allocation.
    let mut pax_tar = Vec::new();
    let pax_payload = vec![b'a'; 2048];
    append_raw_tar_entry(
        &mut pax_tar,
        tar::EntryType::XHeader,
        "PaxHeaders/foo",
        &pax_payload,
    );
    pax_tar.extend(std::iter::repeat_n(0u8, 1024));
    let pax_opts = ErofsBuildOptions {
        limits: ErofsBuildLimits {
            max_extension_bytes: 512,
            ..ErofsBuildLimits::default()
        },
        ..ErofsBuildOptions::default()
    };
    let err = build_erofs_from_tar_reader(&pax_tar[..], &dir.join("pax.erofs"), &pax_opts)
        .expect_err("oversized PAX extension must be rejected");
    assert!(
        matches!(
            err,
            StoreError::LimitExceeded {
                limit: "max_extension_bytes",
                ..
            }
        ),
        "unexpected error: {err}"
    );

    // 2. Oversized GNU GNULongName rejected BEFORE allocation.
    let mut gnu_tar = Vec::new();
    let gnu_payload = vec![b'x'; 2048];
    append_raw_tar_entry(
        &mut gnu_tar,
        tar::EntryType::GNULongName,
        "././@LongLink",
        &gnu_payload,
    );
    gnu_tar.extend(std::iter::repeat_n(0u8, 1024));
    let err = build_erofs_from_tar_reader(&gnu_tar[..], &dir.join("gnu.erofs"), &pax_opts)
        .expect_err("oversized GNU long name extension must be rejected");
    assert!(
        matches!(
            err,
            StoreError::LimitExceeded {
                limit: "max_extension_bytes",
                ..
            }
        ),
        "unexpected error: {err}"
    );

    // 3. Implicit parent directories count toward `max_entries`.
    let deep_tar = build_tar_bytes(|b| {
        append_regular_file(b, "a/b/c/d/e/file.txt", b"hi", 0o644);
    });
    let tight_entries_opts = ErofsBuildOptions {
        limits: ErofsBuildLimits {
            max_entries: 3,
            ..ErofsBuildLimits::default()
        },
        ..ErofsBuildOptions::default()
    };
    let err = build_erofs_from_tar_reader(
        &deep_tar[..],
        &dir.join("implicit-dirs.erofs"),
        &tight_entries_opts,
    )
    .expect_err("implicit parent dirs must count against max_entries");
    assert!(
        matches!(
            err,
            StoreError::LimitExceeded {
                limit: "max_entries",
                ..
            }
        ),
        "unexpected error: {err}"
    );

    // 4. Symlink payloads count against `max_total_unpacked_bytes` and padded output
    //    counts against `max_output_bytes`.
    let symlink_tar = build_tar_bytes(|b| {
        let target = "target/".repeat(20);
        for i in 0..4 {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Symlink);
            h.set_size(0);
            h.set_mode(0o777);
            h.set_uid(0);
            h.set_gid(0);
            h.set_mtime(0);
            h.set_cksum();
            b.append_link(&mut h, format!("link-{i}"), &target).unwrap();
        }
    });
    let tight_unpacked_opts = ErofsBuildOptions {
        limits: ErofsBuildLimits {
            max_total_unpacked_bytes: 200,
            ..ErofsBuildLimits::default()
        },
        ..ErofsBuildOptions::default()
    };
    let err = build_erofs_from_tar_reader(
        &symlink_tar[..],
        &dir.join("symlink-unpacked.erofs"),
        &tight_unpacked_opts,
    )
    .expect_err("symlink payloads must count against max_total_unpacked_bytes");
    assert!(
        matches!(
            err,
            StoreError::LimitExceeded {
                limit: "max_total_unpacked_bytes",
                ..
            }
        ),
        "unexpected error: {err}"
    );

    // Output budget includes block padding (each 16 KiB block-aligned image >= 32 KiB for 1 file).
    let single_file_tar = build_tar_bytes(|b| {
        append_regular_file(b, "f1.bin", &[0x5Au8; 1024], 0o644);
        append_regular_file(b, "f2.bin", &[0x5Au8; 1024], 0o644);
    });
    let tight_output_opts = ErofsBuildOptions {
        limits: ErofsBuildLimits {
            max_output_bytes: EROFS_BLOCK_SIZE_16K as u64,
            ..ErofsBuildLimits::default()
        },
        ..ErofsBuildOptions::default()
    };
    let err = build_erofs_from_tar_reader(
        &single_file_tar[..],
        &dir.join("output-budget.erofs"),
        &tight_output_opts,
    )
    .expect_err("EROFS output size beyond max_output_bytes must be rejected");
    assert!(
        matches!(
            err,
            StoreError::LimitExceeded {
                limit: "max_output_bytes",
                ..
            }
        ),
        "unexpected error: {err}"
    );

    // 5. Decoded tar stream byte bomb rejected before consuming unbounded trailing stream.
    let mut bomb_tar = build_tar_bytes(|b| {
        append_regular_file(b, "small.txt", b"ok", 0o644);
    });
    // Strip the 1024-byte EOF so the tar reader keeps scanning into a large non-EOF stream.
    bomb_tar.truncate(bomb_tar.len() - 1024);
    for i in 0..40 {
        let payload = [0u8; 2048];
        append_raw_tar_entry(
            &mut bomb_tar,
            tar::EntryType::Regular,
            &format!("pad-{i}.bin"),
            &payload,
        );
    }
    bomb_tar.extend(std::iter::repeat_n(0u8, 1024));
    let tight_stream_opts = ErofsBuildOptions {
        limits: ErofsBuildLimits {
            max_decoded_tar_bytes: 16 * 1024,
            ..ErofsBuildLimits::default()
        },
        ..ErofsBuildOptions::default()
    };
    let err = build_erofs_from_tar_reader(
        &bomb_tar[..],
        &dir.join("decoded-bomb.erofs"),
        &tight_stream_opts,
    )
    .expect_err("oversized decoded tar stream must be rejected");
    assert!(
        matches!(
            err,
            StoreError::LimitExceeded {
                limit: "max_decoded_tar_bytes",
                ..
            }
        ),
        "unexpected error: {err}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn erofs_readers_and_verifier_enforce_explicit_read_limits() {
    let dir = temp_test_dir("read-limits");
    let img = dir.join("bounded.erofs");

    let mut tree = ErofsTreeBuilder::new();
    tree.add_file("big.bin", vec![0x42u8; 16 * 1024], 0o644, 0, 0)
        .unwrap();
    for i in 0..10 {
        tree.add_file(
            &format!("many/file-{i:02}.txt"),
            format!("item-{i}").into_bytes(),
            0o644,
            0,
            0,
        )
        .unwrap();
    }
    tree.add_file("d1/d2/d3/d4/leaf.txt", b"deep".to_vec(), 0o644, 0, 0)
        .unwrap();
    tree.mark_opaque_dir("opaque").unwrap();
    tree.add_file("opaque/entry.txt", b"x".to_vec(), 0o644, 0, 0)
        .unwrap();
    tree.write_to_path(&img, &ErofsBuildOptions::default())
        .unwrap();

    // Baseline with default limits succeeds.
    verify_erofs_image(&img).expect("default limits verify");

    // 1. max_file_bytes enforced BEFORE allocating file payload.
    let err = read_erofs_file_with_limits(
        &img,
        "big.bin",
        &ErofsReadLimits {
            max_file_bytes: 4096,
            ..ErofsReadLimits::default()
        },
    )
    .expect_err("file exceeding max_file_bytes must fail");
    assert!(
        matches!(
            err,
            StoreError::LimitExceeded {
                limit: "max_file_bytes",
                ..
            }
        ),
        "unexpected error: {err}"
    );

    // 2. max_dir_entries enforced when listing directory.
    let err = list_erofs_dir_with_limits(
        &img,
        "many",
        &ErofsReadLimits {
            max_dir_entries: 5,
            ..ErofsReadLimits::default()
        },
    )
    .expect_err("dir exceeding max_dir_entries must fail");
    assert!(
        matches!(
            err,
            StoreError::LimitExceeded {
                limit: "max_dir_entries",
                ..
            }
        ),
        "unexpected error: {err}"
    );

    // 3. max_dir_bytes enforced when listing directory.
    let err = list_erofs_dir_with_limits(
        &img,
        "many",
        &ErofsReadLimits {
            max_dir_bytes: 64,
            ..ErofsReadLimits::default()
        },
    )
    .expect_err("dir exceeding max_dir_bytes must fail");
    assert!(
        matches!(
            err,
            StoreError::LimitExceeded {
                limit: "max_dir_bytes",
                ..
            }
        ),
        "unexpected error: {err}"
    );

    // 4. max_verify_inodes enforced during verification.
    let err = verify_erofs_image_with_limits(
        &img,
        &ErofsReadLimits {
            max_verify_inodes: 5,
            ..ErofsReadLimits::default()
        },
    )
    .expect_err("image exceeding max_verify_inodes must fail");
    assert!(
        matches!(
            err,
            StoreError::LimitExceeded {
                limit: "max_verify_inodes",
                ..
            }
        ),
        "unexpected error: {err}"
    );

    // 5. max_dir_depth enforced during verification.
    let err = verify_erofs_image_with_limits(
        &img,
        &ErofsReadLimits {
            max_dir_depth: 2,
            ..ErofsReadLimits::default()
        },
    )
    .expect_err("image exceeding max_dir_depth must fail");
    assert!(
        matches!(
            err,
            StoreError::LimitExceeded {
                limit: "max_dir_depth",
                ..
            }
        ),
        "unexpected error: {err}"
    );

    // 6. max_inline_xattr_bytes enforced before allocating inline xattr buffer.
    let err = verify_erofs_image_with_limits(
        &img,
        &ErofsReadLimits {
            max_inline_xattr_bytes: 16,
            ..ErofsReadLimits::default()
        },
    )
    .expect_err("opaque dir xattr exceeding max_inline_xattr_bytes must fail");
    assert!(
        matches!(
            err,
            StoreError::LimitExceeded {
                limit: "max_inline_xattr_bytes",
                ..
            }
        ),
        "unexpected error: {err}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn opaque_markers_discard_hidden_directory_metadata_in_either_order() {
    let dir = temp_test_dir("squash-implicit-parents");
    let lower = build_tar_bytes(|tar| {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Directory);
        header.set_mode(0o700);
        header.set_uid(501);
        header.set_gid(502);
        header.set_size(0);
        header.set_cksum();
        tar.append_data(&mut header, "tree/branch", &[][..])
            .unwrap();
        append_regular_file(tar, "tree/branch/old", b"hidden", 0o644);
    });
    for block_size in [ErofsBlockSize::Kib4, ErofsBlockSize::Kib16] {
        let build = |base: bool, marker: &str, first: bool| {
            let upper = build_tar_bytes(|tar| {
                if first {
                    append_regular_file(tar, marker, b"", 0o644);
                }
                append_regular_file(tar, "tree/branch/new", b"keep", 0o644);
                if !first && !marker.is_empty() {
                    append_regular_file(tar, marker, b"", 0o644);
                }
            });
            let path = dir.join("squashed.erofs");
            let file = OpenOptions::new()
                .create(true)
                .truncate(true)
                .read(true)
                .write(true)
                .open(&path)
                .unwrap();
            let opts = ErofsBuildOptions {
                block_size,
                ..Default::default()
            };
            let mut writer = ErofsStreamWriter::new(file, opts).unwrap();
            if base {
                writer.ingest_oci_layer_squashed(&lower[..]).unwrap();
            }
            writer.ingest_oci_layer_squashed(&upper[..]).unwrap();
            writer.finish(b"same seed").unwrap();
            verify_erofs_image(&path).unwrap();
            assert_eq!(read_erofs_file(&path, "tree/branch/new").unwrap(), b"keep");
            assert!(read_erofs_file(&path, "tree/branch/old").is_err());
            fs::read(&path).unwrap()
        };
        // A missing directory entry in the upper tar creates an implicit directory.
        // Its mode, uid and gid must match a clean build with no hidden lower tree.
        let expected = build(false, "", false);
        for marker in ["tree/.wh..wh..opq", "tree/.wh.branch", ".wh.tree"] {
            for first in [true, false] {
                let actual = build(true, marker, first);
                assert!(
                    actual == expected,
                    "{block_size:?}, {marker}, first={first}"
                );
            }
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn regular_archives_allow_write_only_output_after_replacing_a_file() {
    let dir = temp_test_dir("write-only-archive");
    let raw = build_tar_bytes(|tar| {
        append_regular_file(tar, "a", b"old", 0o644);
        append_regular_file(tar, "b", b"live", 0o644);
        append_regular_file(tar, "a", b"new", 0o644);
    });
    for block_size in [ErofsBlockSize::Kib4, ErofsBlockSize::Kib16] {
        let path = dir.join("single.erofs");
        let file = fs::File::create(&path).unwrap();
        let opts = ErofsBuildOptions {
            block_size,
            ..Default::default()
        };
        let mut writer = ErofsStreamWriter::new(file, opts).unwrap();
        writer.ingest_tar_archive(&raw[..]).unwrap();
        writer.finish(b"one layer").unwrap();
        verify_erofs_image(&path).unwrap();
        assert_eq!(read_erofs_file(&path, "a").unwrap(), b"new");
        assert_eq!(read_erofs_file(&path, "b").unwrap(), b"live");
    }
    fs::remove_dir_all(dir).unwrap();
}
