use super::*;
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt, symlink},
    path::PathBuf,
    time::{Duration, Instant},
};

struct Root(PathBuf);
impl Root {
    fn new() -> Self {
        let base = std::env::temp_dir().canonicalize().unwrap();
        let path = base.join(crate::process::uuid().unwrap());
        private(&path);
        Self(path)
    }
    fn hold(&self) -> Directory {
        Directory::hold(&self.0, true).unwrap()
    }
}
impl Drop for Root {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn private(path: &Path) {
    fs::DirBuilder::new().mode(0o700).create(path).unwrap();
}

fn id(path: &Path) -> Option<Id> {
    path.symlink_metadata().ok().map(|info| Id::from(&info))
}

// Dropping a claim closes its descriptor and removes nothing, as SIGKILL does.
fn killed(root: &Directory) {
    let claim = Claim::take(root, "lock", true).unwrap().unwrap();
    assert!(
        claim.covered(),
        "this test needs a file system with every feature"
    );
}

/// Another test can fork while a descriptor is open and share it until exec.
fn eventually<T>(mut attempt: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(value) = attempt() {
            return value;
        }
        assert!(Instant::now() < until, "the state never settled");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn settle(root: &Directory) {
    eventually(|| Claim::abandoned(root, "lock"))
        .retire(root)
        .unwrap();
}

fn refused(root: &Directory, case: &str) {
    let path = root.path().join("lock");
    let before = id(&path);
    assert!(Claim::abandoned(root, "lock").is_none(), "{case}");
    assert_eq!(Claim::holder(root, "lock"), Some(Holder::Unknown), "{case}");
    assert!(Claim::take(root, "lock", true).is_none_or(|c| c.is_none()));
    assert!(before.is_some() && before == id(&path), "{case}");
}

fn clear(path: &Path) {
    let _ = fs::remove_dir_all(path).or_else(|_| fs::remove_file(path));
}

#[test]
fn only_a_claim_without_a_living_owner_can_be_taken_over() {
    let base = Root::new();
    let root = base.hold();
    let path = base.0.join("lock");
    assert_eq!(Claim::holder(&root, "lock"), None);
    let live = Claim::take(&root, "lock", true).unwrap().unwrap();
    assert!(live.covered() && live.check().is_some());
    // An older frontend sees the empty private directory that it expects.
    assert!(fs::read_dir(&path).unwrap().next().is_none());
    assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o700);
    assert!(fs::create_dir(&path).is_err());
    assert!(Claim::take(&root, "lock", true).unwrap().is_none());
    assert!(Claim::abandoned(&root, "lock").is_none());
    assert_eq!(Claim::holder(&root, "lock"), Some(Holder::Working));
    live.check().unwrap();
    live.retire(&root).unwrap();
    assert!(absent(&path));

    killed(&root);
    let heir = eventually(|| Claim::abandoned(&root, "lock"));
    // The heir holds the kernel lock, so a second one cannot win as well.
    assert!(Claim::abandoned(&root, "lock").is_none());
    assert_eq!(Claim::holder(&root, "lock"), Some(Holder::Working));
    heir.retire(&root).unwrap();
    assert!(Claim::take(&root, "lock", true).unwrap().is_some());
}

#[test]
fn a_child_keeps_the_claim_of_its_killed_parent() {
    let base = Root::new();
    let root = base.hold();
    let claim = Claim::take(&root, "lock", true).unwrap().unwrap();
    let mut command = Command::new("/bin/sleep");
    command.arg("60");
    claim.share(&mut command);
    let mut child = command.spawn().unwrap();
    // A child that was not given the claim does not keep it.
    let mut other = Command::new("/bin/sleep").arg("60").spawn().unwrap();
    drop(claim);
    let outlived = Claim::abandoned(&root, "lock").is_none();
    let working = Claim::holder(&root, "lock") == Some(Holder::Working);
    child.kill().unwrap();
    child.wait().unwrap();
    let heir = eventually(|| Claim::abandoned(&root, "lock"));
    other.kill().unwrap();
    other.wait().unwrap();
    assert!(outlived && working);
    heir.check().unwrap();
}

/// Give the lock's directory another mark, or none, as an outside writer could.
fn remark(path: &Path, change: impl FnOnce(&mut serde_json::Value)) {
    let dir = Directory::hold(path, true).unwrap();
    let mut value: serde_json::Value =
        serde_json::from_slice(&get(&dir, MARK).unwrap().unwrap()).unwrap();
    change(&mut value);
    fs::remove_dir(path).unwrap();
    private(path);
    let dir = Directory::hold(path, true).unwrap();
    let own = serde_json::to_value(Mark::of(&dir, "lock").unwrap()).unwrap();
    for key in ["directory", "created"] {
        if value[key].is_null() {
            value[key] = own[key].clone();
        }
    }
    set(&dir, MARK, value.to_string().as_bytes()).unwrap();
}

#[test]
fn a_claim_without_exact_proof_is_never_taken_over() {
    let base = Root::new();
    let root = base.hold();
    let path = base.0.join("lock");
    let moved = base.0.join("moved");
    // `null` stands for the true value, so each case differs in one field only.
    let edit = |key: &'static str, new: serde_json::Value| {
        remark(&path, move |mark| {
            mark["directory"] = serde_json::Value::Null;
            mark["created"] = serde_json::Value::Null;
            mark[key] = new;
        });
    };
    killed(&root);
    edit("version", 1.into());
    settle(&root);
    let cases: &[(&str, &dyn Fn())] = &[
        ("ownerless", &|| {
            fs::remove_dir(&path).unwrap();
            private(&path);
        }),
        ("reboot", &|| {
            edit("bootId", "00000000-0000-4000-8000-0000000000ff".into())
        }),
        ("version", &|| edit("version", 2.into())),
        ("name", &|| edit("name", "other".into())),
        ("unknown field", &|| edit("extra", 1.into())),
        // The same inode number again, but another directory.
        ("reused inode", &|| {
            edit("created", serde_json::json!([1, 1]))
        }),
        ("another inode", &|| {
            edit("directory", serde_json::json!({"dev": 1, "ino": 1}))
        }),
        ("restored mark", &|| remark(&path, |_| {})),
        ("contents", &|| fs::write(path.join("owner"), "x").unwrap()),
        ("mode", &|| {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap()
        }),
        ("link", &|| {
            fs::rename(&path, &moved).unwrap();
            symlink(&moved, &path).unwrap();
        }),
        ("file", &|| {
            fs::remove_dir(&path).unwrap();
            fs::write(&path, "x").unwrap();
        }),
    ];
    for (name, change) in cases {
        killed(&root);
        change();
        refused(&root, name);
        clear(&path);
        clear(&moved);
    }
}

#[test]
fn a_mark_from_another_lock_proves_nothing() {
    let base = Root::new();
    let root = base.hold();
    let path = base.0.join("lock");
    let other = base.0.join("other");
    killed(&root);
    let mark = get(&Directory::hold(&path, true).unwrap(), MARK)
        .unwrap()
        .unwrap();
    fs::rename(&path, &other).unwrap();
    // The same directory under another name is not that lock.
    assert!(Claim::abandoned(&root, "other").is_none());
    // A live legacy owner holds an empty directory and no kernel lock.
    private(&path);
    set(&Directory::hold(&path, true).unwrap(), MARK, &mark).unwrap();
    refused(&root, "transplanted");
}

#[test]
fn an_uncovered_claim_never_regains_its_proof() {
    let base = Root::new();
    let root = base.hold();
    let path = base.0.join("lock");
    let mut claim = Claim::take(&root, "lock", true).unwrap().unwrap();
    let dir = Directory::hold(&path, true).unwrap();
    let mark = get(&dir, MARK).unwrap().unwrap();
    claim.uncover().unwrap();
    claim.uncover().unwrap();
    claim.check().unwrap();
    assert!(!claim.covered());
    drop(claim);
    refused(&root, "uncovered");
    // Putting the exact mark back, or losing the other attribute, proves nothing.
    assert_eq!(get(&dir, MARK), Some(None));
    set(&dir, MARK, &mark).unwrap();
    refused(&root, "restored mark");
    unset(&dir, MARK);
    unset(&dir, UNCOVERED);
    refused(&root, "no attributes");
    fs::remove_dir(&path).unwrap();
    // Work that needs an uncovered claim must not start while the mark remains.
    let mut claim = Claim::take(&root, "lock", true).unwrap().unwrap();
    FAULT.set(Some(Fault::Remove));
    assert!(claim.uncover().is_none());
    FAULT.set(None);
    claim.retire(&root).unwrap();
    assert!(absent(&path));
    let mut claim = Claim::take(&root, "lock", true).unwrap().unwrap();
    claim.uncover().unwrap();
    let mut command = Command::new("true");
    claim.share(&mut command);
    assert!(command.get_envs().next().is_none());
    claim.retire(&root).unwrap();
    assert!(absent(&path));
}

#[test]
fn a_release_removes_only_its_own_empty_directory() {
    let base = Root::new();
    let root = base.hold();
    let path = base.0.join("lock");
    let moved = base.0.join("moved");
    // Something appeared after the takeover. Keep it, and keep the lock.
    killed(&root);
    let heir = eventually(|| Claim::abandoned(&root, "lock"));
    fs::write(path.join("late"), "x").unwrap();
    assert!(heir.retire(&root).is_none());
    assert_eq!(fs::read(path.join("late")).unwrap(), b"x");
    drop(heir);
    refused(&root, "late contents");
    clear(&path);
    // Another directory has the name now, so it belongs to someone else.
    killed(&root);
    let heir = eventually(|| Claim::abandoned(&root, "lock"));
    fs::rename(&path, &moved).unwrap();
    private(&path);
    let next = id(&path);
    assert!(heir.check().is_none() && heir.retire(&root).is_none());
    assert!(next == id(&path) && moved.is_dir());
}

#[test]
fn a_file_system_without_support_gives_an_ordinary_claim() {
    let base = Root::new();
    let root = base.hold();
    // The private directory cannot be locked, or it already has a mark.
    let dir = root.claim_child("stage").unwrap().unwrap();
    let other = Directory::hold(dir.path(), true).unwrap();
    kernel_lock(&other).unwrap();
    assert!(Claim::mark(&dir, "lock").is_none());
    assert_eq!(get(&dir, MARK), Some(None));
    drop(other);
    set(&dir, MARK, b"x").unwrap();
    assert!(Claim::mark(&dir, "lock").is_none());
    root.retire_child(&dir).unwrap();
    // Losing the race for the name leaves nothing behind.
    private(&base.0.join("lock"));
    assert!(matches!(
        Claim::publish(&root, "lock"),
        Some(Published::Taken)
    ));
    assert_eq!(fs::read_dir(&base.0).unwrap().count(), 1);
    fs::remove_dir(base.0.join("lock")).unwrap();
    // A covered claim falls back to an ordinary one, which works but proves nothing.
    for fault in [Fault::Mark, Fault::Rename] {
        FAULT.set(Some(fault));
        let plain = Claim::take(&root, "lock", true).unwrap().unwrap();
        assert!(!plain.covered(), "{fault:?}");
        assert!(Claim::take(&root, "lock", true).unwrap().is_none());
        plain.check().unwrap();
        plain.retire(&root).unwrap();
        assert_eq!(fs::read_dir(&base.0).unwrap().count(), 0, "{fault:?}");
        drop(Claim::take(&root, "lock", true).unwrap().unwrap());
        FAULT.set(None);
        refused(&root, "ordinary");
        fs::remove_dir(base.0.join("lock")).unwrap();
    }
}

#[test]
fn a_reader_of_an_earlier_generation_never_touches_a_later_one() {
    let base = Root::new();
    let root = base.hold();
    let path = base.0.join("lock");
    // Both read generation 1. One settles it, and then the lock is taken again.
    for next in ["killed", "live", "free"] {
        killed(&root);
        let read = || Claim::marked(&root, "lock").unwrap();
        let (early, late) = (read(), read());
        eventually(|| kernel_lock(&early.dir).ok());
        let early = early.take_over(&root, "lock").unwrap();
        early.retire(&root).unwrap();
        let owner = match next {
            "killed" => {
                killed(&root);
                None
            }
            "live" => Claim::take(&root, "lock", true).unwrap(),
            _ => None,
        };
        let before = id(&path);
        let second = Claim::marked(&root, "lock");
        drop(early);
        // The kernel lock on generation 1 is free, and proves nothing any more.
        assert!(late.take_over(&root, "lock").is_none(), "{next}");
        assert_eq!(before, id(&path));
        match owner {
            Some(owner) => {
                assert!(second.unwrap().take_over(&root, "lock").is_none());
                owner.check().unwrap();
                owner.retire(&root).unwrap();
            }
            None if next == "killed" => {
                drop(second);
                settle(&root);
            }
            None => assert!(second.is_none()),
        }
        assert!(absent(&path));
    }
}

#[test]
fn a_swap_between_reading_and_locking_is_refused() {
    let base = Root::new();
    let root = base.hold();
    let path = base.0.join("lock");
    let moved = base.0.join("moved");
    let swaps: &[(&str, &dyn Fn())] = &[
        ("directory link", &|| {
            fs::rename(&path, &moved).unwrap();
            symlink(&moved, &path).unwrap();
        }),
        ("restored directory", &|| {
            fs::rename(&path, &moved).unwrap();
            let mark = get(&Directory::hold(&moved, true).unwrap(), MARK)
                .unwrap()
                .unwrap();
            private(&path);
            set(&Directory::hold(&path, true).unwrap(), MARK, &mark).unwrap();
        }),
        ("uncovered", &|| {
            set(&Directory::hold(&path, true).unwrap(), UNCOVERED, b"1").unwrap();
        }),
        ("contents", &|| fs::write(path.join("owner"), "x").unwrap()),
    ];
    for (name, swap) in swaps {
        killed(&root);
        let read = Claim::marked(&root, "lock").unwrap();
        swap();
        let before = id(&path);
        assert!(read.take_over(&root, "lock").is_none(), "{name}");
        assert_eq!(before, id(&path));
        clear(&path);
        clear(&moved);
    }
}

/// Kill an owner that does nothing but take and release the lock. However the kill
/// lands, the lock is either free or can be settled.
#[test]
fn no_kill_leaves_a_covered_lock_without_its_mark() {
    const CHILD: &str = "HACK_TEST_CLAIM_LOOP";
    const NAME: &str = "saved::claim::tests::no_kill_leaves_a_covered_lock_without_its_mark";
    if let Some(path) = std::env::var_os(CHILD) {
        let root = Directory::hold(Path::new(&path), true).unwrap();
        loop {
            let claim = Claim::take(&root, "lock", true).unwrap().unwrap();
            claim.retire(&root).unwrap();
        }
    }
    let base = Root::new();
    let root = base.hold();
    let mut settled = 0;
    for round in 0..60u64 {
        let mut owner = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME])
            .env(CHILD, &base.0)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // Wait for its first claim, and then for a different moment each time.
        eventually(|| fs::read_dir(&base.0).unwrap().next().map(drop));
        std::thread::sleep(Duration::from_micros(round * 137 % 5000));
        owner.kill().unwrap();
        owner.wait().unwrap();
        if !absent(&base.0.join("lock")) {
            settled += 1;
            settle(&root);
        }
        assert_eq!(Claim::holder(&root, "lock"), None, "round {round}");
        // Only an empty private directory can stay behind.
        for entry in fs::read_dir(&base.0).unwrap() {
            let entry = entry.unwrap();
            assert!(entry.file_name().to_str().unwrap().ends_with(".pending"));
            fs::remove_dir(entry.path()).unwrap();
        }
    }
    assert!(settled > 0, "no kill landed while the lock was held");
}

#[test]
fn competing_heirs_never_overlap() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let base = Root::new();
    let (inside, turns) = (AtomicUsize::new(0), AtomicUsize::new(0));
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                let root = base.hold();
                let until = Instant::now() + Duration::from_secs(20);
                while turns.load(Ordering::SeqCst) < 200 {
                    assert!(Instant::now() < until, "no frontend made progress");
                    let claim = Claim::take(&root, "lock", true)
                        .flatten()
                        .or_else(|| Claim::abandoned(&root, "lock"));
                    let Some(claim) = claim else { continue };
                    assert_eq!(inside.fetch_add(1, Ordering::SeqCst), 0);
                    let turn = turns.fetch_add(1, Ordering::SeqCst);
                    std::thread::yield_now();
                    assert_eq!(inside.fetch_sub(1, Ordering::SeqCst), 1);
                    // Every third owner is killed instead of releasing.
                    if turn % 3 != 0 {
                        claim.retire(&root).unwrap();
                    }
                }
            });
        }
    });
}
