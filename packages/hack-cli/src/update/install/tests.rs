use super::*;
use flate2::{Compression, write::GzEncoder};
use std::{io::Read, sync::atomic::Ordering};

pub(super) fn digest(bytes: &[u8]) -> String {
    archive::copy(&mut &*bytes, &mut io::sink(), &AtomicUsize::new(0)).unwrap()
}
fn package(files: &[(&str, &[u8])], links: bool) -> Vec<u8> {
    let mut archive = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    for (name, body) in files {
        let mut h = tar::Header::new_gnu();
        h.set_mode(0o755);
        h.set_size(body.len() as u64);
        if name.ends_with('/') {
            h.set_entry_type(tar::EntryType::Directory)
        }
        if links && name.ends_with("extra") {
            h.set_entry_type(tar::EntryType::Symlink);
            h.set_link_name("/target").unwrap()
        }
        h.set_cksum();
        archive
            .append_data(&mut h, format!("hack-5.0.1-release/{name}"), *body)
            .unwrap();
    }
    archive.into_inner().unwrap().finish().unwrap()
}
pub(super) fn unpack(files: &[(&str, &[u8])], links: bool) -> Result<archive::Image> {
    let temp = Temp::new()?;
    let data = package(files, links);
    let result = archive::extract(data.as_slice(), "5.0.1", &temp.0, &AtomicUsize::new(0));
    assert_eq!(temp.0.path().read_dir().unwrap().count(), 0);
    result
}

#[test]
fn verified_files_keep_executable_modes_and_no_path() {
    let list = format!(
        "{}  hack\n{}  assets/native/tool\n",
        digest(b"bin"),
        digest(b"agent")
    );
    let mut image = unpack(
        &[
            ("hack", b"bin"),
            ("assets/", b""),
            ("assets/native/tool", b"agent"),
            ("SHA256SUMS", list.as_bytes()),
        ],
        false,
    )
    .unwrap();
    assert_eq!(image.directories["assets"], 0o755);
    let mut piece = image.files.remove("assets/native/tool").unwrap();
    assert_eq!(piece.mode, 0o755);
    let mut bytes = Vec::new();
    piece.file.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"agent");
}

#[test]
fn no_links_duplicate_payload_or_incomplete_inventory() {
    let list = format!("{}  hack\n", digest(b"bin"));
    let sums = ("SHA256SUMS", list.as_bytes());
    let cli = ("hack", &b"bin"[..]);
    for entries in [
        vec![sums],
        vec![cli],
        vec![sums, cli, cli],
        vec![sums, cli, sums],
        vec![sums, cli, ("extra", b"")],
        vec![sums, ("hack", b"edited")],
        vec![cli, ("SHA256SUMS", list.repeat(2).as_bytes())],
        vec![cli, ("SHA256SUMS", b"bad inventory\n")],
        vec![sums, cli, ("hack/extra", b"")],
    ] {
        assert!(unpack(&entries, false).is_err())
    }
    let list = format!("{list}{}  extra\n", digest(b""));
    let issue = unpack(
        &[cli, ("SHA256SUMS", list.as_bytes()), ("extra", b"")],
        true,
    )
    .err()
    .unwrap();
    assert!(issue.message.contains("Unsafe"));
}

#[test]
fn failed_download_never_probes_an_alternate_host() {
    let mut asset = release::Asset {
        name: "hack-5.0.1-linux-arm64.tar.gz".into(),
        url: "https://example.invalid/archive".into(),
        version: "5.0.1".into(),
        sha256: None,
    };
    let signal = AtomicUsize::new(0);
    assert!(
        fetch(&asset, &signal)
            .err()
            .unwrap()
            .message
            .contains("no SHA-256")
    );
    asset.sha256 = Some(digest(b""));
    assert!(
        fetch(&asset, &signal)
            .err()
            .unwrap()
            .message
            .contains("nonofficial")
    );
    signal.store(libc::SIGTERM as usize, Ordering::Release);
    assert!(
        fetch(&asset, &signal)
            .err()
            .unwrap()
            .message
            .contains("interrupted")
    );
}
