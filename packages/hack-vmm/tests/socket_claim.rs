//! Keep this as a single-test binary. Another test forking between open and
//! close can keep the same file description live until exec, even with CLOEXEC.
//! Here dropping the claim closes its last descriptor, with no retry or delay.

use hack_vmm::{VmmError, live_boot::claim_unix_socket};
use std::{
    fs,
    os::unix::fs::MetadataExt,
    time::{SystemTime, UNIX_EPOCH},
};

#[test]
fn claim_unix_socket_enforces_exclusive_lock_until_dropped() {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir =
        std::env::temp_dir().join(format!("hack-vmm-sock-lock-{}-{nonce}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let socket = dir.join("worker.sock");

    let first = claim_unix_socket(&socket).expect("first exclusive claim succeeds");
    assert_eq!(first.socket_path(), socket.as_path());
    let lock = first.lock_path().to_owned();
    let before = fs::metadata(&lock).unwrap();

    // The namespace is exclusive even before bind().
    let err = claim_unix_socket(&socket).expect_err("second concurrent claim must fail");
    assert!(matches!(
        err,
        VmmError::InvalidInput {
            field: "socket_path",
            ..
        }
    ));

    drop(first);
    let retained = fs::metadata(&lock).expect("dropping a claim must retain the lockfile");
    assert_eq!(
        (retained.dev(), retained.ino()),
        (before.dev(), before.ino())
    );
    let second = claim_unix_socket(&socket).expect("claim succeeds after prior drop");
    assert_eq!(second.lock_path(), lock);
    let after = fs::metadata(&lock).unwrap();
    assert_eq!((after.dev(), after.ino()), (before.dev(), before.ino()));
    drop(second);
    fs::remove_file(lock).unwrap();
    fs::remove_dir(dir).unwrap();
}
