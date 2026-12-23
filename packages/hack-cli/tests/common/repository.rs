use std::{path::Path, process::Command};

pub fn git(root: &Path, args: &[&str]) {
    let result = Command::new("git")
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("HOME", root)
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=git@example.invalid",
        ])
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
}
