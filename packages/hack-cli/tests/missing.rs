//! A missing checkout is terminal. A conflicting or changing one is not missing.
mod common;

use common::Fixture;
use serde_json::Value;
use std::{fs, io::Seek, os::unix::fs::symlink, process::Command};

fn fixture() -> Fixture {
    // Project discovery walks to the filesystem root. A TMPDIR within
    // a checkout (or under a home with .hack) can supply real inputs.
    let tmp = std::env::temp_dir().canonicalize().unwrap();
    let f = if tmp.ancestors().any(|dir| {
        [".hack", ".dev"]
            .iter()
            .any(|name| dir.join(name).symlink_metadata().is_ok())
    }) {
        Fixture::under(std::path::Path::new("/tmp"))
    } else {
        Fixture::new()
    };
    fs::remove_file(f.path.join(".hack/hack.config.json")).unwrap();
    for name in ["hack-cli-compat", "docker", "op", "git", "security"] {
        f.script(name, r#"echo called >> "$HOME/invocations"; exit 71"#);
    }
    f
}

fn cli(f: &Fixture) -> Command {
    let mut cmd = f.cmd();
    cmd.env("HACK_RUNTIME_BACKEND", "compose")
        .env(
            "DOCKER_HOST",
            format!("unix://{}/unavailable.sock", f.path.display()),
        )
        .env("HACK_NO_INTERACTIVE", "1");
    cmd
}

#[test]
fn absent_projects_fail_without_starting_a_provider_or_replaying_stdin() {
    let f = fixture();
    for command in [
        "up --json",
        "up -d --path absent --json",
        "ps --json",
        "logs --json",
        "restart --json",
        "pull --json",
        "open --json",
        "down --json",
        "config get name --json",
        "env list --json",
        "env explain DEMO --json",
        "commands read absent --json",
        "commands show absent --json",
        "commands cancel absent --json",
        "data export --json",
    ] {
        let out = cli(&f).args(command.split_whitespace()).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{command}: {out:?}");
        assert!(out.stderr.is_empty(), "{command}: {out:?}");
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(
            doc["error"]["code"], "E_PROJECT_NOT_FOUND",
            "{command}: {doc}"
        );
    }
    for command in [
        "exec web true --json",
        "run web true --help",
        "env exec -- true --json",
        "host exec true",
        "env set --value-stdin DEMO",
    ] {
        let input = f.path.join("input");
        fs::write(&input, "unused fixture\n").unwrap();
        let mut stream = fs::File::open(input).unwrap();
        let out = cli(&f)
            .args(command.split_whitespace())
            .stdin(stream.try_clone().unwrap())
            .output()
            .unwrap();
        assert_eq!(stream.stream_position().unwrap(), 0, "{command} read stdin");
        assert_eq!(out.status.code(), Some(1), "{command}: {out:?}");
        assert!(
            out.stdout.is_empty() && out.stderr.starts_with(b"ERROR: E_PROJECT_NOT_FOUND:"),
            "{command}: {out:?}"
        );
    }
    assert!(!f.path.join("invocations").exists());
}

#[test]
fn named_and_sensitive_requests_keep_their_own_errors() {
    let f = fixture();
    for (command, expected) in [
        (
            "up --path absent",
            "! project  no project found at the selected path",
        ),
        ("up --wait", "ERROR: On the Compose backend, --wait needs"),
        (
            "env list --project unknown",
            "ERROR: Unknown project \"unknown\"",
        ),
        (
            "env list --project unknown --path .",
            "ERROR: Use either --path or --project",
        ),
        ("env get REDACTED_KEY", "Unable to read env value."),
        (
            "env set --ref DEMO redacted-value",
            "ERROR: Refusing to store this reference",
        ),
    ] {
        let out = cli(&f).args(command.split_whitespace()).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{command}: {out:?}");
        let err = String::from_utf8(out.stderr).unwrap();
        assert!(err.starts_with(expected), "{command}: {err}");
        assert!(
            out.stdout.is_empty()
                && !err.contains("REDACTED_KEY")
                && !err.contains("redacted-value")
        );
    }
    assert!(!f.path.join("invocations").exists());
}

#[test]
fn existing_or_unresolved_inputs_in_an_ancestor_are_never_absent() {
    let f = fixture();
    let nested = f.path.join("nested");
    fs::create_dir(&nested).unwrap();
    let dir = f.path.join(".hack");
    let request = || {
        let out = cli(&f)
            .current_dir(&nested)
            .args(["ps", "--json"])
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(
            !String::from_utf8_lossy(&out.stdout).contains("E_PROJECT_NOT_FOUND"),
            "{out:?}"
        );
    };
    let compose = dir.join("docker-compose.yml");
    symlink("missing", &compose).unwrap();
    request();
    fs::remove_file(&compose).unwrap();
    fs::write(&compose, "services: {}\n").unwrap();
    fs::write(dir.join("hack.project.json"), "{}").unwrap();
    request();
}
