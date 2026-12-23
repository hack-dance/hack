//! The legacy writer confirms before repairing Git metadata or removing a key.
#[path = "../common/repository.rs"]
mod repository;
use super::{Pty, setup};
use repository::git;
use std::fs;

fn confirm(reference: bool, linked: bool, answer: u8) {
    let (f, mut cmd) = setup(reference);
    f.script("hack-cli-compat", "touch replay; exit 81");
    git(&f.path, &["init", "-q", "--template="]);
    let root = if linked {
        git(&f.path, &["add", ".hack"]);
        git(&f.path, &["commit", "-qm", "project"]);
        git(&f.path, &["worktree", "add", "-q", "--detach", "linked"]);
        fs::write(f.path.join(".hack/.env.qa"), "SHADE=gray\n").unwrap();
        f.path.join("linked")
    } else {
        f.path.clone()
    };
    let file = root.join(".hack/.env.qa");
    let before = "FLOWER=tulip\nSHADE=violet\n";
    fs::write(&file, before).unwrap();
    cmd.current_dir(&root)
        .args(["env", "unset", "--env", "qa", "SHADE"]);
    let mut p = Pty::spawn(&mut cmd);
    p.until(|p| p.sent("Unset \"SHADE\" from"));
    assert_eq!(fs::read_to_string(&file).unwrap(), before);
    let exclude = f.path.join(".git/info/exclude");
    assert!(!exclude.exists());
    p.send(&[answer]);
    p.expect_exit(if answer == 3 { 1 } else { 0 });
    assert!(!p.sent("violet") && !p.sent("tulip"));
    assert!(p.sent("hack-orchard"));
    assert!(!root.join("replay").exists());
    if answer == b'\r' {
        assert_eq!(fs::read_to_string(&file).unwrap(), "FLOWER=tulip\n");
        git(&root, &["check-ignore", "-q", ".hack/.env.qa"]);
    } else {
        assert_eq!(fs::read_to_string(&file).unwrap(), before);
        assert!(!exclude.exists());
    }
    if linked {
        assert_eq!(
            fs::read_to_string(f.path.join(".hack/.env.qa")).unwrap(),
            "SHADE=gray\n"
        );
    }
}

fn workflow(reference: bool) {
    for linked in [false, true] {
        for answer in [b'n', 3, b'\r'] {
            confirm(reference, linked, answer);
        }
    }
}

#[test]
fn legacy_unset_confirms_before_changing_either_checkout() {
    workflow(false);
}

#[test]
#[ignore = "requires the compiled TypeScript reference"]
fn typescript_legacy_unset_confirms_the_same_choices() {
    workflow(true);
}

#[test]
fn legacy_unset_cannot_overwrite_a_change_during_confirmation() {
    let (f, mut cmd) = setup(false);
    f.script("hack-cli-compat", "touch replay; exit 81");
    let file = f.path.join(".hack/.env");
    fs::write(&file, "SHADE=violet\n").unwrap();
    let mut p = Pty::spawn(cmd.args(["env", "unset", "SHADE"]));
    p.until(|p| p.sent("Unset \"SHADE\" from"));
    fs::write(&file, "SHADE=updated\n").unwrap();
    p.send(b"y");
    p.expect_exit(1);
    assert!(p.sent("E_PATH_CONFLICT"));
    assert_eq!(fs::read_to_string(file).unwrap(), "SHADE=updated\n");
    assert!(!p.sent("violet") && !p.sent("updated"));
    assert!(!f.path.join("replay").exists());
}
