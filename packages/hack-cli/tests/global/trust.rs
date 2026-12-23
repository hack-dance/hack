//! Trust previews must work without a running engine or a keychain change.
use super::*;
use serde_json::Value;
use std::path::Path;

fn invoke(f: &Fixture, binary: &Path, state: &str, action: &str) -> (i32, Value) {
    let home = f.path.join("global");
    let output = f
        .command_at(binary)
        .env("HACK_RUNTIME_BACKEND", "compose")
        .env("HACK_HOME", &home)
        .env(
            "DOCKER_HOST",
            format!("unix://{}/unavailable", f.path.display()),
        )
        .env("TEST_ENGINE", state)
        .args(["global", action, "--plan", "--json", "--no-interactive"])
        .output()
        .unwrap();
    let code = output.status.code().unwrap();
    let result: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!(
            "no JSON preview for {state}, exit {code}, reference={}",
            binary != f.binary
        )
    });
    (code, result)
}

fn cases(reference: Option<&Path>) {
    for (state, prior, code) in [
        ("offline", false, 3),
        ("timeout", false, 3),
        ("unavailable", false, 3),
        ("missing", false, 1),
        ("offline", true, 1),
        ("running", true, 3),
        ("stalled", true, 3),
    ] {
        let f = fixture();
        f.script(
            "docker",
            r#"
            case "$1:$TEST_ENGINE" in
                info:offline) exit 1 ;;
                info:timeout) exit 124 ;;
                info:unavailable) exit 127 ;;
                info:*) exit 0 ;;
                compose:missing) exit 0 ;;
                compose:stalled) exit 124 ;;
                compose:running) echo 0123456789abcdef ;;
                cp:running) test "$3" = - && exit 1 ;;
                *) touch "$HOME/changed";exit 97 ;;
            esac
        "#,
        );
        for exe in ["security", "sudo", "launchctl"] {
            f.script(exe, r#"touch "$HOME/changed";exit 96"#);
        }
        let dir = f.path.join("global/caddy/pki");
        let path = dir.join("caddy-local-authority.crt");
        if prior {
            fs::create_dir(&dir).unwrap();
            fs::write(&path, b"invalid-public-export").unwrap();
        }
        let actual = invoke(&f, &f.binary, state, "trust");
        assert_eq!(actual.0, code, "{state} {prior}");
        let plan = &actual.1["error"]["detail"]["plan"];
        assert_eq!(plan["platform"], "darwin");
        assert_eq!(plan["complete"], false);
        assert!(
            plan["steps"]
                .as_array()
                .unwrap()
                .iter()
                .all(|s| s["privilege"] == "user")
        );
        if let Some(peer) = reference {
            let expected = invoke(&f, peer, state, "trust");
            assert_eq!(actual, expected, "{state} {prior}");
        }
        assert_eq!(path.exists(), prior);
        if prior {
            assert!(fs::read(&path).unwrap() == b"invalid-public-export");
        }
        assert!(!f.path.join("changed").exists());
        assert!(!f.path.join("replayed").exists());
    }
}

#[test]
fn preview_never_installs_or_exports() {
    cases(None)
}

#[test]
#[ignore = "requires the matching TypeScript CLI"]
fn compare_preview_with_reference() {
    let peer = std::env::var_os("HACK_CLI_REFERENCE").unwrap();
    cases(Some(Path::new(&peer)))
}

fn install(reference: Option<&Path>) {
    for state in [
        "fresh",
        "timeout",
        "missing-formula",
        "installed",
        "conflict",
    ] {
        let f = fixture();
        f.script(
            "docker",
            r#"
            case "$1:$TEST_ENGINE" in
                info:timeout) exit 124 ;;
                info:*) exit 0 ;;
                compose:timeout) exit 124 ;;
                compose:*) test "$4" = ps && exit 0 ;;
            esac
            touch "$HOME/changed";exit 97
        "#,
        );
        if !matches!(state, "fresh" | "timeout") {
            f.script(
                "brew",
                r#"
                case "$*" in
                    --prefix) echo "$HOME/prefix" ;;
                    "list dnsmasq") test "$TEST_ENGINE" != missing-formula ;;
                    *) touch "$HOME/changed";exit 97 ;;
                esac
            "#,
            );
        }
        if state == "conflict" {
            fs::create_dir_all(f.path.join("prefix/etc")).unwrap();
            fs::write(
                f.path.join("prefix/etc/dnsmasq.conf"),
                "address=/.preview.example.test/192.0.2.5\n",
            )
            .unwrap();
            fs::write(
                f.path.join("global/hack.config.json"),
                r#"{"default_domain":"preview.example.test"}"#,
            )
            .unwrap();
        }
        f.script("id", "exit 1");
        for exe in ["security", "sudo", "launchctl", "visudo", "open", "mkcert"] {
            f.script(exe, r#"touch "$HOME/changed";exit 96"#);
        }
        let export = f.path.join("global/caddy/pki");
        fs::create_dir(&export).unwrap();
        let path = export.join("caddy-local-authority.crt");
        fs::write(&path, "old-public-export").unwrap();
        let actual = invoke(&f, &f.binary, state, "install");
        assert_eq!(actual.0, if state == "conflict" { 1 } else { 3 }, "{state}");
        let plan = &actual.1["error"]["detail"]["plan"];
        assert_eq!(plan["platform"], "darwin");
        assert_eq!(plan["command"], "install");
        let steps = plan["steps"].as_array().unwrap();
        if state == "conflict" {
            assert!(steps.is_empty());
            assert!(plan["refused"].as_str().unwrap().contains("dnsmasq claim"));
        } else {
            assert_eq!(steps.last().unwrap()["id"], "daemon-login");
            assert_eq!(steps.iter().filter(|s| s["id"] == "export-ca").count(), 1);
            assert!(
                plan["blocked"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|b| b["phase"] == "keychain trust")
            );
            assert_eq!(
                steps.iter().any(|s| s["id"] == "resolver-3"),
                state == "installed"
            );
            assert_eq!(
                steps.iter().any(|s| s["id"] == "dnsmasq-formula"),
                state == "missing-formula"
            );
        }
        if let Some(peer) = reference {
            let other = invoke(&f, peer, state, "install");
            assert_eq!(actual, other, "{state}");
        }
        assert_eq!(fs::read(&path).unwrap(), b"old-public-export");
        assert!(!f.path.join("changed").exists());
        assert!(!f.path.join("replayed").exists());
    }
}

#[test]
fn install_preview_never_bootstraps_or_accepts_a_stale_export() {
    install(None);
}

#[test]
#[ignore = "requires the matching TypeScript CLI"]
fn compare_install_preview_with_reference() {
    let peer = std::env::var_os("HACK_CLI_REFERENCE").unwrap();
    install(Some(Path::new(&peer)));
}
