mod common;
use common::Fixture;
use serde_json::Value;
use std::{fs, path::Path};

fn refuses(f: &Fixture, path: &Path, expected: &str) {
    for backend in ["compose", "native"] {
        let out = f
            .command_at(path)
            .env("HACK_RUNTIME_BACKEND", backend)
            .env("HACK_CLI_UPDATE_ENTRY", "hack")
            .env("HACK_TIMINGS_FILE", "1")
            .env("HACK_TIMINGS", "1")
            .arg("--no-interactive")
            .args(["update", "--check", "--json"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(out.stderr.is_empty());
        let response: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(response["ok"], false);
        assert!(
            response["error"].as_str().unwrap().contains(expected),
            "{response}"
        );
    }
}

#[test]
fn standalone_refusals_precede_companion_discovery_or_backend_selection() {
    let f = Fixture::new();
    let cellar = f.path.join("opt/homebrew/Cellar/hack/current/bin");
    fs::create_dir_all(&cellar).unwrap();
    for name in ["hack", "hack-real"] {
        let path = cellar.join(name);
        fs::copy(&f.binary, &path).unwrap();
        refuses(&f, &path, "installed via Homebrew");
        let out = f
            .command_at(&path)
            .args(["update", "--repair", "--yes"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        assert!(
            String::from_utf8(out.stderr)
                .unwrap()
                .contains("brew reinstall hack-dance/tap/hack")
        );
    }
    let copy = f.path.join("hack\nbackup");
    fs::copy(&f.binary, &copy).unwrap();
    refuses(&f, &copy, r"hack\x0abackup");
    let candidate = f.path.join("hack-cli");
    fs::rename(copy, &candidate).unwrap();
    refuses(&f, &candidate, "opt-in native candidate");
    let out = f
        .cmd()
        .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
        .args(["update", "--check"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("hack-next --manager upgrade --version")
    );
}

#[test]
fn a_renamed_copy_does_not_own_an_archive_companion() {
    let f = Fixture::new();
    let entry = f.path.join("hack-rust");
    fs::copy(&f.binary, &entry).unwrap();
    refuses(&f, &entry, "SHA256SUMS");
    let sums = f.path.join("SHA256SUMS");
    let row = |name: &str| format!("{}  {name}\n", "0".repeat(64));
    fs::write(&sums, row("hack") + &row("hack-rust.bak")).unwrap();
    refuses(&f, &entry, "renamed executable");
    let list = row("hack") + &row("hack-rust") + &row("hack-lifecycle-supervisor");
    fs::write(&sums, &list).unwrap();
    f.script("hack-cli-compat", "exit 79");
    refuses(&f, &entry, "renamed executable");
    fs::remove_file(f.path.join("hack-cli-compat")).unwrap();
    fs::remove_file(&sums).unwrap();
    fs::write(f.path.join("linked"), list).unwrap();
    std::os::unix::fs::symlink("linked", sums).unwrap();
    refuses(&f, &entry, "renamed executable");
}

#[test]
fn staged_protocol_is_available_without_the_compatibility_program() {
    use hack_lifecycle_supervisor::{HANDSHAKE, VERSION};
    let f = Fixture::new();
    f.script("hack-cli-compat", "exit 79");
    let out = f
        .cmd()
        .arg(HANDSHAKE)
        .env("HACK_TIMINGS", "1")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout, format!("{VERSION}\n").as_bytes());
    assert!(out.stderr.is_empty());
}

#[test]
fn observation_usage_is_available_without_any_network_or_companion() {
    let f = Fixture::new();
    f.script("hack-cli-compat", "exit 79");
    for (args, error) in [
        (vec![], "--observe requires --check and --json."),
        (
            vec!["--check", "--repair"],
            "--observe cannot use --repair.",
        ),
        (
            vec!["--check", "--yes"],
            "--observe cannot use --yes or --tag.",
        ),
        (
            vec!["--check", "--tag", "v5.0.0"],
            "--observe cannot use --yes or --tag.",
        ),
    ] {
        let out = f
            .cmd()
            .args(["update", "--observe", "--json"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(out.stderr.is_empty());
        let response: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(response["error"]["message"], error);
    }
}
