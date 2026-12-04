use hack_image_store::{
    EROFS_BLKSZBITS_4K, EROFS_BLKSZBITS_16K, EROFS_BLOCK_SIZE, EROFS_BLOCK_SIZE_4K,
    EROFS_BLOCK_SIZE_16K, EROFS_FEATURE_COMPAT_SB_CHKSUM, EROFS_SUPER_MAGIC_V1, EROFS_SUPER_OFFSET,
    ErofsBlockSize, ErofsBuildLimits, ErofsBuildOptions, ErofsTreeBuilder, StoreError,
    WhiteoutMode, build_erofs_from_tar_reader, erofs_crc32c, list_erofs_dir, read_erofs_file,
    sanitize_tar_path, verify_erofs_header, verify_erofs_header_with_block_size,
    verify_erofs_image,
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
