//! An oversized launch is a diagnosed refusal. No retry, writer or child.
use super::{Fixture, fixture};
use serde_json::{Value, json};
use std::fs;

fn project(legacy: bool, bytes: usize, count: usize) -> Fixture {
    let f = fixture();
    let dir = f.path.join(".hack");
    let keys: Vec<_> = (0..count).map(|i| format!("FIXTURE_LINE_{i}")).collect();
    let mut value = "large-environment-marker".to_owned();
    value.push_str(&"v".repeat(bytes - value.len()));
    let yaml = dir.join("hack.env.default.yaml");
    if legacy {
        fs::remove_file(yaml).unwrap();
        let vars: Vec<_> = keys
            .iter()
            .map(|key| json!({"key":key, "source":"plain_env"}))
            .collect();
        fs::write(
            dir.join("hack.env.json"),
            json!({"version":1,"vars":vars}).to_string(),
        )
        .unwrap();
        let pairs: String = keys.iter().map(|key| format!("{key}={value}\n")).collect();
        fs::write(dir.join(".env"), pairs).unwrap();
    } else {
        let values: String = keys
            .iter()
            .map(|key| format!("    {key}: {value}\n"))
            .collect();
        fs::write(
            yaml,
            format!("version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n{values}"),
        )
        .unwrap();
    }
    f.script(
        "hack-cli-compat",
        "echo transfer >> \"$HOME/trace\"; exit 45",
    );
    f.script(
        "docker",
        r#"
        case "$1" in
            info) echo fake-engine;;
            version|network) exit 0;;
            compose)
                if test "${2:-}" = version; then echo 2.34.0; exit 0; fi
                echo compose >> "$HOME/trace"; exit 47;;
            *) echo other >> "$HOME/trace"; exit 48;;
        esac
    "#,
    );
    f
}

fn invoke(f: &Fixture, args: &[&str]) -> std::process::Output {
    let out = f
        .cmd()
        .env("HACK_HOME", f.path.join("state"))
        .env("HACK_RUNTIME_BACKEND", "compose")
        .arg("--no-interactive")
        .args(args)
        .output()
        .unwrap();
    for bytes in [&out.stdout, &out.stderr] {
        let text = String::from_utf8_lossy(bytes);
        assert!(!text.contains("FIXTURE_LINE") && !text.contains("large-environment-marker"));
    }
    out
}

#[test]
fn oversized_environments_stop_before_writing_or_starting_compose() {
    for legacy in [true, false] {
        // The legacy file itself exceeds 1 MiB. Global YAML values appear
        // once by key and once by shared reference, not once per service.
        let f = project(legacy, 200 * 1024, if legacy { 6 } else { 3 });
        let mut messages = Vec::new();
        for args in [&["up", "-d", "--json"][..], &["restart", "--json"]] {
            let out = invoke(&f, args);
            assert_eq!(out.status.code(), Some(1), "{args:?}, legacy={legacy}");
            let envelope: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(envelope["ok"], false);
            let error = &envelope["error"];
            assert_eq!(error["code"], "E_ENV_TOO_LARGE");
            let detail = &error["detail"];
            assert_eq!(detail.as_object().unwrap().len(), 3);
            if cfg!(target_os = "linux") {
                let name = if legacy {
                    "FIXTURE_LINE_0"
                } else {
                    "HACK_ENV_000000000000_FIXTURE_LINE_0"
                };
                assert_eq!(
                    detail,
                    &json!({"limit":"MAX_ARG_STRLEN", "limitBytes":131072, "bytes":200*1024+name.len()+2})
                );
            } else {
                assert_eq!(detail["limit"], "ARG_MAX");
                assert_eq!(detail["limitBytes"], 960 * 1024);
                assert!(detail["bytes"].as_u64().unwrap() > 960 * 1024);
            }
            let message = error["message"].as_str().unwrap();
            assert!(message.contains("did not start docker compose") && message.contains("mount"));
            messages.push(message.to_owned());
        }
        assert_eq!(messages[0], messages[1]);
        for action in ["exec", "run"] {
            let out = invoke(&f, &[action, "web", "--", "true"]);
            assert_eq!(out.status.code(), Some(1), "{action}, legacy={legacy}");
            assert!(out.stdout.is_empty());
            let text = String::from_utf8(out.stderr).unwrap();
            assert!(text.contains("ERROR: E_ENV_TOO_LARGE: ") && text.contains(&messages[0]));
        }
        assert!(!f.path.join("trace").exists());
        assert!(
            !f.path
                .join(".hack/.internal/compose.env.override.yml")
                .exists()
        );
        assert!(!f.path.join(super::STATE).exists());
    }
}

fn interactive(f: &Fixture, args: &[&str]) -> super::pty::Pty {
    super::pty::Pty::spawn(
        f.cmd()
            .env("HACK_HOME", f.path.join("state"))
            .env("HACK_RUNTIME_BACKEND", "compose")
            .args(args),
    )
}

#[test]
fn large_legacy_values_are_refused_before_the_migration_prompt() {
    let f = project(true, 200 * 1024, 6);
    for args in [
        &["exec", "web", "--", "true"][..],
        &["run", "web", "--", "true"],
        &["up", "-d"],
        &["restart"],
    ] {
        let mut terminal = interactive(&f, args);
        terminal.expect_exit(1);
        assert!(terminal.sent("E_ENV_TOO_LARGE"), "{args:?}");
        assert!(!terminal.sent("Migrate to the new"));
        assert!(!terminal.sent("FIXTURE_LINE") && !terminal.sent("large-environment-marker"));
    }
    assert!(!f.path.join("trace").exists());
    assert!(
        !f.path
            .join(".hack/.internal/compose.env.override.yml")
            .exists()
    );
    assert!(!f.path.join(".hack/hack.env.default.yaml").exists());
}

#[test]
fn a_large_legacy_file_with_small_values_defers_before_answering() {
    for file in [".env", ".env.other"] {
        let f = project(true, 64, 1);
        let path = f.path.join(".hack").join(file);
        let text = format!("FIXTURE_LINE_0=small\n#{}\n", "v".repeat(1024 * 1024));
        fs::write(&path, &text).unwrap();
        let mut terminal = interactive(&f, &["exec", "web", "--", "true"]);
        terminal.expect_exit(45);
        assert!(!terminal.sent("Migrate to the new"));
        assert_eq!(
            fs::read_to_string(f.path.join("trace")).unwrap(),
            "transfer\n"
        );
        assert!(fs::read_to_string(path).unwrap() == text);
    }
}

#[test]
fn small_legacy_values_still_prompt_once_and_cancellation_is_final() {
    let f = project(true, 64, 1);
    let mut terminal = interactive(&f, &["exec", "web", "--", "true"]);
    terminal.until(|p| p.sent("Migrate to the new"));
    terminal.send(b"\x03");
    terminal.expect_exit(1);
    assert!(!terminal.sent("large-environment-marker"));
    assert!(!f.path.join("trace").exists());
    assert!(!f.path.join(".hack/hack.env.default.yaml").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn single_string_limit_includes_the_terminator_and_the_shared_name() {
    let bytes = 128 * 1024 - "HACK_ENV_000000000000_FIXTURE_LINE_0".len() - 2;
    {
        let f = project(false, bytes, 1);
        let out = invoke(&f, &["exec", "web", "--", "true"]);
        assert_eq!(out.status.code(), Some(47));
        assert_eq!(
            fs::read_to_string(f.path.join("trace")).unwrap(),
            "compose\n"
        );
    }
    let f = project(false, bytes + 1, 1);
    let out = invoke(&f, &["up", "-d", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    let envelope: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(envelope["error"]["detail"]["bytes"], 131073);
    assert!(!f.path.join("trace").exists());
}
