//! Linked Compose checkouts inherit local YAML layers, not legacy write targets.
use super::{Fixture, checkout::git, compose, wait_for_read};
use std::{
    fs,
    io::Write,
    os::unix::fs::MetadataExt,
    path::PathBuf,
    process::{Child, Stdio},
};

fn linked() -> (Fixture, PathBuf) {
    let f = compose();
    git(&f.path, &["init", "-q", "--template="]);
    git(&f.path, &["add", ".hack"]);
    git(&f.path, &["commit", "-qm", "project"]);
    git(&f.path, &["worktree", "add", "-q", "--detach", "linked"]);
    fs::write(f.path.join(".hack/.env.qa"), "SHADE=gray\n").unwrap();
    f.script("hack-cli-compat", "touch replay; exit 81");
    let copy = f.path.join("linked");
    (f, copy)
}

fn pending(f: &Fixture) -> (Child, std::io::PipeWriter) {
    let (reader, mut writer) = std::io::pipe().unwrap();
    writer.write_all(b"violet").unwrap();
    let mut child = f
        .cmd()
        .current_dir(f.path.join("linked"))
        .args(["env", "set", "--env", "qa", "--value-stdin", "SHADE"])
        .stdin(reader.try_clone().unwrap())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_read(reader, &mut child);
    (child, writer)
}

#[test]
fn edits_only_the_selected_checkouts_legacy_overlay() {
    for shared in [false, true] {
        let (f, copy) = linked();
        if shared {
            // Only primary *local* layers are inherited by the linked copy.
            fs::write(
                f.path.join(".hack/hack.env.default.yaml"),
                "version: 1\nenvironment: default\nvalues: {}\n",
            )
            .unwrap();
        }
        let file = copy.join(".hack/.env.qa");
        let (child, writer) = pending(&f);
        assert!(!file.exists());
        drop(writer);
        let set = child.wait_with_output().unwrap();
        assert!(set.status.success(), "{set:?}");
        assert!(!String::from_utf8_lossy(&set.stdout).contains("violet"));
        assert!(!String::from_utf8_lossy(&set.stderr).contains("violet"));
        assert_eq!(fs::read_to_string(&file).unwrap(), "SHADE=violet\n");
        assert_eq!(file.metadata().unwrap().mode() & 0o777, 0o600);
        git(&copy, &["check-ignore", "-q", ".hack/.env.qa"]);
        let unset = f
            .cmd()
            .current_dir(&copy)
            .args(["env", "unset", "--env", "qa", "SHADE"])
            .output()
            .unwrap();
        assert!(unset.status.success(), "{unset:?}");
        assert_eq!(fs::read_to_string(file).unwrap(), "\n");
        assert_eq!(
            fs::read_to_string(f.path.join(".hack/.env.qa")).unwrap(),
            "SHADE=gray\n"
        );
        assert!(!copy.join(".hack/hack.env.qa.yaml").exists());
        assert!(!copy.join("replay").exists());
    }
}

#[test]
fn a_late_primary_local_layer_stops_the_edit_without_replay() {
    for name in [
        "hack.env.local.yaml",
        "hack.env.qa.local.yaml",
        "hack.env.qa.LOCAL.yaml",
    ] {
        let (f, copy) = linked();
        let (child, writer) = pending(&f);
        let file = f.path.join(".hack").join(name);
        fs::write(&file, "version: 1\n").unwrap();
        drop(writer);
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("E_PATH_CONFLICT"));
        assert!(!String::from_utf8_lossy(&out.stderr).contains("violet"));
        assert!(!String::from_utf8_lossy(&out.stdout).contains("violet"));
        assert_eq!(fs::read_to_string(file).unwrap(), "version: 1\n");
        assert!(!copy.join(".hack/.env.qa").exists());
        assert!(!copy.join(".hack/hack.env.qa.yaml").exists());
        assert!(!copy.join("replay").exists());
    }
}

#[test]
fn a_primary_local_suffix_also_selects_yaml_with_different_case() {
    let (f, copy) = linked();
    fs::write(
        f.path.join(".hack/hack.env.qa.LOCAL.yaml"),
        "version: 1\nenvironment: qa\nsecretsprovider: project_key\nvalues:\n  global:\n    FLOWER: tulip\n",
    )
    .unwrap();
    let (child, writer) = pending(&f);
    drop(writer);
    let set = child.wait_with_output().unwrap();
    assert!(set.status.success(), "{set:?}");
    assert!(!copy.join(".hack/.env.qa").exists());
    let yaml = fs::read_to_string(copy.join(".hack/hack.env.qa.yaml")).unwrap();
    assert!(yaml.contains("SHADE") && yaml.contains("violet"));
    assert!(!copy.join("replay").exists());
}
