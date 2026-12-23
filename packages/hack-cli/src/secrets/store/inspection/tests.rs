use super::*;
use std::{
    env, fs,
    os::unix::fs::{DirBuilderExt, symlink},
};
#[test]
fn only_regular_retired_stores_count() {
    let root = env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(crate::process::uuid().unwrap());
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    let old = root.join("archive.retired-01");
    let new = root.join("archive.retired-02/archive");
    let empty = root.join("archive.retired-03");
    let redirected = root.join("archive.retired-04");
    fs::write(&old, []).unwrap();
    fs::create_dir(new.parent().unwrap()).unwrap();
    fs::write(&new, []).unwrap();
    fs::create_dir(&empty).unwrap();
    symlink(&old, &redirected).unwrap();
    symlink(&old, empty.join("archive")).unwrap();
    symlink(new.parent().unwrap(), root.join("archive.retired-05")).unwrap();
    assert_eq!(retired(&root.join("archive")), vec![old, new]);
    fs::remove_dir_all(root).unwrap();
}
