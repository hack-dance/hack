//! Drive the installed Native setup with a private checkout and offline pins.
use super::Pty;
use std::{env, path::PathBuf, process::Command, time::Duration};

pub(super) fn accept_share(setup: &mut Command) {
    let inputs =
        PathBuf::from(env::var_os("HACK_TEST_NATIVE_INPUTS").expect("offline provider files"));
    assert!(inputs.is_absolute());
    let pins: serde_json::Value =
        serde_json::from_str(include_str!("../../../runtime-core/provider-pins.json")).unwrap();
    let asset = |key: &str| {
        let name = pins[key]["url"]
            .as_str()
            .unwrap()
            .rsplit('/')
            .next()
            .unwrap();
        let path = inputs.join(name);
        assert!(path.is_file());
        path
    };
    let mut tty = Pty::spawn(
        setup
            .arg("--engine-archive")
            .arg(asset("docker"))
            .arg("--network-tools-directory")
            .arg(&inputs)
            .arg("--builder")
            .arg(asset("buildx")),
    );
    // The reference wraps the question at the PTY width, which can
    // split the warning at a different space for each temporary path.
    tty.until_within(Duration::from_secs(150), "source consent", |p| {
        ["Share", "including", "ignored", "files?", "checkout"]
            .iter()
            .all(|word| p.sent(word))
    });
    assert!(tty.sent("Native runtime is set up."));
    assert!(!tty.sent("Download and prepare these pinned files?"));
    tty.send(b"y");
    tty.expect_exit(0);
}
