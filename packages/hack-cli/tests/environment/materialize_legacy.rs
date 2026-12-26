//! Exporting one selection must not silently retire legacy values.
use super::{Fixture, compose};
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
};

fn setup() -> Fixture {
    let f = compose();
    f.script("hack-cli-compat", "echo replay >replay; exit 81");
    let dir = f.path.join(".hack");
    fs::write(dir.join("hack.env.default.yaml"), "version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  global:\n    COLOR: base\n    WHO: global\n  web:\n    WHO: service\n").unwrap();
    fs::write(dir.join("hack.env.qa.yaml"), "version: 1\nenvironment: qa\nsecretsprovider: project_key\nvalues:\n  global:\n    COLOR: overlay\n").unwrap();
    fs::write(dir.join(".env.qa"), "LEGACY=preserve\n").unwrap();
    f
}

#[derive(PartialEq)]
struct Observation {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    contents: Vec<u8>,
    state: Option<serde_json::Value>,
}

fn invoke(f: &Fixture, binary: &Path, original: &str, success: bool) -> Observation {
    let dir = f.path.join(".hack");
    let env = dir.join(".env");
    let receipt = dir.join(".env.state.json");
    assert!(!receipt.exists());
    fs::write(&env, original).unwrap();
    fs::set_permissions(&env, fs::Permissions::from_mode(0o600)).unwrap();
    let before = fs::metadata(&env).unwrap();
    let out = f
        .command_at(binary)
        .args(["env", "materialize", "--env", "qa", "--service", "web"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(if success { 0 } else { 1 }));
    assert!(!f.path.join("replay").exists());
    assert_eq!(fs::read(dir.join(".env.qa")).unwrap(), b"LEGACY=preserve\n");
    let after = fs::metadata(&env).unwrap();
    assert_eq!(after.mode() & 0o777, 0o600);
    let contents = fs::read(&env).unwrap();
    let state = if success {
        assert!(out.stderr.is_empty());
        assert_eq!(fs::metadata(&receipt).unwrap().mode() & 0o777, 0o600);
        let mut doc: serde_json::Value =
            serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
        assert!(doc.as_object_mut().unwrap().remove("generatedAt").is_some());
        assert_eq!(doc["selectedOverlay"], "qa");
        assert_eq!(doc["selectedService"], "web");
        assert!(contents.ends_with(b"COLOR=overlay\nWHO=service\n"));
        fs::remove_file(receipt).unwrap();
        Some(doc)
    } else {
        assert!(out.stdout.is_empty());
        let message = std::str::from_utf8(&out.stderr).unwrap();
        assert!(
            message.contains("E_CONFIG_INVALID") && message.contains("doctor --migrate-env-config")
        );
        assert!(!message.contains("sentinel"));
        assert!(!receipt.exists());
        assert_eq!(after.ino(), before.ino());
        assert!(contents == original.as_bytes());
        None
    };
    Observation {
        stdout: out.stdout,
        stderr: out.stderr,
        contents,
        state,
    }
}

const CASES: [(&str, bool); 5] = [
    ("WHO=global\nCOLOR='base'\n", true),
    ("COLOR=overlay\n", false),
    ("WHO=service\n", false),
    ("ZED=sentinel\nAAA=sentinel\nsentinel-key=sentinel\n", false),
    ("sentinel-key=sentinel\nanother-sentinel=sentinel\n", false),
];

#[test]
fn empty_git_template_ignores_both_materialized_files() {
    let f = setup();
    super::checkout::git(&f.path, &["init", "-q", "--template="]);
    let out = f
        .cmd()
        .args(["env", "materialize", "--env", "qa", "--service", "web"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    for file in [".hack/.env", ".hack/.env.state.json"] {
        super::checkout::git(&f.path, &["check-ignore", "-q", file]);
        assert_eq!(f.path.join(file).metadata().unwrap().mode() & 0o777, 0o600);
    }
    assert!(!f.path.join("replay").exists());
}

#[test]
fn materialize_protects_both_outputs_without_erasing_a_sibling_block() {
    let f = setup();
    let original = "# managed by hack — machine-local generated files under /.hack/ (do not edit between markers)\r\n# managed by hack — machine-local generated files under /other/.hack/ (do not edit between markers)\r\n/other/.hack/.env\r\n# end managed by hack: /other/.hack/\r\n# keep\r\n";
    let path = super::checkout::init_with_exclude(&f.path, original, 0o640);
    let out = f
        .cmd()
        .args(["env", "materialize", "--env", "qa", "--service", "web"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(fs::read_to_string(&path).unwrap().starts_with(original));
    for file in [".hack/.env", ".hack/.env.state.json", "other/.hack/.env"] {
        super::checkout::git(&f.path, &["check-ignore", "-q", file]);
    }
    assert!(!f.path.join("replay").exists());
}

#[test]
fn materialize_protects_only_values_delivered_by_the_base_global_layer() {
    let f = setup();
    for (source, success) in CASES {
        invoke(&f, &f.binary, source, success);
    }
}

#[test]
#[ignore = "requires the compiled TypeScript CLI"]
fn compare_legacy_materialize_with_reference() {
    let f = setup();
    let reference = std::path::PathBuf::from(std::env::var_os("HACK_CLI_REFERENCE").unwrap());
    for (i, (source, success)) in CASES.into_iter().enumerate() {
        let rust = invoke(&f, &f.binary, source, success);
        let original = invoke(&f, &reference, source, success);
        assert!(
            rust == original,
            "case {i} mismatch (stdout {}, stderr {}, bytes {}, digests {})",
            rust.stdout == original.stdout,
            rust.stderr == original.stderr,
            rust.contents == original.contents,
            rust.state == original.state
        );
    }
}
