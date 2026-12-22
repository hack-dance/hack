//! A missing startup selection must be detected before any caller can
//! attach to a terminal, read a value or invoke a provider.
use super::*;
use crate::authored::{
    command::ServiceCommand,
    environment::{Admission, Inputs},
};
use std::{os::unix::fs::symlink, process::Command};

fn layer(store: &Store) -> PathBuf {
    store.dir.join("hack.env.qa.local.yaml")
}

fn record(store: &Store, branch: Option<&str>, run: char) -> PathBuf {
    let parent = store.dir.join(".internal/native-env-fingerprints");
    if !parent.exists() {
        mkdir(&parent);
    }
    let branch = serde_json::to_string(&branch).unwrap();
    let key = format!(r#"{{"owner":"authored","branch":{branch}}}"#);
    let path = parent.join(format!("{:x}.json", Hex(Sha256::digest(key))));
    let entry = json!({
        "version":1,"owner":"authored","run":run.to_string().repeat(32),
        "selection":{"overlay":"qa", "profiles":["ui"]},
        "fingerprint":{"version":1,"salt":"1".repeat(32),"services":{"web":"2".repeat(64)}}
    });
    write(&path, &serde_json::to_vec(&entry).unwrap());
    path
}

fn fixture() -> Store {
    let store = Store::new();
    store.save();
    write(&store.home.join("hack-native"), b"never execute");
    store
}

#[test]
fn absent_and_foreign_selections_refuse_only_while_still_unrecorded() {
    let store = fixture();
    let path = layer(&store);
    symlink("missing", &path).unwrap();
    // A matching run id on a sibling branch is no authority.
    record(&store, Some("other"), 'a');
    let mut absent = store.session();
    assert!(matches!(
        Inputs::acquire(&mut absent, None, "web", &AtomicUsize::new(0)),
        Some(Admission::Unrecorded)
    ));
    Inputs::still_unrecorded(&absent, &AtomicUsize::new(0)).unwrap();
    let prior = record(&store, None, 'b');
    assert!(Inputs::still_unrecorded(&absent, &AtomicUsize::new(0)).is_none());

    let mut foreign = store.session();
    assert!(matches!(
        Inputs::acquire(&mut foreign, None, "web", &AtomicUsize::new(0)),
        Some(Admission::Unrecorded)
    ));
    Inputs::still_unrecorded(&foreign, &AtomicUsize::new(0)).unwrap();
    fs::remove_file(&path).unwrap();
    assert!(Inputs::still_unrecorded(&foreign, &AtomicUsize::new(0)).is_none());
    assert!(matches!(
        Inputs::acquire(&mut store.session(), None, "web", &AtomicUsize::new(0)),
        Some(Admission::Ready(_))
    ));
    write(&path, b"malformed layer");
    fs::remove_file(prior).unwrap();
    let current = record(&store, None, 'a');
    assert!(Inputs::still_unrecorded(&foreign, &AtomicUsize::new(0)).is_none());
    // A current record needs resolution. Bad input never authorizes an
    // empty delivery or the more specific "missing selection" answer.
    assert!(Inputs::acquire(&mut store.session(), None, "web", &AtomicUsize::new(0)).is_none());
    fs::write(current, b"{}").unwrap();
    assert!(Inputs::acquire(&mut store.session(), None, "web", &AtomicUsize::new(0)).is_none());
}

#[test]
fn ambiguous_layer_names_never_prove_absence() {
    for name in [
        "hack.env..yaml",
        "hack.env.QA.YAML",
        "hack.env.new\nline.yaml",
    ] {
        let store = fixture();
        write(&store.dir.join(name), b"");
        assert!(Inputs::acquire(&mut store.session(), None, "web", &AtomicUsize::new(0)).is_none());
    }
    let store = fixture();
    write(&store.dir.join("hack.env.qa.yaml.tmp"), b"");
    write(&store.dir.join("hack.env.qa.yml"), b"");
    assert!(matches!(
        Inputs::acquire(&mut store.session(), None, "web", &AtomicUsize::new(0)),
        Some(Admission::Ready(_))
    ));
}

#[test]
fn unrecorded_start_never_attaches_or_launches() {
    const CHILD: &str = "HACK_TEST_MISSING_ENV_SELECTION";
    if let Ok(mode) = std::env::var(CHILD) {
        let store = fixture();
        write(&layer(&store), b"not a valid layer");
        let op = if mode == "tty" { "exec" } else { &mode };
        let cmd = parse(&[op, "web", "--", "discarded-argument"]);
        let command = ServiceCommand::parse(&cmd, mode == "tty").unwrap();
        assert_eq!(
            command.start(store.session(), None).unwrap().unwrap(),
            ExitCode::FAILURE
        );
        return;
    }
    for mode in ["exec", "run", "tty"] {
        let response = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "authored::tests::selection::unrecorded_start_never_attaches_or_launches",
                "--nocapture",
                "--test-threads=1",
            ])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("TMPDIR", std::env::temp_dir())
            .env(CHILD, mode)
            .output()
            .unwrap();
        assert!(response.status.success(), "{mode}: {response:?}");
        let output = String::from_utf8(response.stdout).unwrap();
        assert!(output.contains("1 passed") && !output.contains("discarded-argument"));
        let op = if mode == "tty" { "exec" } else { mode };
        assert_eq!(
            String::from_utf8(response.stderr).unwrap(),
            format!(
                "ERROR: E_LIFECYCLE_FAILED: hack {op} cannot resolve the service's env values: the env selection this run started with is not recorded; nothing ran.\nIf the project has just started, retry in a moment. Otherwise run hack restart, then retry.\n"
            )
        );
    }
}
