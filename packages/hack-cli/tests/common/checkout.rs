//! Fixtures that exercise a real checkout's local Git exclusions.
#[path = "repository.rs"]
mod repository;
use super::common::Fixture;
pub use repository::git;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

pub fn init_with_exclude(root: &Path, text: &str, mode: u32) -> PathBuf {
    // The host's Git template can omit info/ or mark exclude executable.
    git(root, &["init", "-q", "-b", "main", "--template="]);
    let info = root.join(".git/info");
    fs::create_dir_all(&info).unwrap();
    fs::set_permissions(&info, fs::Permissions::from_mode(0o755)).unwrap();
    let exclude = info.join("exclude");
    fs::write(&exclude, text).unwrap();
    fs::set_permissions(&exclude, fs::Permissions::from_mode(mode)).unwrap();
    exclude
}

/// Neither a missing info directory nor an executable exclusion file is
/// eligible for a Rust write. Check the transfer and the original Git state.
pub fn check_handoff(setup: fn() -> Fixture, run: impl Fn(&Fixture)) {
    for executable in [false, true] {
        let f = setup();
        let info = f.path.join(".git/info");
        if executable {
            init_with_exclude(&f.path, "# custom\n", 0o755);
        } else {
            git(&f.path, &["init", "-q", "--template="]);
            assert!(!info.exists());
        }
        run(&f);
        assert_eq!(
            fs::read_to_string(f.path.join("transfers")).unwrap(),
            "transfer\n"
        );
        if executable {
            let file = info.join("exclude");
            assert_eq!(fs::read_to_string(&file).unwrap(), "# custom\n");
            assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o755);
        } else {
            assert!(!info.exists());
        }
    }
}
