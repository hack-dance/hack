//! Exercise the external runtime contract without a Docker or VM process.
use super::{project, reference};
use crate::common::Fixture;
use serde_json::Value;
use std::{fs, process::Command};

fn managed(mode: &str) -> Fixture {
    let f = sample(mode);
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "name: demo\nservices:\n  web:\n    image: busybox:1.37\n    restart: unless-stopped\n    environment: ['APP_MODE=shadowed-default', 'KEEP=this']\n  api:\n    image: busybox:1.37\n    restart: on-failure:3\n    profiles: [extra]\n",
    ).unwrap();
    fs::write(f.path.join(".hack/hack.env.default.yaml"), "version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  global:\n    APP_MODE: managed-fixture\n  web:\n    WEB_MODE: selected-fixture\n").unwrap();
    f
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn preflight_sends_managed_names_without_values_and_warns_only_for_active_services() {
    for json in [true, false] {
        let mut expected = None;
        for ts in [true, false] {
            let f = managed("managed");
            let mut command = selection(&f, ts);
            if json {
                command.arg("--json");
            }
            let output = command
                .env("HACK_NATIVE_SHARED_SOURCE", "1")
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(0), "ts={ts}");
            assert!(output.stderr.is_empty());
            let text = String::from_utf8(output.stdout).unwrap();
            assert!(!text.contains("fixture"));
            assert_eq!(
                fs::read_to_string(f.path.join("trace")).unwrap(),
                "inspect\nplan\nnormalized\n"
            );
            assert!(!f.path.join("calls").exists());
            let normalized: Value =
                serde_json::from_slice(&fs::read(f.path.join("managed-input")).unwrap()).unwrap();
            assert_eq!(
                normalized["services"]["web"]["environment"],
                serde_json::json!({"APP_MODE":null,"WEB_MODE":null,"KEEP":"this"})
            );
            assert_eq!(
                normalized["services"]["api"]["environment"],
                serde_json::json!({"APP_MODE":null})
            );
            let report = if json {
                let body: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(body["data"]["ready"], true);
                let warnings = body["data"]["warnings"].as_array().unwrap();
                assert_eq!(warnings.len(), 1);
                assert_eq!(warnings[0]["code"], "restart_policy_not_applied");
                assert_eq!(warnings[0]["service"], "web");
                body
            } else {
                Value::String(text)
            };
            if let Some(previous) = expected {
                assert_eq!(report, previous);
            }
            expected = Some(report);
        }
    }
}

#[test]
#[ignore = "needs the standard Rust executable with an empty standard identity"]
fn managed_preflight_refuses_a_same_keys_layer_change_without_replay() {
    let f = managed("layer-change");
    f.script("hack-cli-compat", "touch \"$HOME/replayed\"; exit 92");
    let output = selection(&f, false).arg("--json").output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let body: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(body["error"]["code"], "E_CONFIG_INVALID");
    assert_eq!(
        fs::read_to_string(f.path.join("trace")).unwrap(),
        "inspect\n"
    );
    assert!(!f.path.join("replayed").exists());
    assert!(!f.path.join("calls").exists());
}

fn selection(f: &Fixture, ts: bool) -> Command {
    let mut cli = if ts {
        f.command_at(&reference())
    } else {
        f.cmd()
    };
    cli.env("HACK_HOME", f.path.join("state"))
        .env("HACK_EXECUTION_MODE", "slim")
        .env("HACK_NATIVE_HOME", f.path.join("managed"))
        .env("HACK_NATIVE_BINARY", f.path.join("observed-runtime"))
        .env("HACK_CANDIDATE_DEFAULT", "native")
        .env("HACK_CANDIDATE_ENTRYPOINT", f.path.join("entry"))
        .env("HACK_CANDIDATE_NATIVE_HOME", f.path.join("managed"))
        .env("HACK_CANDIDATE_CLI_HOME", f.path.join("cli"))
        .env("HACK_RUNTIME_BACKEND", "compose")
        .env(
            "DOCKER_HOST",
            format!("unix://{}/absent.sock", f.path.display()),
        )
        .args(["doctor", "--native-preflight"]);
    cli
}

fn sample(mode: &str) -> Fixture {
    let f = project("ambiguous");
    fs::write(f.path.join(".hack/hack.config.json"), r#"{"name":"demo"}"#).unwrap();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "name: demo\nservices:\n  web: {image: scratch}\n",
    )
    .unwrap();
    fs::write(f.path.join("selection"), mode).unwrap();
    f.script("observed-runtime",r#"
set -eu
mode=$(cat "$HOME/selection")
echo discard-helper-output >&2
case " $* " in
  *' runtime setup inspect --json '*)
    echo inspect >> "$HOME/trace"
    case "$mode" in
      unavailable) exit 77 ;;
      malformed) echo '{"protocol_version":1,"state":"ready","code":"discard-helper-output"}'; exit 0 ;;
      layer-change) sed 's/selected-fixture/replaced-fixture/' "$HOME/.hack/hack.env.default.yaml" > "$HOME/layer" && mv "$HOME/layer" "$HOME/.hack/hack.env.default.yaml" ;;
      changed) echo '# new input' >> "$HOME/.hack/docker-compose.yml" ;;
    esac
    printf '{"protocol_version":1,"state":"ready","installation_state":"ready","code":"native_setup_ready","supported_host":true,"setup_only":false,"pins":[{"url":"https://example.invalid/test","size_bytes":7,"archive_sha256":"%064d"}]}\n' 0 ;;
  *' --normalized-file '*)
    echo normalized >> "$HOME/trace"
    while [ "$1" != --normalized-file ]; do shift; done
    [ -f "$2" ] && [ ! -L "$2" ] || exit 91
    if [ "$mode" = managed ]; then
      case " $* " in *' --start-managed-service api --start-managed-service web --json '*) ;; *) exit 93;; esac
      case " $* " in *fixture*|*shadowed*) exit 94;; esac
      if grep -Eq 'fixture|shadowed' "$2"; then exit 95; fi
      cp "$2" "$HOME/managed-input"
      echo '{"plan":{"services":{"web":{"active":true},"api":{"active":false}},"enrollment_compatible":true,"diagnostics":[]},"start_refusals":[]}'
      exit 0
    fi
    if [ "$mode" = static ]; then cp "$2" "$HOME/static-input"; fi
    case "$mode" in
      missing) echo '{"plan":{"enrollment_compatible":true,"diagnostics":[]}}';;
      blocked) echo '{"plan":{"enrollment_compatible":false,"diagnostics":[{"severity":"error","code":"privileged_service","field":"services.web","message":"discard-helper-output"}]},"start_refusals":[{"code":"graph_incompatible"}]}' ;;
      *) echo '{"plan":{"enrollment_compatible":true,"diagnostics":[]},"start_refusals":[]}' ;;
    esac ;;
  *' project plan '*)
    echo plan >> "$HOME/trace"
    [ "$mode" != "failed" ] || exit 78
    printf '{"plan":{"namespace":"%064d"}}\n' 1 ;;
  *) echo unexpected >> "$HOME/trace"; exit 90 ;;
esac
"#);
    f
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn preflight_validates_https_settings_without_starting_a_listener() {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    for (source, invalid) in [
        ("environment", false),
        ("machine", false),
        ("partial", true),
        ("bad-port", true),
        ("invalid-machine", true),
        ("partial-over-machine", true),
    ] {
        let mut expected = None;
        for ts in [true, false] {
            let f = sample("ready");
            let mut command = selection(&f, ts);
            let project_root = f.path.join("checkout");
            fs::create_dir(&project_root).unwrap();
            fs::rename(f.path.join(".hack"), project_root.join(".hack")).unwrap();
            command.current_dir(&project_root);
            let binary = f.path.join("unused-caddy");
            f.script(
                "unused-caddy",
                "echo called >> \"$HOME/caddy-calls\"; exit 19",
            );
            let digest = "a".repeat(64);
            let config = f.path.join("cfg");
            command.env("XDG_CONFIG_HOME", &config);
            if source.ends_with("machine") {
                let dir = config.join("hack/native/demo");
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&dir)
                    .unwrap();
                let file = dir.join("settings.json");
                let port = if source == "invalid-machine" {
                    0
                } else {
                    19443
                };
                fs::write(
                    &file,
                    serde_json::json!({
                        "version":1,"projectRoots":[project_root],
                        "https":{"port":port,"caddyBinary":binary,"caddySha256":digest}
                    })
                    .to_string(),
                )
                .unwrap();
                fs::set_permissions(file, fs::Permissions::from_mode(0o600)).unwrap();
            }
            if source != "machine" {
                command.env(
                    "HACK_NATIVE_HTTPS_PORT",
                    if source == "bad-port" {
                        "08443"
                    } else {
                        "18443"
                    },
                );
                if !source.starts_with("partial") {
                    command
                        .env("HACK_NATIVE_CADDY_BINARY", &binary)
                        .env("HACK_NATIVE_CADDY_SHA256", &digest);
                }
            }
            let output = command.arg("--json").output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{source}, ts={ts}");
            assert!(output.stderr.is_empty(), "{source}, ts={ts}");
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            let data = &report["data"];
            assert_eq!(data["runtime_review"]["status"], "completed");
            let blockers = data["blockers"].as_array().unwrap();
            assert_eq!(blockers.len(), usize::from(invalid), "{source}, ts={ts}");
            if invalid {
                assert_eq!(blockers[0]["code"], "native_settings_invalid");
            }
            assert_eq!(
                data["consent_needed"].as_array().unwrap().is_empty(),
                invalid
            );
            assert_eq!(
                fs::read_to_string(f.path.join("trace")).unwrap(),
                "inspect\nplan\nnormalized\n"
            );
            assert!(!f.path.join("calls").exists());
            assert!(!f.path.join("caddy-calls").exists());
            assert!(!report.to_string().contains("unused-caddy"));
            if let Some(previous) = expected {
                assert_eq!(report, previous, "{source}");
            }
            expected = Some(report);
        }
    }
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn explicit_runtime_is_inspected_once_and_checks_the_normalized_input() {
    for mode in [
        "unavailable",
        "malformed",
        "failed",
        "missing",
        "blocked",
        "ready",
    ] {
        let trace = match mode {
            "unavailable" | "malformed" => "inspect\n",
            "failed" => "inspect\nplan\n",
            _ => "inspect\nplan\nnormalized\n",
        };
        for json in [true, false] {
            let mut expected = None;
            for ts in [true, false] {
                let f = sample(mode);
                let mut command = selection(&f, ts);
                if json {
                    command.arg("--json");
                }
                let output = command.output().unwrap();
                assert_eq!(output.status.code(), Some(1), "{mode}");
                assert!(output.stderr.is_empty());
                let text = String::from_utf8(output.stdout).unwrap();
                assert!(!text.contains("discard-helper-output"));
                assert_eq!(
                    fs::read_to_string(f.path.join("trace")).unwrap(),
                    trace,
                    "{mode}"
                );
                assert!(!f.path.join("calls").exists());
                assert!(!fs::read_dir(&f.path).unwrap().flatten().any(|p| {
                    p.file_name()
                        .to_string_lossy()
                        .starts_with("hack-native-preflight-")
                }));
                let report = if json {
                    let body: Value = serde_json::from_str(&text).unwrap();
                    let data = &body["data"];
                    assert_eq!(data["ready"], false);
                    assert_eq!(
                        data["runtime_review"]["status"],
                        match mode {
                            "unavailable" | "malformed" => "skipped",
                            "failed" | "missing" => "unavailable",
                            _ => "completed",
                        }
                    );
                    if mode == "blocked" {
                        assert_eq!(data["blockers"][0]["code"], "privileged_service");
                    }
                    body
                } else {
                    Value::String(text)
                };
                if let Some(previous) = expected {
                    assert_eq!(report, previous, "{mode}");
                }
                expected = Some(report);
            }
        }
    }
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn preflight_reviews_static_ports_volumes_and_environment_without_acquiring_shell_values() {
    for (case, service, extra) in [
        (
            "map",
            "    environment: {APP_MODE: test, COUNT: 3, VERBOSE: false}",
            "",
        ),
        (
            "list",
            "    environment: ['APP_MODE=test', 'EMPTY=', 'ARG=a=b']",
            "",
        ),
        ("port", "    ports: ['127.0.0.1:8787:8787']", ""),
        (
            "volume",
            "    volumes: ['db-data:/var/lib/data']",
            "volumes:\n  db-data: {}",
        ),
        (
            "combined",
            "    environment: {APP_MODE: test}\n    ports: ['127.0.0.1:8787:8787']\n    stop_grace_period: 2s\n    volumes: ['db-data:/var/lib/data:ro']",
            "volumes:\n  db-data: {}",
        ),
    ] {
        let mut expected = None;
        for ts in [true, false] {
            let f = sample("static");
            fs::write(
                f.path.join(".hack/docker-compose.yml"),
                format!(
                    "name: demo\nservices:\n  web:\n    image: busybox:1.37\n{service}\n{extra}\n"
                ),
            )
            .unwrap();
            let output = selection(&f, ts)
                .env("HACK_NATIVE_SHARED_SOURCE", "1")
                .env("APP_MODE", "caller-must-not-win")
                .arg("--json")
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(0), "{case} ts={ts}");
            assert!(output.stderr.is_empty());
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["data"]["ready"], true);
            assert_eq!(report["data"]["runtime_review"]["status"], "completed");
            assert_eq!(
                fs::read_to_string(f.path.join("trace")).unwrap(),
                "inspect\nplan\nnormalized\n"
            );
            assert!(!f.path.join("calls").exists());
            assert!(!report.to_string().contains("caller-must-not-win"));
            let normalized: Value =
                serde_json::from_slice(&fs::read(f.path.join("static-input")).unwrap()).unwrap();
            assert!(!normalized.to_string().contains("caller-must-not-win"));
            let actual = (report, normalized);
            if let Some(previous) = expected {
                assert_eq!(actual, previous, "{case}");
            }
            expected = Some(actual);
        }
    }
}

#[test]
#[ignore = "needs the standard Rust executable with an empty standard identity"]
fn changed_input_after_setup_never_replays_a_probe_or_reports_readiness() {
    let f = sample("changed");
    f.script("hack-cli-compat", "touch \"$HOME/replayed\"; exit 92");
    let output = selection(&f, false).arg("--json").output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let body: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(body["error"]["code"], "E_CONFIG_INVALID");
    assert_eq!(
        fs::read_to_string(f.path.join("trace")).unwrap(),
        "inspect\n"
    );
    assert!(!f.path.join("replayed").exists());
}
