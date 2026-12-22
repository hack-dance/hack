use super::*;
use crate::upgrade::targets::Target;
use std::os::unix::fs::{DirBuilderExt, symlink};

const BEFORE: &[u8] = &[0, 255, 47, 17, 10];
const AFTER: &[u8] = b"step";
const EDIT: &[u8] = b"edit";

fn exercise(run: impl FnOnce(&Snapshot, &Entry)) {
    let base = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(uuid().unwrap());
    fs::DirBuilder::new().mode(0o700).create(&base).unwrap();
    let path = base.join("project file");
    fs::write(&path, BEFORE).unwrap();
    fs::set_permissions(&path, Permissions::from_mode(0o640)).unwrap();
    let target = Target {
        path: path.clone(),
        label: "project".into(),
    };
    let snapshot = snapshot::create(&base.join("snapshots"), "test", vec![target]).unwrap();
    fs::write(&path, AFTER).unwrap();
    let mut m = snapshot.manifest;
    m.entries[0].after = Some(inspect(&path).unwrap().0);
    fs::write(&snapshot.path, serde_json::to_vec(&m).unwrap()).unwrap();
    let snapshot = Snapshot::load(&snapshot.path).unwrap();
    run(&snapshot, &snapshot.manifest.entries[0]);
    fs::remove_dir_all(&base).unwrap();
}

#[test]
fn change_at_displacement_keeps_the_writer_even_with_overwrite() {
    exercise(|snap, e| {
        let out = entry(snap, e, true, || {
            if snap.dir.path().join("staging").is_dir() && e.path.exists() {
                fs::write(&e.path, EDIT).unwrap()
            }
            true
        });
        assert_eq!(out.status, "conflict");
        assert_eq!(fs::read(&e.path).unwrap(), EDIT);
        assert!(displaced(snap, &e.path).unwrap().1.is_empty());
    })
}

#[test]
fn concurrent_creation_after_displacement_is_never_replaced() {
    exercise(|snap, e| {
        let out = entry(snap, e, false, || {
            if !e.path.exists() {
                fs::write(&e.path, EDIT).unwrap()
            }
            true
        });
        assert_eq!(out.status, "conflict");
        assert_eq!(fs::read(&e.path).unwrap(), EDIT);
        assert_eq!(fs::read(out.kept.unwrap()).unwrap(), AFTER);
    })
}

#[test]
fn interruption_after_displacement_resumes_once_and_settles_the_kept_name() {
    exercise(|snap, e| {
        let out = entry(snap, e, false, || e.path.exists());
        assert_eq!(out.status, "error");
        let kept = out.kept.unwrap();
        assert_eq!(fs::read(&kept).unwrap(), AFTER);
        assert!(!e.path.exists());
        let out = entry(snap, e, false, || true);
        assert_eq!(out.status, "restored");
        assert!(!kept.exists());
        assert_eq!(fs::read(out.kept.unwrap()).unwrap(), AFTER);
        assert_eq!(fs::read(&e.path).unwrap(), BEFORE);
        assert_eq!(e.path.metadata().unwrap().mode() & 0o7777, 0o640);
        fs::remove_file(&e.path).unwrap();
        assert_eq!(entry(snap, e, false, || true).status, "conflict");
        assert!(!e.path.exists());
    })
}

#[test]
fn changed_manifest_or_blob_cannot_authorize_restore() {
    exercise(|snap, e| {
        assert!(snap.current().is_some());
        let other = snap.dir.path().join("another");
        fs::copy(&snap.path, &other).unwrap();
        fs::rename(other, &snap.path).unwrap();
        assert!(snap.current().is_none());
        let Image::File { sha256, .. } = &e.before else {
            panic!()
        };
        let blob = snap.dir.path().join("blobs").join(sha256);
        fs::remove_file(&blob).unwrap();
        symlink(&e.path, &blob).unwrap();
        assert_eq!(entry(snap, e, true, || true).status, "backup-damaged");
        assert_eq!(fs::read(&e.path).unwrap(), AFTER);
    })
}

#[test]
fn late_staged_edit_is_detected_before_the_live_name_moves() {
    exercise(|snap, e| {
        let out = entry(snap, e, false, || {
            if let Ok(files) = fs::read_dir(snap.dir.path().join("staging")) {
                for file in files {
                    fs::write(file.unwrap().path(), EDIT).unwrap()
                }
            }
            true
        });
        assert_eq!(out.status, "error");
        assert_eq!(fs::read(&e.path).unwrap(), AFTER);
    })
}

#[test]
fn missing_after_and_ambiguous_manifest_paths_are_invalid() {
    exercise(|snap, _| {
        let base = snap.dir.path();
        let raw = serde_json::to_value(&snap.manifest).unwrap();
        let valid = |json: &serde_json::Value| {
            manifest::Manifest::validated(&serde_json::to_vec(json).unwrap(), base).is_some()
        };
        assert!(valid(&raw));
        let mut missing = raw.clone();
        missing["entries"][0]
            .as_object_mut()
            .unwrap()
            .remove("after");
        assert!(!valid(&missing));
        for path in ["/tmp/./a", "/tmp/../a", "relative", "/a\0b", "//tmp/a"] {
            let mut bad = raw.clone();
            bad["entries"][0]["path"] = path.into();
            assert!(!valid(&bad));
        }
        let mut duplicate = raw.clone();
        duplicate["entries"]
            .as_array_mut()
            .unwrap()
            .push(raw["entries"][0].clone());
        assert!(!valid(&duplicate));
    })
}
