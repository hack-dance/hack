use super::{
    tests::{digest, unpack},
    *,
};
use crate::installation::{COMPILER, SUPERVISOR};
use serde_json::{Value, json};
use std::{
    fs::Permissions,
    os::unix::fs::{PermissionsExt, symlink},
    sync::atomic::Ordering,
};

const COMPAT: &str = "hack-cli-compat";
const CLI:&[u8]=b"#!/bin/sh\nif test \"$1\" = --version; then echo 'hack v5.0.1'; else echo 'hack-lifecycle-supervisor 5 protocol=4 incremental=1'; fi\n";
const PEER: &[u8] = b"#!/bin/sh\necho 'hack-lifecycle-supervisor 5 protocol=4 incremental=1'\n";
const CONFIG: &[u8] = br#"#!/bin/sh
echo '{"transport_version":1,"authored_version":1,"plan_version":1}'
"#;
fn image_with(files: &[(&str, &[u8])]) -> archive::Image {
    let mut list = files.to_vec();
    let sums = files
        .iter()
        .map(|(k, v)| format!("{}  {k}\n", digest(v)))
        .collect::<String>();
    list.push(("SHA256SUMS", sums.as_bytes()));
    unpack(&list, false).unwrap()
}
fn split() -> archive::Image {
    image_with(&[
        ("hack-rust", CLI),
        ("hack", CLI),
        (COMPILER, CONFIG),
        (SUPERVISOR, PEER),
        ("assets/native/hack-vm-agent", b"guest"),
        ("binaries/tool", b"tool"),
    ])
}
struct Fixture {
    root: Temp,
    bin: PathBuf,
    assets: PathBuf,
    signal: AtomicUsize,
}
impl Fixture {
    fn new() -> Self {
        let root = Temp::new().unwrap();
        let dir = root.0.path();
        let bin = dir.join("bin");
        let assets = dir.join("shared/assets");
        fs::create_dir(&bin).unwrap();
        fs::create_dir_all(assets.join("native")).unwrap();
        fs::write(assets.join("native/old"), "native").unwrap();
        fs::write(assets.join("custom"), "user").unwrap();
        fs::set_permissions(assets.join("custom"), Permissions::from_mode(0o640)).unwrap();
        for key in ["hack", COMPILER, SUPERVISOR] {
            fs::write(bin.join(key), key).unwrap();
        }
        Self {
            root,
            bin: bin.join("hack"),
            assets,
            signal: AtomicUsize::new(0),
        }
    }
    fn archive() -> Self {
        let mut f = Self::new();
        f.bin.set_file_name("hack-rust");
        let assets = f.bin.with_file_name("assets");
        fs::rename(&f.assets, &assets).unwrap();
        f.assets = assets;
        fs::write(&f.bin, b"old CLI").unwrap();
        let sums = ["hack", "hack-rust", COMPILER, SUPERVISOR]
            .map(|key| {
                format!(
                    "{}  {key}\n",
                    digest(&fs::read(f.bin.with_file_name(key)).unwrap())
                )
            })
            .concat();
        fs::write(f.bin.with_file_name("SHA256SUMS"), sums).unwrap();
        symlink(&f.bin, f.root.0.path().join("hack")).unwrap();
        f
    }
    fn req(&self) -> Request<'_> {
        Request {
            binary: &self.bin,
            assets: &self.assets,
            version: "5.0.1",
            signal: &self.signal,
            expected: Stamp::file(&self.bin).unwrap(),
        }
    }
    fn run(&self, checkpoint: impl FnMut(&str) -> Result<()>) -> Result<Installed> {
        transaction::publish(&self.req(), split(), checkpoint)
    }
    fn backups(&self) -> Vec<PathBuf> {
        self.assets
            .parent()
            .unwrap()
            .read_dir()
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                p != &self.assets
                    && (self.bin.parent() != self.assets.parent()
                        || p.file_name()
                            .unwrap()
                            .as_encoded_bytes()
                            .starts_with(retention::BACKUP.as_bytes()))
            })
            .collect()
    }
    fn stages(&self) -> Vec<PathBuf> {
        self.bin
            .parent()
            .unwrap()
            .read_dir()
            .unwrap()
            .filter_map(|e| {
                let e = e.unwrap();
                e.file_name()
                    .to_str()?
                    .starts_with(retention::STAGE)
                    .then(|| e.path())
            })
            .collect()
    }
    fn original(&self) {
        assert!(self.backups().is_empty());
        assert!(self.stages().is_empty());
        assert!(!self.bin.with_file_name("hack.update.lock").exists());
        for key in ["hack", COMPILER, SUPERVISOR] {
            assert_eq!(
                fs::read_to_string(self.bin.with_file_name(key)).unwrap(),
                key
            )
        }
        assert!(!self.bin.with_file_name(COMPAT).exists());
        assert_eq!(fs::read(self.assets.join("native/old")).unwrap(), b"native");
        assert_eq!(fs::read(self.assets.join("custom")).unwrap(), b"user");
        assert!(!self.assets.join("binaries").exists());
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if self.root.0.check().is_some() {
            let _ = fs::remove_dir_all(self.root.0.path());
        }
    }
}

#[test]
fn split_install_publishes_cli_last_and_retains_a_v1_backup() {
    let f = Fixture::new();
    let mut steps = vec![];
    let done = f
        .run(|step| {
            steps.push(step.to_owned());
            Ok(())
        })
        .unwrap();
    assert_eq!(
        steps,
        [
            "staged",
            "assets-displaced",
            "assets-published",
            "compiler-published",
            "supervisor-published",
            "compat-published",
            "binary-published"
        ]
    );
    assert!(done.warnings.is_empty());
    done.binary.verify(&f.bin, &f.signal).unwrap();
    let raw: Value = serde_json::from_slice(&fs::read(&done.manifest).unwrap()).unwrap();
    assert_eq!(raw["status"], "complete");
    assert_eq!(raw["schema"], retention::MANIFEST);
    assert_eq!(raw["previousSha256"], digest(b"hack"));
    assert_eq!(raw["installedSha256"], digest(CLI));
    assert_eq!(raw["previousCompat"], Value::Null);
    assert_eq!(raw["installedCompatSha256"], digest(CLI));
    assert_eq!(raw["compat"], json!(f.bin.with_file_name(COMPAT)));
    assert_eq!(
        fs::read(raw["previousSupervisor"].as_str().unwrap()).unwrap(),
        SUPERVISOR.as_bytes()
    );
    assert_eq!(
        fs::read(done.manifest.parent().unwrap().join("assets/native/old")).unwrap(),
        b"native"
    );
    assert!(!f.assets.join("native/old").exists());
    assert_eq!(
        fs::read(f.assets.join("native/hack-vm-agent")).unwrap(),
        b"guest"
    );
    assert_eq!(fs::read(f.assets.join("binaries/tool")).unwrap(), b"tool");
    assert_eq!(
        f.assets
            .join("custom")
            .metadata()
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o640
    );
    assert_eq!(fs::read(f.assets.join("custom")).unwrap(), b"user");
    assert!(f.stages().is_empty());
}

#[test]
fn archive_install_keeps_the_link_and_replaces_the_companion_before_the_cli() {
    let f = Fixture::archive();
    let companion = f.bin.with_file_name("hack");
    let link = f.root.0.path().join("hack");
    let inventory = Stamp::file(&f.bin.with_file_name("SHA256SUMS")).unwrap();
    let cli = Stamp::file(&f.bin).unwrap();
    let legacy = image_with(&[("hack", CLI), (COMPILER, CONFIG), (SUPERVISOR, PEER)]);
    assert!(transaction::publish(&f.req(), legacy, |_| Ok(())).is_err());
    cli.verify(&f.bin).unwrap();
    let peer = Stamp::file(&companion).unwrap();
    let mut compat = CLI.to_vec();
    compat.extend_from_slice(b"# compatibility executable\n");
    let release = || {
        image_with(&[
            ("hack-rust", CLI),
            ("hack", &compat),
            (COMPILER, CONFIG),
            (SUPERVISOR, PEER),
            ("assets/native/hack-vm-agent", b"guest"),
        ])
    };
    let install = |abort: &str| {
        transaction::publish(&f.req(), release(), |step| {
            if step == "compat-published" {
                assert_eq!(fs::read(&companion).unwrap(), compat);
                assert_eq!(fs::read(&link).unwrap(), b"old CLI");
                assert!(f.bin.with_file_name("hack.update.lock").exists());
            }
            if step == abort {
                return Err("injected".into());
            }
            Ok(())
        })
    };
    for cut in ["assets-displaced", "compat-published", "binary-published"] {
        assert_eq!(install(cut).err().unwrap().message, "injected");
        cli.verify(&f.bin).unwrap();
        peer.verify(&companion).unwrap();
        inventory
            .verify(&f.bin.with_file_name("SHA256SUMS"))
            .unwrap();
        f.original();
    }
    let done = install("").unwrap();
    let receipt: Value = serde_json::from_slice(&fs::read(done.manifest).unwrap()).unwrap();
    assert_eq!(receipt["binary"], json!(f.bin));
    assert_eq!(receipt["compat"], json!(companion));
    assert_eq!(
        fs::read(receipt["previousBinary"].as_str().unwrap()).unwrap(),
        b"old CLI"
    );
    assert_eq!(
        fs::read(receipt["previousCompat"].as_str().unwrap()).unwrap(),
        b"hack"
    );
    assert_eq!(fs::read_link(&link).unwrap(), f.bin);
    assert_eq!(fs::read(&link).unwrap(), CLI);
    assert_eq!(fs::read(&companion).unwrap(), compat);
    assert!(!f.bin.with_file_name(COMPAT).exists());
    assert_eq!(
        fs::read(f.assets.join("native/hack-vm-agent")).unwrap(),
        b"guest"
    );
    inventory
        .verify(&f.bin.with_file_name("SHA256SUMS"))
        .unwrap();

    // Repair can restore a missing companion but cannot follow a replacement link.
    fs::remove_file(&companion).unwrap();
    symlink(&f.bin, &companion).unwrap();
    assert!(f.run(|_| Ok(())).is_err());
    assert_eq!(fs::read_link(&companion).unwrap(), f.bin);
    fs::remove_file(&companion).unwrap();
    transaction::publish(&f.req(), release(), |_| Ok(())).unwrap();
    assert_eq!(fs::read(&companion).unwrap(), compat);
}

#[test]
fn interrupt_and_failure_restore_original_inodes_at_each_boundary() {
    for cut in [
        "staged",
        "assets-displaced",
        "assets-published",
        "compiler-published",
        "supervisor-published",
        "compat-published",
        "binary-published",
    ] {
        for cancel in [true, false] {
            let f = Fixture::new();
            let before = Stamp::file(&f.bin).unwrap();
            let mut hit = false;
            let err = f
                .run(|name| {
                    if name == cut {
                        hit = true;
                        if cancel {
                            f.signal.store(libc::SIGTERM as usize, Ordering::Release)
                        } else {
                            return Err("injected".into());
                        }
                    }
                    Ok(())
                })
                .err()
                .unwrap();
            assert!(hit, "{cut}: {err:?}");
            assert_eq!(
                err.message,
                if cancel {
                    "Update interrupted."
                } else {
                    "injected"
                }
            );
            before.verify(&f.bin).unwrap();
            f.original();
        }
    }
}
#[test]
fn mismatched_peers_and_release_versions_are_refused_before_publication() {
    let f = Fixture::new();
    for (key, body) in [
        ("hack-rust", b"#!/bin/sh\necho 'hack v5.0.0'\n" as &[u8]),
        ("hack", b"#!/bin/sh\necho 'hack v5.0.1'\n"),
        (SUPERVISOR, CLI),
        (COMPILER, PEER),
    ] {
        let mut files = vec![
            ("hack-rust", CLI),
            ("hack", CLI),
            (COMPILER, CONFIG),
            (SUPERVISOR, PEER),
        ];
        files.iter_mut().find(|e| e.0 == key).unwrap().1 = body;
        assert!(transaction::publish(&f.req(), image_with(&files), |_| panic!("{key}")).is_err());
        f.original();
    }
}
#[test]
fn replacement_after_download_or_during_staging_wins() {
    for late in [false, true] {
        let f = Fixture::new();
        let req = f.req();
        let replace = || {
            let tmp = f.bin.with_file_name("writer");
            fs::write(&tmp, b"other").unwrap();
            fs::rename(tmp, &f.bin).unwrap();
        };
        if !late {
            replace()
        }
        let result = transaction::publish(&req, split(), |s| {
            if late && s == "staged" {
                replace()
            }
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&f.bin).unwrap(), b"other");
        assert!(f.backups().is_empty());
        assert_eq!(fs::read(f.assets.join("native/old")).unwrap(), b"native");
    }
}

#[test]
fn uncertain_rollback_keeps_every_displaced_file_and_never_overwrites_a_writer() {
    for f in [Fixture::new(), Fixture::archive()] {
        let prior = fs::read(&f.bin).unwrap();
        let err = f
            .run(|step| {
                if step == "binary-published" {
                    fs::write(&f.bin, b"new writer")?;
                    return Err("failure".into());
                }
                Ok(())
            })
            .err()
            .unwrap();
        assert!(err.message.contains("Rollback is uncertain"), "{err:?}");
        assert_eq!(fs::read(&f.bin).unwrap(), b"new writer");
        let saved = f.backups().pop().unwrap();
        let raw: Value =
            serde_json::from_slice(&fs::read(saved.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(raw["status"], "rollback-uncertain");
        let stage = f.stages().pop().unwrap();
        let parent = files::parent(&f.assets).unwrap();
        retention::recover(&f.req(), &files::parent(&f.bin).unwrap(), &parent).unwrap();
        retention::reclaim(&f.req(), &parent, true).unwrap();
        assert_eq!(fs::read(stage.join("hack")).unwrap(), prior);
        assert_eq!(fs::read(saved.join("hack")).unwrap(), prior);
        assert_eq!(
            fs::read(saved.join("assets/native/old")).unwrap(),
            b"native"
        );
    }
}

fn old_backup(f: &Fixture, phase: &str, when: &str) -> PathBuf {
    let dir = files::scratch(&files::parent(&f.assets).unwrap(), retention::BACKUP).unwrap();
    let mut raw = retention::identity(&dir, &f.bin, true).unwrap();
    raw["createdAt"] = json!(when);
    raw["completedAt"] = json!(when);
    raw["assets"] = json!(f.assets);
    raw["status"] = json!(phase);
    dir.publish_json("manifest.json", &raw, 65536).unwrap();
    fs::create_dir(dir.path().join("assets")).unwrap();
    fs::write(dir.path().join("assets/owned"), b"keep").unwrap();
    dir.path().to_owned()
}
const OLD: &str = "2021-02-08T00:42:10.700Z";

#[test]
fn links_into_old_backups_stop_cleanup_and_only_expired_receipts_are_reclaimed() {
    let f = Fixture::new();
    let oldest = old_backup(&f, "complete", OLD);
    let newer = old_backup(&f, "complete", "2021-03-08T00:42:10Z");
    let newest = old_backup(&f, "complete", "2021-04-08T00:42:10Z");
    let uncertain = old_backup(&f, "rollback-uncertain", OLD);
    let displaced = old_backup(&f, "assets-displaced", OLD);
    let unowned = old_backup(&f, "staging", OLD);
    fs::write(unowned.join("unexpected"), "unowned").unwrap();
    let older = old_backup(&f, "assets-published", OLD);
    fs::set_permissions(older.join("assets"), Permissions::from_mode(0o500)).unwrap();
    let link = f.assets.join("link");
    symlink(oldest.join("assets/owned"), &link).unwrap();
    let err = f.run(|_| unreachable!()).err().unwrap();
    assert!(err.message.contains("link or special file"));
    assert_eq!(fs::read(&link).unwrap(), b"keep");
    assert!(older.exists());
    fs::remove_file(link).unwrap();
    assert!(f.run(|_| Ok(())).unwrap().warnings.is_empty());
    for path in [newer, newest, uncertain, displaced, unowned] {
        assert!(path.exists())
    }
    for path in [oldest, older] {
        assert!(!path.exists())
    }
}

#[test]
fn recover_only_one_owned_displacement_and_stale_stage() {
    for ambiguous in [false, true] {
        for f in [Fixture::new(), Fixture::archive()] {
            let bin = files::parent(&f.bin).unwrap();
            let stage = files::scratch(&bin, retention::STAGE).unwrap();
            let foreign = files::scratch(&bin, retention::STAGE).unwrap();
            let marker = retention::identity(&stage, &f.bin, false).unwrap();
            stage.publish_json("stage.json", &marker, 4096).unwrap();
            foreign.publish_json("stage.json", &marker, 4096).unwrap();
            fs::remove_dir_all(&f.assets).unwrap();
            let a = old_backup(&f, "assets-displaced", OLD);
            let b = ambiguous.then(|| old_backup(&f, "assets-displaced", OLD));
            let err = f.run(|_| Err("stop".into())).err().unwrap();
            assert!(!stage.path().exists());
            assert!(foreign.path().exists());
            if let Some(other) = b {
                assert!(err.message.contains("Multiple interrupted"));
                assert!(a.join("assets/owned").exists() && other.join("assets/owned").exists());
                assert!(!f.assets.exists());
            } else {
                assert_eq!(err.message, "stop");
                assert_eq!(fs::read(f.assets.join("owned")).unwrap(), b"keep");
                assert!(!a.join("assets").exists());
            }
        }
    }
}

#[test]
fn full_release_without_a_rust_peer_preserves_custom_files_and_missing_assets_are_created() {
    let f = Fixture::new();
    fs::remove_dir_all(&f.assets).unwrap();
    let legacy = b"#!/bin/sh\nif test \"$1\" = --version;then echo 'hack v5.0.1';else exit 1;fi\n";
    let release = image_with(&[("hack", legacy), ("assets/a", b"A")]);
    let result = transaction::publish(&f.req(), release, |_| Ok(())).unwrap();
    assert!(result.warnings.is_empty());
    assert_eq!(fs::read(&f.bin).unwrap(), legacy);
    assert_eq!(fs::read(f.assets.join("a")).unwrap(), b"A");
    assert_eq!(
        fs::read(f.bin.with_file_name(COMPILER)).unwrap(),
        COMPILER.as_bytes()
    );
    assert!(!f.bin.with_file_name(COMPAT).exists());
}

/// Opt in with a trusted local archive produced by scripts/build-release.ts.
/// The network transfer is tested separately. This executes staged probes.
#[test]
#[ignore = "requires HACK_TEST_RELEASE_ARCHIVE and HACK_TEST_RELEASE_VERSION"]
fn packaged_split_release_crosses_the_real_publication_boundary() {
    use std::io::Seek;
    let archive_path = PathBuf::from(env::var_os("HACK_TEST_RELEASE_ARCHIVE").expect("archive"));
    let version = env::var("HACK_TEST_RELEASE_VERSION").expect("version");
    for f in [Fixture::new(), Fixture::archive()] {
        let archived = f.bin.ends_with("hack-rust");
        let previous = fs::read(&f.bin).unwrap();
        let mut file = Stamp::file(&archive_path)
            .unwrap()
            .open(&archive_path)
            .unwrap();
        let digest = archive::copy(&mut file, &mut io::sink(), &f.signal).unwrap();
        file.rewind().unwrap();
        eprintln!("testing release {version}, archive sha256 {digest}");
        let temp = Temp::new().unwrap();
        let image = archive::extract(file, &version, &temp.0, &f.signal).unwrap();
        let expected = ["hack-rust", "hack", COMPILER, SUPERVISOR]
            .map(|name| image.files[name].digest.clone());
        let req = Request {
            version: &version,
            ..f.req()
        };
        let done = transaction::publish(&req, image, |_| Ok(())).unwrap();
        assert!(done.warnings.is_empty());
        let receipt: Value = serde_json::from_slice(&fs::read(&done.manifest).unwrap()).unwrap();
        assert_eq!(receipt["status"], "complete");
        for ((name, field), hash) in [
            (
                if archived { "hack-rust" } else { "hack" },
                "installedSha256",
            ),
            (
                if archived { "hack" } else { COMPAT },
                "installedCompatSha256",
            ),
            (COMPILER, "installedCompilerSha256"),
            (SUPERVISOR, "installedSupervisorSha256"),
        ]
        .into_iter()
        .zip(expected)
        {
            let path = f.bin.with_file_name(name);
            let installed = files::Verified {
                stamp: Stamp::file(&path).unwrap(),
                digest: hash,
            };
            installed.verify(&path, &f.signal).unwrap();
            assert_eq!(receipt[field], installed.digest);
        }
        assert_eq!(fs::read(f.assets.join("custom")).unwrap(), b"user");
        assert_eq!(
            fs::read(done.manifest.parent().unwrap().join("hack")).unwrap(),
            previous
        );
        assert!(f.stages().is_empty());
        if archived {
            assert_eq!(fs::read_link(f.root.0.path().join("hack")).unwrap(), f.bin);
            assert!(!f.bin.with_file_name(COMPAT).exists());
        }
    }
}

#[test]
fn read_only_assets_restore_modes_across_success_and_failure() {
    let f = Fixture::new();
    let witness = "native/hack-storage-root-witness";
    let old = f.assets.join(witness);
    fs::write(&old, b"previous").unwrap();
    fs::set_permissions(&old, Permissions::from_mode(0o500)).unwrap();
    fs::set_permissions(f.assets.join("native"), Permissions::from_mode(0o500)).unwrap();
    let build = || {
        let mut image = image_with(&[
            ("hack-rust", CLI),
            ("hack", CLI),
            (COMPILER, CONFIG),
            (SUPERVISOR, PEER),
            ("assets/native/hack-storage-root-witness", b"next"),
            ("assets/native/hack-vm-agent", b"guest"),
        ]);
        image.directories.insert("assets/native".into(), 0o700);
        image
            .files
            .get_mut("assets/native/hack-storage-root-witness")
            .unwrap()
            .mode = 0o500;
        image
            .files
            .get_mut("assets/native/hack-vm-agent")
            .unwrap()
            .mode = 0o600;
        image
    };
    let mode = |file: &Path| file.metadata().unwrap().permissions().mode() & 0o777;
    let err = transaction::publish(&f.req(), build(), |step| {
        if step == "compat-published" {
            Err("cut".into())
        } else {
            Ok(())
        }
    })
    .err()
    .unwrap();
    assert_eq!(err.message, "cut");
    assert_eq!(mode(&old), 0o500);
    assert_eq!(mode(&f.assets.join("native")), 0o500);
    assert_eq!(fs::read(&old).unwrap(), b"previous");
    let done = transaction::publish(&f.req(), build(), |_| Ok(())).unwrap();
    assert_eq!(mode(&old), 0o500);
    assert_eq!(mode(&f.assets.join("native")), 0o700);
    assert_eq!(mode(&f.assets.join("native/hack-vm-agent")), 0o755);
    assert_eq!(fs::read(&old).unwrap(), b"next");
    assert_eq!(
        fs::read(done.manifest.parent().unwrap().join("assets").join(witness)).unwrap(),
        b"previous"
    );
    fs::set_permissions(
        done.manifest.parent().unwrap().join("assets/native"),
        Permissions::from_mode(0o700),
    )
    .unwrap();
}
