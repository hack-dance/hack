//! Run with an empty standard bundle identity on either host. Both binaries
//! see identical, isolated projects and a Docker stand-in with no real daemon.
#[path = "standard_release/adoption.rs"]
mod adoption;
mod common;
#[path = "standard_release/legacy_commands.rs"]
mod legacy_commands;
#[path = "standard_release/preflight.rs"]
mod preflight;
#[path = "common/retained.rs"]
mod retained;
use common::Fixture;
use serde_json::Value;
use std::{env, fs, path::PathBuf};

fn reference() -> PathBuf {
    assert_eq!(option_env!("HACK_CLI_STANDARD_NATIVE"), Some(""));
    let path =
        PathBuf::from(env::var_os("HACK_CLI_REFERENCE").expect("standard TypeScript reference"));
    assert!(path.is_absolute() && path.is_file());
    path
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn standard_prune_previews_only_the_selected_registration_while_offline() {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let f = Fixture::new();
    let home = f.path.join("state");
    fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
    let path = home.join("projects.json");
    let missing = |name: &str| {
        let root = f.path.join(name);
        serde_json::json!({
            "name":name, "id":format!("id-{name}"), "repoRoot":root,
            "projectDir":root.join(".hack"), "projectDirName":".hack",
            "createdAt":"2026-01-01T00:00:00Z"
        })
    };
    let saved = serde_json::json!({
        "version":1, "projects":[missing("selected"), missing("other")]
    })
    .to_string();
    fs::write(&path, &saved).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    f.script(
        "docker",
        r#"
case "$1" in
  ps|info|version|context|compose) echo offline >&2; exit 1 ;;
  *) touch "$HOME/mutation"; exit 79 ;;
esac"#,
    );
    f.script("hack-cli-compat", r#"touch "$HOME/transfer"; exit 71"#);
    let preview = |mut command: std::process::Command| {
        let out = command
            .env("DOCKER_HOST", "unix:///fixture/no-socket")
            .env("HACK_HOME", &home)
            .args([
                "projects",
                "prune",
                "--project",
                "selected",
                "--dry-run",
                "--json",
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "prune preview exited {}", out.status);
        assert_eq!(fs::read_to_string(&path).unwrap(), saved);
        assert!(!f.path.join("mutation").exists());
        assert!(!f.path.join("transfer").exists());
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["ok"], true);
        let data = &report["data"];
        assert_eq!(data["runtimeOk"], false);
        assert_eq!(data["candidateContainerCount"], 0);
        let entries = data["registryCandidates"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["name"], "selected");
        report
    };
    assert_eq!(preview(f.cmd()), preview(f.command_at(&reference())));
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn standard_exec_checks_inventory_before_dispatching_once() {
    for (mode, accepted) in [("owned", true), ("ambiguous", false), ("changed", false)] {
        for ts in [true, false] {
            let f = project(mode);
            let mut command = if ts {
                f.command_at(&reference())
            } else {
                f.cmd()
            };
            let output = command
                .env("HACK_HOME", f.path.join("state"))
                .env(
                    "DOCKER_HOST",
                    format!("unix://{}/absent.sock", f.path.display()),
                )
                .args(["exec", "app", "--", "tool", "--json", "literal argument"])
                .output()
                .unwrap();
            assert_eq!(
                output.status.success(),
                accepted,
                "{mode} ts={ts} code={:?}",
                output.status.code()
            );
            let calls = fs::read_to_string(f.path.join("calls")).unwrap();
            assert!(calls.lines().any(|line| line.starts_with("info ")));
            let actions = fs::read_to_string(f.path.join("actions")).unwrap_or_default();
            if accepted {
                assert_eq!(actions, "exec\n");
                let args = fs::read_to_string(f.path.join("exec-args")).unwrap();
                assert!(args.ends_with("app\ntool\n--json\nliteral argument\n"));
            } else {
                assert!(actions.is_empty());
                assert!(!f.path.join("exec-args").exists());
            }
        }
    }
}

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
#[test]
#[ignore = "needs a standard TypeScript release on a host without Native support"]
fn selected_native_reports_platform_before_contacting_docker() {
    for authored in [false, true] {
        let f = project("empty");
        let dir = f.path.join(".hack");
        if authored {
            fs::remove_file(dir.join("docker-compose.yml")).unwrap();
            fs::remove_file(dir.join("hack.config.json")).unwrap();
            fs::write(dir.join("hack.project.json"),br#"{"schema_version":1,"name":"demo","runtime":{"engine":"native"},"services":{"app":{"image":"busybox:1.37"}}}"#).unwrap();
        } else {
            fs::write(
                dir.join("hack.config.json"),
                br#"{"name":"demo","runtime":{"engine":"native"}}"#,
            )
            .unwrap();
        }
        let check = |args: &[&str], code: &str| {
            let read = |ts| {
                let mut cmd = if ts {
                    f.command_at(&reference())
                } else {
                    f.cmd()
                };
                let out = cmd
                    .env("HACK_HOME", f.path.join("state"))
                    .env(
                        "DOCKER_HOST",
                        format!("unix://{}/absent.sock", f.path.display()),
                    )
                    .args(args)
                    .output()
                    .unwrap();
                assert_eq!(out.status.code(), Some(1), "ts={ts} {args:?}");
                assert!(!f.path.join("calls").exists());
                assert!(!f.path.join("actions").exists());
                assert!(!f.path.join("state/native-runtime").exists());
                assert!(
                    String::from_utf8_lossy(&out.stdout).contains(code)
                        || String::from_utf8_lossy(&out.stderr).contains(code),
                    "ts={ts} {args:?}"
                );
                (out.stdout, out.stderr)
            };
            assert_eq!(read(false), read(true), "{args:?}");
        };
        let platform = "E_UNSUPPORTED_PLATFORM";
        check(&["status"], platform);
        check(&["status", "--json"], platform);
        if authored {
            check(
                &["native", "prepare-share", "--json"],
                "E_NATIVE_PROJECT_UNSUPPORTED",
            );
            continue;
        }
        for args in [
            &["up", "-d", "--json"][..],
            &["restart", "--wait", "--json"],
            &["down", "--json"],
            &["ps", "--json"],
            &["logs", "--no-follow", "--json"],
            &["logs", "app", "--follow", "--json"],
            &["exec", "app", "--", "tool"],
            &["run", "app", "--", "tool"],
            &["pull", "--json"],
        ] {
            check(args, platform);
        }
        check(
            &["up", "--refresh-images", "--offline", "--json"],
            "E_USAGE",
        );
    }
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn standard_vmm_selection_refuses_before_any_engine_probe() {
    let f = project("clear");
    f.script("hack-cli-compat", "exit 81");
    f.script("override", "touch \"$HOME/component\"; exit 90");
    let binary = f.path.join("override");
    let reference = reference();
    for (key, value, code) in [
        ("HACK_NATIVE_VMM", "smolvm", "E_CONFIG_INVALID"),
        ("HACK_NATIVE_VMM", " hack-vmm", "E_CONFIG_INVALID"),
        (
            "HACK_VMM_BINARY",
            binary.to_str().unwrap(),
            "E_COMPOSE_FAILED",
        ),
    ] {
        for args in [
            &["ps"][..],
            &["status"],
            &["restart"],
            &["up", "-d"],
            &["down"],
            &["config", "get", "runtime.engine"],
            &["exec-sessions"],
            &["global", "status"],
            &["doctor"],
            &["doctor", "--machine"],
            &["projects"],
            &["projects", "prune", "--dry-run"],
        ] {
            let run = |exe: &std::path::Path| {
                let out = f
                    .command_at(exe)
                    .env("HACK_HOME", f.path.join("state"))
                    .env(key, value)
                    .args(args)
                    .arg("--json")
                    .output()
                    .unwrap();
                assert_eq!(out.status.code(), Some(1), "{key} {args:?} {out:?}");
                let body: Value = serde_json::from_slice(&out.stdout).unwrap();
                assert_eq!(body["error"]["code"], code, "{key} {args:?}");
                assert!(!f.path.join("calls").exists());
                assert!(!f.path.join("actions").exists());
                assert!(!f.path.join("component").exists());
                (body, out.stderr)
            };
            assert_eq!(run(&f.binary), run(&reference), "{key} {args:?}");
        }
    }
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn explicit_hack_vmm_preserves_default_selection_and_compose_overrides() {
    let f = project("clear");
    f.script("hack-cli-compat", "exit 81");
    let reference = reference();
    for (vmm, engine) in [("", None), ("hack-vmm", None), ("smolvm", Some("compose"))] {
        let run = |exe: &std::path::Path| {
            let mut command = f.command_at(exe);
            if let Some(engine) = engine {
                command.env("HACK_RUNTIME_BACKEND", engine);
            }
            let out = command
                .env("HACK_HOME", f.path.join("state"))
                .env("HACK_NATIVE_VMM", vmm)
                .args(["config", "get", "runtime.engine", "--json"])
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            let body: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(
                body["data"]["engine_source"],
                if engine.is_some() {
                    "environment"
                } else {
                    "default"
                }
            );
            (body, out.stderr)
        };
        assert_eq!(run(&f.binary), run(&reference));
    }
}

fn project(mode: &str) -> Fixture {
    let f = Fixture::new();
    fs::create_dir(f.path.join("state")).unwrap();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "name: demo\nservices:\n  app: {image: scratch}\nvolumes:\n  data: {}\n",
    )
    .unwrap();
    if matches!(mode, "dotenv" | "layered" | "dynamic" | "late") {
        let text = if mode == "dynamic" {
            "export COMPOSE_PROJECT_NAME=other\n"
        } else {
            "CLI_DOT_732=unpublished-fixture\n"
        };
        fs::write(f.path.join(".hack/.env"), text).unwrap();
    }
    if mode == "layered" {
        fs::write(
            f.path.join(".hack/hack.env.default.yaml"),
            "version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  app:\n    MODE: fixture\n",
        ).unwrap();
    }

    if mode.starts_with("saved-name") || mode == "saved-overlay" || mode.starts_with("overlay-") {
        let same = matches!(
            mode,
            "saved-name-pinned"
                | "saved-name-unpinned"
                | "saved-name-two"
                | "saved-overlay"
                | "overlay-one"
                | "overlay-two"
        );
        let base = if same { "demo" } else { "retained" };
        let internal = f.path.join(".hack/.internal");
        fs::create_dir(&internal).unwrap();
        let mut launch = serde_json::json!({
            "entries": [{
                "composeProject": base,
                "launchComposeBase": base,
                "pinnedComposeBase": base,
                "launchBranch": null,
                "envName": null,
                "updatedAt": "2000-01-01T00:00:00Z"
            }]
        });
        if mode == "saved-name-unpinned" {
            launch["entries"][0]
                .as_object_mut()
                .unwrap()
                .remove("pinnedComposeBase");
        }
        if matches!(mode, "saved-name-two" | "overlay-two") {
            launch["entries"]
                .as_array_mut()
                .unwrap()
                .push(serde_json::json!({
                    "composeProject": "later",
                    "launchComposeBase": "later",
                    "pinnedComposeBase": "later",
                    "launchBranch": null,
                    "envName": null,
                    "updatedAt": "2001-01-01T00:00:00Z"
                }));
        }
        fs::write(internal.join("runtime-state.json"), launch.to_string()).unwrap();
    }
    if matches!(mode, "interpolated" | "saved-name" | "saved-name-dynamic") {
        fs::write(
            f.path.join(".hack/docker-compose.yml"),
            "name: ${FAMILY:-demo}\nservices:\n  app: {image: scratch}\n",
        )
        .unwrap();
    }
    if matches!(mode, "managed-name" | "saved-overlay") {
        fs::write(
            f.path.join(".hack/hack.env.default.yaml"),
            "version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    COMPOSE_PROJECT_NAME: alternate\n",
        ).unwrap();
    }
    if matches!(mode, "branch-clash" | "branch-late" | "branch-peer") {
        let internal = f.path.join(".hack/.internal");
        fs::create_dir(&internal).unwrap();
        fs::write(
            f.path.join(".hack/hack.config.json"),
            r#"{"name":"demo","dev_host":"demo.hack.local"}"#,
        )
        .unwrap();
        let base = if mode == "branch-peer" {
            "neighbor"
        } else {
            "demo--qa"
        };
        let launch = serde_json::json!({"entries":[{
            "composeProject":base,
            "launchComposeBase":base,
            "launchBranch":null,
            "envName":null,
            "updatedAt":"2000-01-01T00:00:00Z"
        }]});
        let record = if mode == "branch-clash" {
            internal.join("runtime-state.json")
        } else {
            f.path.join("during-inventory")
        };
        fs::write(record, launch.to_string()).unwrap();
    }
    if let Some(invalid) = mode.strip_prefix("invalid-") {
        let config = match invalid {
            "minimum" => serde_json::json!({"min_cli_version":"9999.0.0"}),
            "declarations" => serde_json::json!({"tools":{"cloud":{"bins":["cloud-cli"]}}}),
            "required" => {
                serde_json::json!({"min_cli_version":"1.0.0","requires":{"login":{"check":[]}}})
            }
            "open" => serde_json::json!({"open":{"prefer":"other"}}),
            "runner" => serde_json::json!({"lifecycle":{"runner":"unknown"}}),
            "owner" => serde_json::json!({"ownership":{"mode":"shared"}}),
            "overlay" => serde_json::json!({"env":{"defaultOverlay":"///"}}),
            "overlap" => serde_json::json!({"localDirectories":["src/cache","src"]}),
            _ => panic!("unrecognized fixture"),
        };
        fs::write(f.path.join(".hack/hack.config.json"), config.to_string()).unwrap();
    }
    fs::write(f.path.join("scenario"), mode).unwrap();
    f.script("docker",r#"
mode=$(cat "$HOME/scenario")
if [ "${CLI_DOT_732+x}" = x ] || [ "${MODE+x}" = x ];then touch "$HOME/exported"; exit 91;fi
if [ "$1" != info ] && [ -f "$HOME/during-inventory" ]; then
  mv "$HOME/during-inventory" "$HOME/.hack/.internal/runtime-state.json"
fi
if [ "$mode" = late ] && [ "$1" = ps ];then
  echo 'COMPOSE_PROJECT_NAME=switched' > "$HOME/.hack/.env"
fi
echo "$*" >> "$HOME/calls"
case "$1" in
 info) if [ "$mode" = changed ] && [ -f "$HOME/first" ]; then echo changed-id;else touch "$HOME/first";echo daemon-id;fi;;
 container) if test "$mode" = truncated; then printf '%064d 1234\n' 1; fi;;
 ps) case "$mode" in
   owned|both) owner="$HOME/.hack";;
   foreign) owner="$HOME/other";;
   ambiguous) echo '{"ID":"a1","State":"running"}';exit;;
   *) exit 0;;
 esac
 printf '{"ID":"a1","Service":"app","State":"running","Labels":{"com.docker.compose.project.working_dir":"%s"}}\n' "$owner";;
 volume) case "$mode:$*" in
   'volume:volume ls --filter label='*) echo '"demo"';;
   'badvolume:volume ls --filter label='*) echo '"different"';;
   'unlabeled:volume ls --filter name='*) echo demo_data;;
 esac;;
 compose) case " $* " in
   *' version '*) if test "$mode" = legacy;then echo 1.5.4;else echo 2.27.1;fi;;
   *' config '*)
     if [ "$mode" = rendered-branch ];then
       cat >/dev/null
       echo '{"name":"demo","services":{"probe":{"labels":{"hack.compose.configured-name":"demo"}}}}'
     else
       echo '{"name":"demo","services":{"app":{"image":"scratch"}}}'
     fi;;
   *' ps '*)
      if test -e "$HOME/ready" && test -e "$HOME/actions"; then
        printf '{"ID":"a1","Service":"app","State":"running","Labels":{"com.docker.compose.project.working_dir":"%s"}}\n' "$HOME/.hack"
      else echo '[]'; fi;;
   *' exec '*) echo exec >> "$HOME/actions"; printf '%s\n' "$@" > "$HOME/exec-args";;
   *' up --no-start '*) :;;
   *' up '*) echo launch >> "$HOME/actions";;
 esac;;
esac
exit 0
"#);
    if mode == "home" || mode == "both" {
        fs::create_dir(f.path.join("state/native-runtime")).unwrap();
    }
    if mode == "orphan" || mode == "both" {
        fs::create_dir(f.path.join(".hack/.internal")).unwrap();
        fs::write(f.path.join(".hack/.internal/native-receipt"), "").unwrap();
    }
    if mode == "override" {
        fs::write(
            f.path.join(".hack/docker-compose.override.yml"),
            "services: {}\n",
        )
        .unwrap();
    }
    f
}

#[derive(Clone, Copy, Debug)]
enum Registered {
    Compose,
    Native,
    Authored,
}

fn registered_read(ts: bool, compose: bool, kind: Registered, args: &[&str]) -> Value {
    let f = project("empty");
    let checkout = f.path.join("checkout");
    fs::create_dir(&checkout).unwrap();
    let directory = checkout.join(".hack");
    fs::rename(f.path.join(".hack"), &directory).unwrap();
    let config = match kind {
        Registered::Compose => serde_json::json!({"name":"demo"}),
        Registered::Native => {
            fs::write(directory.join("docker-compose.yml"),
                "name: demo\nservices:\n  app:\n    image: scratch\n    labels:\n      caddy: demo.hack.local\n      caddy.reverse_proxy: '{{upstreams 80}}'\n").unwrap();
            serde_json::json!({"name":"demo","runtime":{"engine":"native"}})
        }
        Registered::Authored => {
            fs::remove_file(directory.join("docker-compose.yml")).unwrap();
            fs::remove_file(directory.join("hack.config.json")).unwrap();
            serde_json::json!({"schema_version":1,"name":"demo","runtime":{"engine":"native"},
                "services":{"app":{"image":"busybox:1.37"}}})
        }
    };
    let file = match kind {
        Registered::Authored => "hack.project.json",
        _ => "hack.config.json",
    };
    fs::write(directory.join(file), serde_json::to_vec(&config).unwrap()).unwrap();
    let state = f.path.join("state");
    if compose {
        fs::write(
            state.join("hack.config.json"),
            r#"{"runtime":{"engine":"compose"}}"#,
        )
        .unwrap();
    }
    fs::write(
        state.join("projects.json"),
        serde_json::to_vec(&serde_json::json!({
            "version":1,"projects":[{"name":"demo","id":"id-demo","repoRoot":checkout,
            "projectDirName":".hack","projectDir":directory,"createdAt":"2026-01-01T00:00:00Z"}]
        }))
        .unwrap(),
    )
    .unwrap();
    f.script("tmux", "exit 1");
    let mut command = if ts {
        f.command_at(&reference())
    } else {
        f.cmd()
    };
    let out = command
        .env("HACK_HOME", &state)
        .env(
            "DOCKER_HOST",
            format!("unix://{}/absent.sock", f.path.display()),
        )
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "ts={ts} {kind:?} {args:?}");
    let data: Value = serde_json::from_slice(&out.stdout).unwrap();

    assert!(!f.path.join("actions").exists());
    data
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn branch_listing_binds_only_the_current_checkout() {
    let f = project("empty");
    let state = f.path.join("state");
    let other = f.path.join("other");
    fs::create_dir_all(other.join(".hack")).unwrap();
    fs::write(
        other.join(".hack/hack.config.json"),
        r#"{"name":"other","runtime":{"engine":"native"}}"#,
    )
    .unwrap();
    fs::write(
        other.join(".hack/docker-compose.yml"),
        "services:\n  app: {image: scratch}\n",
    )
    .unwrap();
    let row = |name: &str, root: &std::path::Path| {
        serde_json::json!({"name": name, "id": format!("id-{name}"), "repoRoot": root,
            "projectDirName": ".hack", "projectDir": root.join(".hack"), "createdAt": "2026-01-01T00:00:00Z"})
    };
    fs::write(
        state.join("projects.json"),
        serde_json::to_vec(&serde_json::json!({
            "version": 1, "projects": [row("other", &other), row("dashboard", &f.path)]
        }))
        .unwrap(),
    )
    .unwrap();
    f.script(
        "hack-cli-compat",
        "echo transfer >> \"$HOME/actions\"; exit 42",
    );
    for args in [
        &["projects", "--branch", "qa", "--json"][..],
        &[
            "projects",
            "--observe",
            "--runtime",
            "--branch",
            "qa",
            "--json",
        ],
    ] {
        let read = |binary: &std::path::Path| {
            let out = f
                .command_at(binary)
                .env("HACK_HOME", &state)
                .env(
                    "DOCKER_HOST",
                    format!("unix://{}/absent.sock", f.path.display()),
                )
                .args(args)
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(0), "{binary:?} {args:?}");
            let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
            let data = doc.get("data").unwrap_or(&doc);
            assert!(data["filter"].is_null());
            assert_eq!(data["projects"].as_array().unwrap().len(), 1);
            let row = &data["projects"][0];
            assert_eq!(row["project_id"], "id-dashboard");
            assert_eq!(row["engine"], "compose");
            serde_json::json!([
                data["branch"],
                row["engine_source"],
                row["engine_reason"],
                row["status"],
                row["provider"]
            ])
        };
        assert_eq!(read(&reference()), read(&f.binary));
    }
    assert!(!f.path.join("actions").exists());
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn outside_projects_distinguishes_offline_from_a_missing_bundle() {
    for kind in [Registered::Native, Registered::Authored] {
        for args in [
            &["projects", "--observe", "--no-daemon"][..],
            &[
                "projects",
                "--observe",
                "--runtime",
                "--no-daemon",
                "--project",
                "demo",
            ],
            &[
                "projects",
                "--observe",
                "--runtime",
                "--no-daemon",
                "--summary",
            ],
            &["projects", "--no-daemon"],
        ] {
            let offline = args.contains(&"--observe") && !args.contains(&"--runtime");
            for ts in [true, false] {
                let data = registered_read(ts, false, kind, args);
                let rows = data.get("data").unwrap_or(&data)["projects"]
                    .as_array()
                    .unwrap();
                assert_eq!(rows.len(), 1);
                let row = &rows[0];
                assert_eq!(row["engine"], "native", "{kind:?} {args:?} ts={ts}");
                assert_eq!(row["backend"], "native");
                assert_eq!(row["state"], "unknown");
                assert_eq!(
                    row["state_reason"],
                    if offline {
                        "native-observer-required"
                    } else {
                        "observation-unavailable"
                    }
                );
                assert_eq!(
                    row["services"].as_array().unwrap().len(),
                    usize::from(offline)
                );
            }
        }
    }
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn status_outside_a_checkout_honors_the_configured_compose_machine() {
    let mut expected = None;
    for ts in [true, false] {
        let data = registered_read(ts, true, Registered::Compose, &["status"]);
        let rows = data["projects"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row["name"], "demo");
        assert_eq!(row["engine"], "compose");
        let view = serde_json::json!([
            data["engine"],
            data["engine_source"],
            row["backend"],
            row["state"],
            row["status"],
            row["runtime_status"]
        ]);
        if let Some(old) = expected {
            assert_eq!(view, old);
        }
        expected = Some(view);
    }
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn outside_status_marks_a_native_project_unavailable_without_a_bundle() {
    for compose in [false, true] {
        for ts in [true, false] {
            let data = registered_read(ts, compose, Registered::Native, &["status"]);
            assert_eq!(data["engine"], "compose");
            assert_eq!(
                data["engine_source"],
                if compose { "global" } else { "default" }
            );
            let rows = data["projects"].as_array().unwrap();
            assert_eq!(rows.len(), 1);
            let row = &rows[0];
            assert_eq!(row["engine"], "native");
            assert_eq!(row["engine_source"], "project");
            assert_eq!(row["backend"], "native");
            for key in ["state", "status", "runtime_status"] {
                assert_eq!(row[key], "unknown", "{key} ts={ts}");
            }
            assert_eq!(row["state_reason"], "observation-unavailable");
            for key in ["services", "routes"] {
                assert_eq!(row[key], serde_json::json!([]));
            }
        }
    }
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn outside_status_uses_the_machine_default_without_a_project() {
    let mut expected = None;
    for ts in [true, false] {
        let f = project("empty");
        let outside = f.path.join("outside");
        fs::rename(f.path.join(".hack"), &outside).unwrap();
        f.script("tmux", "exit 1");
        let status = |json: bool| {
            let mut command = if ts {
                f.command_at(&reference())
            } else {
                f.cmd()
            };
            command
                .env("HACK_HOME", f.path.join("state"))
                .env(
                    "DOCKER_HOST",
                    format!("unix://{}/absent.sock", f.path.display()),
                )
                .arg("status");
            if json {
                command.arg("--json");
            }
            command.output().unwrap()
        };
        let out = status(true);
        assert_eq!(out.status.code(), Some(0), "ts={ts}");
        let data: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(data["engine"], "compose");
        assert_eq!(data["engine_source"], "default");
        assert_eq!(data["engine_reason"], "bundle_missing");
        assert_eq!(data["projects"], serde_json::json!([]));
        let human = status(false);
        assert_eq!(human.status.code(), Some(0));
        assert!(out.stderr.is_empty() && human.stderr.is_empty());
        if let Some(bytes) = expected {
            assert_eq!(human.stdout, bytes);
        }
        expected = Some(human.stdout);
        assert!(!f.path.join("actions").exists());
    }
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn outside_status_refuses_native_without_observing_docker_or_opening_a_vm() {
    for (forced, external, logger) in [
        (false, false, ""),
        (true, false, ""),
        (false, true, ""),
        (true, true, "console"),
    ] {
        for json in [true, false] {
            let mut expected = None;
            for ts in [true, false] {
                let f = project("empty");
                fs::rename(f.path.join(".hack"), f.path.join("other")).unwrap();
                let state = f.path.join("state");
                f.script("native-probe", "echo invoked >> \"$HOME/actions\"; exit 91");
                let mut command = if ts {
                    f.command_at(&reference())
                } else {
                    f.cmd()
                };
                if forced {
                    command.env("HACK_RUNTIME_BACKEND", "native");
                } else {
                    fs::write(
                        state.join("hack.config.json"),
                        br#"{"runtime":{"engine":"native"}}"#,
                    )
                    .unwrap();
                }
                if external {
                    command.env("HACK_NATIVE_BINARY", f.path.join("native-probe"));
                }
                command
                    .env("HACK_HOME", &state)
                    .env("HACK_LOGGER", logger)
                    .env(
                        "DOCKER_HOST",
                        format!("unix://{}/absent.sock", f.path.display()),
                    )
                    .arg("status");
                if json {
                    command.arg("--json");
                }
                let out = command.output().unwrap();
                assert_eq!(
                    out.status.code(),
                    Some(1),
                    "ts={ts} forced={forced} external={external}"
                );
                if json {
                    let data: Value = serde_json::from_slice(&out.stdout).unwrap();
                    if external {
                        assert_eq!(data["error"]["code"], "E_USAGE");
                    }
                    assert!(out.stderr.is_empty());
                }
                if let Some((stdout, stderr)) = expected {
                    assert_eq!(out.stdout, stdout);
                    assert_eq!(out.stderr, stderr);
                }
                expected = Some((out.stdout, out.stderr));
                assert!(!f.path.join("calls").exists());
                assert!(!f.path.join("actions").exists());
                assert!(!state.join("native-runtime").exists());
            }
        }
    }
}

fn query(mode: &str, ts: bool, verb: &[&str], backend: Option<&str>) -> (i32, Value, String) {
    let scenario = mode.strip_prefix("prereq-");
    let f = project(scenario.unwrap_or(mode));
    if scenario.is_some() {
        f.script("cloud-cli", "touch \"$HOME/ran-tool\"; exit 79");
        let settings = serde_json::json!({
            "name": "demo",
            "dev_host": "demo.hack.local",
            "min_cli_version": "1.0.0",
            "tools": {"cloud": {"bins": ["cloud-cli"], "install": "Use the project installer."}},
            "requires": {"login": {
                "check": ["cloud-cli", "check"],
                "login": ["cloud-cli", "login"],
                "tools": ["cloud"]
            }}
        });
        fs::write(
            f.path.join(".hack/hack.config.json"),
            serde_json::to_vec(&settings).unwrap(),
        )
        .unwrap();
    }
    let mut command = if ts {
        f.command_at(&reference())
    } else {
        f.cmd()
    };
    command
        .env("HACK_HOME", f.path.join("state"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("HACK_CLI_STANDARD_NATIVE", "off")
        .env("HACK_NO_INTERACTIVE", "1");
    if let Some(value) = backend {
        command.env("HACK_RUNTIME_BACKEND", value);
    }
    if mode == "ambient-name" || mode.starts_with("saved-name-") {
        command.env("COMPOSE_PROJECT_NAME", "alternate");
    }
    // JSON is valid for detached service commands before the service name.
    if let ["exec" | "run", rest @ ..] = verb {
        command.arg(verb[0]).args(["--detach", "--json"]).args(rest);
    } else {
        command.args(verb).arg("--json");
    }
    let out = command.output().unwrap();
    let status = out.status.code().unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    let data = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|_| panic!("{mode} {verb:?} (ts={ts}) exit {status}: {stderr}"));
    assert!(!f.path.join("exported").exists());
    assert!(!f.path.join("ran-tool").exists());
    if matches!(mode, "branch-late" | "branch-peer") {
        assert!(!f.path.join("during-inventory").exists());
    }
    if mode == "branch-clash"
        || mode.starts_with("invalid-")
        || mode.starts_with("saved-name")
        || matches!(
            mode,
            "interpolated" | "ambient-name" | "managed-name" | "saved-overlay"
        )
    {
        assert!(
            !f.path.join("calls").exists(),
            "{mode} (ts={ts}) invoked Docker"
        );
    }
    if mode.starts_with("overlay-") {
        let calls = fs::read_to_string(f.path.join("calls")).unwrap();
        let checked_docker = calls.lines().any(|line| line.starts_with("ps "));
        assert_eq!(checked_docker, mode == "overlay-other", "{mode} (ts={ts})");
    }
    if scenario.unwrap_or(mode) == "changed" {
        let calls = fs::read_to_string(f.path.join("calls")).unwrap();
        assert_eq!(
            calls
                .lines()
                .filter(|line| line.starts_with("info "))
                .count(),
            2
        );
    }
    if status != 0 {
        assert!(!f.path.join("actions").exists());
    }
    (status, data, stderr)
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn machine_and_explicit_engines_match_the_installer_contract() {
    for backend in [None, Some("native"), Some("compose"), Some("invalid")] {
        let get = |ts| {
            query(
                "clear",
                ts,
                &["config", "get", "--global", "runtime.engine"],
                backend,
            )
        };
        let observed = get(false);
        assert_eq!(observed, get(true));
        assert_eq!(observed.0, 0);
        if backend.is_none() {
            assert_eq!(observed.1["data"]["engine_reason"], "bundle_missing");
        }
    }
}

#[test]
#[ignore = "needs an empty standard bundle identity"]
fn malformed_pull_inventory_does_not_select_another_engine() {
    assert_eq!(option_env!("HACK_CLI_STANDARD_NATIVE"), Some(""));
    let f = project("clear");
    for doc in ["services: []\n", "services: [\n"] {
        fs::write(f.path.join(".hack/docker-compose.yml"), doc).unwrap();
        let out = f
            .cmd()
            .env("HACK_HOME", f.path.join("state"))
            .args(["pull", "--json"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["error"]["code"], "E_COMPOSE_FAILED");
        assert!(!f.path.join("calls").exists());
    }
}

#[test]
#[ignore = "needs an empty standard bundle identity"]
fn linked_pull_preserves_the_inventory_owner_on_recheck() {
    assert_eq!(option_env!("HACK_CLI_STANDARD_NATIVE"), Some(""));
    let f = project("ambiguous");
    let alias = f.path.join("checkout");
    std::os::unix::fs::symlink(&f.path, &alias).unwrap();
    let out = f
        .cmd()
        .env("HACK_HOME", f.path.join("state"))
        .args(["pull", "--json", "--path"])
        .arg(alias.join("."))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["error"]["code"], "E_COMPOSE_FAILED");
    let calls = fs::read_to_string(f.path.join("calls")).unwrap();
    assert_eq!(
        calls.lines().filter(|line| line.starts_with("ps ")).count(),
        1
    );
    assert!(!calls.contains(" pull"));
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn inventory_with_declared_prerequisites_never_runs_them() {
    for mode in [
        "prereq-clear",
        "prereq-owned",
        "prereq-volume",
        "prereq-changed",
    ] {
        let select = |ts| query(mode, ts, &["config", "get", "runtime.engine"], None);
        let expected = select(true);
        let actual = select(false);
        assert_eq!(actual, expected, "{mode}");
        match mode {
            "prereq-changed" => assert_eq!(actual.1["error"]["code"], "E_COMPOSE_FAILED"),
            "prereq-clear" => assert_eq!(actual.1["data"]["engine_reason"], "bundle_missing"),
            _ => assert_eq!(actual.1["data"]["engine_reason"], "compose_data"),
        }
    }
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn local_commands_with_declared_prerequisites_never_run_them() {
    for mode in ["prereq-clear", "prereq-volume"] {
        for backend in [Some("compose"), None] {
            for verb in ["pull", "ps"] {
                let check = |ts| query(mode, ts, &[verb], backend);
                let expected = check(true);
                assert_eq!(expected.0, 0, "{mode} {backend:?} {verb} {expected:?}");
                assert_eq!(check(false), expected, "{mode} {backend:?} {verb}");
            }
        }
    }
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn project_data_and_inconclusive_inventory_have_one_owner() {
    for mode in [
        "clear",
        "owned",
        "foreign",
        "ambiguous",
        "changed",
        "volume",
        "badvolume",
        "unlabeled",
        "override",
        "home",
        "both",
        "orphan",
    ] {
        let get = |ts| query(mode, ts, &["config", "get", "runtime.engine"], None);
        let observed = get(false);
        assert_eq!(observed, get(true), "{mode}");
        let valid = matches!(mode, "clear" | "owned" | "volume");
        assert_eq!(observed.0, if valid { 0 } else { 1 }, "{mode}");
        if valid {
            assert_eq!(
                observed.1["data"]["engine_reason"],
                if mode == "clear" {
                    "bundle_missing"
                } else {
                    "compose_data"
                }
            );
        } else {
            assert_eq!(observed.1["error"]["code"], "E_COMPOSE_FAILED");
        }
    }
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn unverified_start_never_reaches_compose() {
    for mode in ["legacy", "foreign", "both", "home"] {
        let get = |ts| query(mode, ts, &["up", "-d"], None);
        let observed = get(false);
        assert_eq!(observed, get(true), "{mode}");
        assert_eq!(observed.0, 1);
    }
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn authored_selection_precedes_start_and_never_uses_unverified_docker() {
    let run = |scenario: &str, verb: &[&str], ts: bool| {
        let f = Fixture::new();
        fs::create_dir(f.path.join("state")).unwrap();
        fs::write(f.path.join(".hack/hack.config.json"),
            r#"{"schema_version":1,"name":"demo","services":{"web":{"image":"example/web:1","pull_policy":"never"}}}"#).unwrap();
        if matches!(scenario, "home" | "project") {
            fs::create_dir(f.path.join("state/native-runtime")).unwrap();
        }
        if matches!(scenario, "project" | "orphan") {
            fs::create_dir(f.path.join(".hack/.internal")).unwrap();
            fs::write(f.path.join(".hack/.internal/native-previous"), "").unwrap();
        }
        fs::write(f.path.join("scenario"), scenario).unwrap();
        fs::write(f.path.join("calls"), "").unwrap();
        f.script(
            "docker",
            r#"
echo "$*" >> "$HOME/calls"
test "$PWD" = "$HOME" || exit 80
case "$*" in
  'info --format {{.ID}}')
    case "$(cat scenario)" in
      absent) exit 1;;
      invalid) echo null;exit;;
      noisy) echo warn >&2;;
    esac
    echo daemon-id;;
  'compose version --short')
    case "$(cat scenario)" in
      legacy) echo v1.29.2;;
      warn) echo v2.29.8;echo warn >&2;;
      *) echo v2.29.8-desktop.1;;
    esac;;
  *) echo dispatched > "$HOME/unexpected";exit 91;;
esac
"#,
        );
        let mut command = if ts {
            f.command_at(&reference())
        } else {
            f.cmd()
        };
        let result = command
            .env("HACK_HOME", f.path.join("state"))
            .env("HACK_NO_INTERACTIVE", "1")
            .env(
                "DOCKER_HOST",
                format!("unix://{}/offline.sock", f.path.display()),
            )
            .args(verb)
            .arg("--json")
            .output()
            .unwrap();
        assert!(!f.path.join("unexpected").exists(), "{scenario} {verb:?}");
        let calls = fs::read_to_string(f.path.join("calls")).unwrap();
        let doc: Value = serde_json::from_slice(&result.stdout).expect("JSON response");
        (result.status.code().unwrap(), doc, result.stderr, calls)
    };
    for scenario in [
        "clear", "home", "project", "orphan", "legacy", "absent", "invalid", "noisy", "warn",
    ] {
        for verb in [
            &["ps"][..],
            &["config", "get", "runtime.engine"],
            &["up", "unknown", "-d"],
        ] {
            let rust = run(scenario, verb, false);
            let reference = run(scenario, verb, true);
            assert_eq!(rust, reference, "{scenario} {verb:?}");
            let expected = if verb[0] != "up" || matches!(scenario, "orphan" | "project") {
                0
            } else if matches!(scenario, "absent" | "noisy" | "invalid") {
                1
            } else {
                2
            };
            assert_eq!(rust.3.lines().count(), expected, "{scenario} {verb:?}");
            if verb[0] == "up" {
                assert_eq!(rust.0, 1);
                assert_eq!(
                    rust.1["error"]["code"],
                    if scenario == "clear" {
                        "E_USAGE"
                    } else {
                        "E_COMPOSE_FAILED"
                    }
                );
            }
        }
    }
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn scoped_runtime_observation_retains_the_engine_reason() {
    for mode in ["clear", "volume"] {
        let f = project(mode);
        // A normal listing refreshes the current registration from disk.
        // Keep it aligned with the selector while comparing both CLIs.
        fs::write(f.path.join(".hack/hack.config.json"), r#"{"name":"demo"}"#).unwrap();
        let registry = serde_json::json!({"version":1,"projects":[{
            "id":"demo-id","name":"demo","repoRoot":f.path,"projectDir":f.path.join(".hack"),"projectDirName":".hack","createdAt":"2026-01-01T00:00:00.000Z"
        }]});
        fs::write(
            f.path.join("state/projects.json"),
            serde_json::to_vec(&registry).unwrap(),
        )
        .unwrap();
        let run = |ts: bool, live: bool, named: bool, observe: bool| {
            let mut cmd = if ts {
                f.command_at(&reference())
            } else {
                f.cmd()
            };
            cmd.env("HACK_HOME", f.path.join("state"))
                .env(
                    "DOCKER_HOST",
                    format!("unix://{}", f.path.join("absent.sock").display()),
                )
                .args(["projects", "--json", "--no-daemon"]);
            if observe {
                cmd.arg("--observe");
            }
            if named {
                cmd.args(["--project", "demo"]);
            }
            if observe && live {
                cmd.arg("--runtime");
            }
            let out = cmd.output().unwrap();
            assert!(
                out.status.success(),
                "{mode} ts={ts} live={live} observe={observe} named={named} exit={}",
                out.status
            );
            let data: Value = serde_json::from_slice(&out.stdout).unwrap();
            let row = &data.get("data").unwrap_or(&data)["projects"][0];
            assert_eq!(row["name"], "demo");
            assert_eq!(row["engine"], "compose");
            assert_eq!(row["engine_source"], "default");
            if live && named {
                assert_eq!(
                    row["engine_reason"],
                    if mode == "volume" {
                        "compose_data"
                    } else {
                        "bundle_missing"
                    }
                );
            } else {
                assert!(row.get("engine_reason").is_none());
            }
            row.clone()
        };
        for (live, observe) in [(false, true), (true, true), (true, false)] {
            for named in [true, false] {
                let observed = run(false, live, named, observe);
                assert_eq!(
                    observed,
                    run(true, live, named, observe),
                    "{mode} live={live} named={named} observe={observe}"
                );
            }
        }
        for detail in [None, Some("--details"), Some("--meta")] {
            let listing = |ts: bool| {
                let mut cmd = if ts {
                    f.command_at(&reference())
                } else {
                    f.cmd()
                };
                cmd.env("HACK_HOME", f.path.join("state"))
                    .env(
                        "DOCKER_HOST",
                        format!("unix://{}", f.path.join("absent.sock").display()),
                    )
                    .args(["projects", "--project", "demo", "--no-daemon"]);
                if let Some(flag) = detail {
                    cmd.arg(flag);
                }
                let out = cmd.output().unwrap();
                assert!(
                    out.status.success(),
                    "{mode} ts={ts} {detail:?} exit={}",
                    out.status
                );
                let text = String::from_utf8(out.stdout).unwrap();
                assert!(text.contains("demo"));
                (text, String::from_utf8(out.stderr).unwrap())
            };
            assert_eq!(listing(false), listing(true), "{mode} {detail:?}");
        }
        assert!(!f.path.join("actions").exists());
    }
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn invalid_project_settings_stop_before_automatic_inventory() {
    for reason in [
        "open",
        "runner",
        "owner",
        "overlay",
        "overlap",
        "minimum",
        "declarations",
        "required",
    ] {
        let mode = format!("invalid-{reason}");
        for args in [
            &["config", "get", "runtime.engine"][..],
            &["up", "-d"],
            &["pull"],
            &["ps"],
            &["restart"],
        ] {
            let get = |ts| query(&mode, ts, args, None);
            let expected = get(true);
            assert_eq!(expected.0, 1, "{reason} {args:?} {expected:?}");
            assert_eq!(
                expected.1["error"]["code"], "E_COMPOSE_FAILED",
                "{reason} {args:?}"
            );
            assert_eq!(get(false), expected, "{reason} {args:?}");
        }
    }
}

#[test]
#[ignore = "needs an empty standard identity"]
fn inventory_rechecks_a_branch_label_after_the_docker_probe() {
    let peer = query("branch-peer", false, &["ps", "--branch", "qa"], None);
    assert_eq!(peer.0, 0, "{peer:?}");
    assert_eq!(peer.1["composeProject"], "demo--qa");
    let out = query("branch-late", false, &["ps", "--branch", "qa"], None);
    assert_eq!(out.0, 1, "{out:?}");
    assert_eq!(out.1["error"]["code"], "E_COMPOSE_FAILED", "{out:?}");
}

fn conflicting_branch_commands() -> [&'static [&'static str]; 11] {
    [
        &["files", "ls", "--branch", "qa", "app", "/srv"],
        &["files", "cat", "--branch", "qa", "app", "/srv/sample.txt"],
        &["up", "--branch", "qa", "--env", "default"],
        &["restart", "--branch", "qa", "--env", "default"],
        &["up", "--branch", "qa"],
        &["restart", "--branch", "qa"],
        &["down", "--branch", "qa"],
        &["ps", "--branch", "qa"],
        &["logs", "--no-follow", "--branch", "qa"],
        &["exec", "--branch", "qa", "app", "true"],
        &["run", "--branch", "qa", "app", "true"],
    ]
}

#[test]
fn compose_rechecks_the_branch_label_after_preparing_a_command() {
    for mode in ["branch-late", "branch-peer"] {
        let conflict = mode == "branch-late";
        for verb in ["run", "exec"] {
            let f = project(mode);
            let mut cli = f.cmd();
            cli.env("HACK_HOME", f.path.join("state"))
                .env("HACK_RUNTIME_BACKEND", "compose")
                .env("HACK_NO_INTERACTIVE", "1")
                .args([verb, "--branch", "qa"]);
            if verb == "exec" {
                // Its Compose ps sees no running service. Only a changing
                // label should win over that service-level error.
                cli.args(["--detach", "--json"]);
            }
            let out = cli.args(["app", "true"]).output().unwrap();
            let case = format!("{mode} {verb}");
            assert!(
                !f.path.join("during-inventory").exists(),
                "{case} missed probe"
            );
            assert!(
                f.path.join(".hack/.internal/runtime-state.json").exists(),
                "{case}"
            );
            let calls = fs::read_to_string(f.path.join("calls")).unwrap();
            assert!(!calls.is_empty(), "{case}");
            if verb == "exec" {
                assert_eq!(out.status.code(), Some(1), "{case}");
                let data: Value = serde_json::from_slice(&out.stdout).unwrap();
                assert_eq!(
                    data["error"]["code"],
                    if conflict {
                        "E_COMPOSE_FAILED"
                    } else {
                        "E_USAGE"
                    },
                    "{case}"
                );
                assert!(!f.path.join("actions").exists(), "{case}");
            } else {
                assert_eq!(
                    out.status.code(),
                    Some(if conflict { 1 } else { 0 }),
                    "{case}"
                );
                assert_eq!(
                    calls.lines().filter(|line| line.contains(" run ")).count(),
                    usize::from(!conflict),
                    "{case}"
                );
            }
        }
    }
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn file_browser_rechecks_a_rendered_label_before_looking_up_a_replica() {
    let reference = reference();
    for ts in [true, false] {
        let f = project("branch-clash");
        fs::write(
            f.path.join(".hack/docker-compose.yml"),
            "name: ${FAMILY:-demo}\nservices:\n  app: {image: scratch}\n",
        )
        .unwrap();
        fs::write(f.path.join("scenario"), "rendered-branch").unwrap();
        let mut command = if ts {
            f.command_at(&reference)
        } else {
            f.cmd()
        };
        let out = command
            .env("HACK_HOME", f.path.join("state"))
            .env("HACK_RUNTIME_BACKEND", "compose")
            .env("HACK_NO_INTERACTIVE", "1")
            .args(["files", "ls", "--branch", "qa", "app", "/srv", "--json"])
            .output()
            .unwrap();
        let calls = fs::read_to_string(f.path.join("calls")).unwrap();
        assert_eq!(calls.lines().count(), 1, "ts={ts}");
        assert!(calls.contains(" config "), "ts={ts}");
        assert!(!f.path.join("actions").exists());
        assert_eq!(out.status.code(), Some(1), "ts={ts}");
        let data: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(data["error"]["code"], "E_USAGE", "ts={ts}");
        assert_eq!(
            data["error"]["message"], "Saved runtime state has an ambiguous Compose project name.",
            "ts={ts}"
        );
    }
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn compose_commands_cannot_target_a_branch_label_claimed_by_a_base() {
    let reference = reference();
    for args in conflicting_branch_commands() {
        for ts in [true, false] {
            let f = project("branch-clash");
            let record = f.path.join(".hack/.internal/runtime-state.json");
            let before = fs::read(&record).unwrap();
            let mut command = if ts {
                f.command_at(&reference)
            } else {
                f.cmd()
            };
            command
                .env("HACK_HOME", f.path.join("state"))
                .env("HACK_RUNTIME_BACKEND", "compose")
                .env("HACK_NO_INTERACTIVE", "1")
                .args(args);
            let human = matches!(args[0], "exec" | "run");
            if !human {
                command.arg("--json");
            }
            let out = command.output().unwrap();
            let case = format!("{args:?} (ts={ts})");
            assert_eq!(fs::read(&record).unwrap(), before, "{case}");
            assert!(!f.path.join("actions").exists(), "{case}");
            if args[0] == "ps" {
                // Explicit Compose status is a label lookup, independent
                // of the saved lifecycle owner.
                assert!(out.status.success(), "{case}");
                let data: Value = serde_json::from_slice(&out.stdout).unwrap();
                assert_eq!(data["composeProject"], "demo--qa", "{case}");
                continue;
            }
            assert!(!f.path.join("calls").exists(), "{case} invoked Docker");
            assert_eq!(out.status.code(), Some(1), "{case}");
            let message = "Saved runtime state has an ambiguous Compose project name.";
            if human {
                assert!(
                    String::from_utf8_lossy(&out.stderr).contains(message),
                    "{case}"
                );
                assert!(out.stdout.is_empty(), "{case}");
            } else {
                let data: Value = serde_json::from_slice(&out.stdout).unwrap();
                assert_eq!(data["error"]["code"], "E_USAGE", "{case}");
                assert_eq!(data["error"]["message"], message, "{case}");
            }
        }
    }
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn automatic_selection_cannot_use_a_base_launch_as_a_branch() {
    for args in conflicting_branch_commands() {
        let check = |ts| query("branch-clash", ts, args, None);
        let expected = check(true);
        assert_eq!(expected.0, 1, "{args:?} {expected:?}");
        assert_eq!(
            expected.1["error"]["code"], "E_COMPOSE_FAILED",
            "{args:?} {expected:?}"
        );
        assert_eq!(check(false), expected, "{args:?}");
    }
}

#[test]
fn requested_dispatch_rechecks_a_fresh_name_before_start() {
    for verb in ["up", "restart", "down", "run", "exec"] {
        let f = project("overlay-other");
        let record = f.path.join(".hack/.internal/runtime-state.json");
        let mut incoming: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
        incoming["entries"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "composeProject":"demo","launchComposeBase":"demo","launchBranch":null,
                "envName":"staging","updatedAt":"2026-04-07T09:00:00Z"
            }));
        fs::write(f.path.join("during-inventory"), incoming.to_string()).unwrap();
        fs::write(
            f.path.join(".hack/hack.config.json"),
            r#"{"name":"demo","dev_host":"demo.hack.local"}"#,
        )
        .unwrap();
        let mut cli = f.cmd();
        cli.env("HACK_HOME", f.path.join("state"))
            .env("HACK_NO_INTERACTIVE", "1")
            .env("HACK_RUNTIME_BACKEND", "compose")
            .env("HACK_COMPOSE_STARTUP_TIMEOUT_MS", "1000")
            .args([verb, "--env", "default"]);
        match verb {
            "exec" => cli.args(["--detach", "--json", "app", "true"]),
            "run" => cli.args(["app", "true"]),
            "up" => cli.args(["--detach", "--json"]),
            _ => cli.arg("--json"),
        };
        let out = cli.output().unwrap();
        let calls = fs::read_to_string(f.path.join("calls")).unwrap_or_default();
        let current: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
        let effects = calls
            .lines()
            .filter(|s| {
                s.starts_with("compose ")
                    && s.split_whitespace()
                        .any(|a| matches!(a, "up" | "run" | "down" | "exec"))
            })
            .count();
        assert_eq!(out.status.code(), Some(1), "{verb}");
        assert!(
            !calls.is_empty() && !f.path.join("during-inventory").exists(),
            "{verb} missed probe"
        );
        assert_eq!(current, incoming, "{verb} replaced the new launch");
        assert_eq!(effects, 0, "{verb} dispatched after the change");
    }
}

fn check_requested_launch(mode: &str, branch: bool, verb: &str, ts: bool) {
    let f = project(mode);
    fs::write(
        f.path.join(".hack/hack.config.json"),
        r#"{"name":"demo","dev_host":"demo.hack.local"}"#,
    )
    .unwrap();
    let record = f.path.join(".hack/.internal/runtime-state.json");
    let mut before: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    let entries = before["entries"].as_array_mut().unwrap();
    // The current name either has an older launch with a different
    // overlay, or has no launch. The newest entry is never the target.
    entries[0]["envName"] = "staging".into();
    if branch {
        for row in entries.iter_mut() {
            row["launchBranch"] = "qa".into();
            row["composeProject"] =
                format!("{}--qa", row["launchComposeBase"].as_str().unwrap()).into();
        }
    }
    let neighbor = entries.last().unwrap().clone();
    fs::write(&record, before.to_string()).unwrap();
    fs::write(f.path.join("ready"), "").unwrap();
    let mut command = if ts {
        f.command_at(&reference())
    } else {
        f.cmd()
    };
    command
        .env("HACK_HOME", f.path.join("state"))
        .env("HACK_RUNTIME_BACKEND", "compose")
        .env("HACK_NO_INTERACTIVE", "1")
        .env("HACK_COMPOSE_STARTUP_TIMEOUT_MS", "5000")
        .args([
            verb,
            "--env",
            if mode == "overlay-other" {
                "base"
            } else {
                "default"
            },
        ]);
    if branch {
        command.args(["--branch", "qa"]);
    }
    match verb {
        "exec" | "run" => command.args(["app", "true"]),
        "up" => command.args(["--detach", "--json"]),
        _ => command.arg("--json"),
    };
    let out = command.output().unwrap();
    let calls = fs::read_to_string(f.path.join("calls")).unwrap_or_default();
    let label = if branch { "demo--qa" } else { "demo" };
    let case = format!("{verb} {mode} {label} (ts={ts})");
    let refused = mode == "overlay-two" && verb == "exec";
    assert_eq!(out.status.code(), Some(i32::from(refused)), "{case}");
    if refused {
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("running stack uses env staging"),
            "{case}"
        );
        assert!(calls.is_empty(), "{case}");
    }
    let op = if verb == "restart" { "up" } else { verb };
    let mut effects = 0;
    for line in calls.lines().filter(|s| s.starts_with("compose ")) {
        let args = line.split_whitespace().collect::<Vec<_>>();
        if let Some(i) = args.iter().position(|&arg| arg == "-p") {
            assert_eq!(args.get(i + 1), Some(&label), "{case}");
        } else if branch && args.contains(&op) {
            panic!("{case} dispatched without a branch");
        }
        if args.contains(&op) && !args.contains(&"--no-start") {
            effects += 1;
        }
    }
    assert_eq!(effects, usize::from(!refused), "{case}");
    let after: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    let rows = after["entries"].as_array().unwrap();
    assert!(rows.contains(&neighbor), "{case}");
    if matches!(verb, "exec" | "run") {
        assert_eq!(after, before, "{case}");
    } else {
        assert_eq!(rows.len(), if verb == "down" { 1 } else { 2 }, "{case}");
        assert_eq!(
            rows.iter().any(|r| r["composeProject"] == label),
            verb != "down",
            "{case}"
        );
    }
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn requested_dispatch_resolves_current_compose_launch() {
    for mode in ["overlay-two", "overlay-other"] {
        for branch in [false, true] {
            for verb in ["exec", "run", "down", "up", "restart"] {
                for ts in [true, false] {
                    check_requested_launch(mode, branch, verb, ts);
                }
            }
        }
    }
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn requested_environment_uses_the_exact_current_literal_copy() {
    for mode in [
        "clear",
        "volume",
        "overlay-one",
        "overlay-two",
        "overlay-other",
    ] {
        let check = |ts| query(mode, ts, &["pull", "--env", "default"], None);
        let expected = check(true);
        assert_eq!(expected.0, 0, "{mode} {expected:?}");
        assert_eq!(check(false), expected, "{mode}");
    }
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn requested_environment_does_not_reuse_a_pin_for_an_unresolved_name() {
    for mode in [
        "saved-name-pinned",
        "saved-name-unpinned",
        "saved-name-two",
        "saved-name-changed",
        "saved-name-dynamic",
        "saved-overlay",
    ] {
        let check = |ts| query(mode, ts, &["pull", "--env", "default"], None);
        let expected = check(true);
        assert_eq!(expected.0, 1, "{mode} {expected:?}");
        assert_eq!(
            expected.1["error"]["code"], "E_COMPOSE_FAILED",
            "{mode} {expected:?}"
        );
        assert_eq!(check(false), expected, "{mode}");
    }
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn dynamic_project_names_never_export_the_interpolation_environment_to_inventory() {
    for mode in ["interpolated", "ambient-name", "managed-name"] {
        let select = |ts| query(mode, ts, &["config", "get", "runtime.engine"], None);
        let expected = select(true);
        assert_eq!(expected.0, 1, "{mode} {expected:?}");
        assert_eq!(expected.1["error"]["code"], "E_COMPOSE_FAILED", "{mode}");
        assert_eq!(select(false), expected, "{mode}");
    }
    for mode in [
        "saved-name-pinned",
        "saved-name-unpinned",
        "saved-name-changed",
        "saved-name-dynamic",
        "saved-name-two",
    ] {
        let get = |ts| query(mode, ts, &["config", "get", "runtime.engine"], None);
        let expected = get(true);
        let actual = get(false);
        assert_eq!(actual, expected, "{mode}");
        if matches!(mode, "saved-name-pinned" | "saved-name-two") {
            assert_eq!(actual.0, 0);
            assert_eq!(actual.1["data"]["engine_reason"], "compose_data");
        } else {
            assert_eq!(actual.0, 1);
            assert_eq!(actual.1["error"]["code"], "E_COMPOSE_FAILED");
        }
    }
    let saved = |ts| query("saved-name", ts, &["config", "get", "runtime.engine"], None);
    let actual = saved(false);
    assert_eq!(actual, saved(true));
    assert_eq!(actual.0, 0);
    assert_eq!(actual.1["data"]["engine_reason"], "compose_data");
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn a_literal_compose_name_allows_local_interpolation_during_inventory() {
    for mode in ["dotenv", "layered", "dynamic"] {
        let select = |ts| query(mode, ts, &["config", "get", "runtime.engine"], None);
        let observed = select(false);
        assert_eq!(observed, select(true), "{mode}");
        if mode == "dynamic" {
            assert_eq!(observed.0, 1);
            assert_eq!(observed.1["error"]["code"], "E_COMPOSE_FAILED");
        } else {
            assert_eq!(observed.0, 0);
            assert_eq!(observed.1["data"]["engine_reason"], "bundle_missing");
        }
    }
    let changed = query("late", false, &["config", "get", "runtime.engine"], None);
    assert_eq!(changed.0, 1);
    assert_eq!(changed.1["error"]["code"], "E_COMPOSE_FAILED");
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn candidate_global_selection_matches_the_launcher_before_any_action() {
    for (mode, args, expected) in [
        (
            "managed",
            &["install", "--plan", "--json"][..],
            "E_PLAN_REFUSED",
        ),
        (
            "conflict",
            &["trust", "--plan", "--json"],
            "E_CONFIG_INVALID",
        ),
        ("conflict", &["up", "--json"], "E_USAGE"),
        (
            "compose",
            &["install", "--plan", "--json"],
            "E_PLAN_REFUSED",
        ),
        (
            "invalid",
            &["status", "--observe", "--json"],
            "E_CONFIG_INVALID",
        ),
        ("missing", &["up", "--json"], "E_CONFIG_INVALID"),
    ] {
        let check = |ts: bool| {
            let f = project("clear");
            let state = f.path.join("state");
            if matches!(mode, "compose" | "invalid") {
                fs::write(
                    state.join("hack.config.json"),
                    serde_json::json!({"runtime":{"engine":mode}}).to_string(),
                )
                .unwrap();
            }
            let mut command = if ts {
                f.command_at(&reference())
            } else {
                f.cmd()
            };
            command
                .env("HACK_HOME", state)
                .env("HACK_EXECUTION_MODE", "slim")
                .env("HACK_CANDIDATE_DEFAULT", "native")
                .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
                .env("HACK_CANDIDATE_CLI_HOME", f.path.join("next-cli"))
                .env("HACK_CANDIDATE_NATIVE_HOME", f.path.join("managed"));
            if mode != "missing" {
                command.env("HACK_NATIVE_BINARY", f.path.join("not-installed"));
            }
            if matches!(mode, "compose" | "conflict") {
                command.env("HACK_NATIVE_HOME", f.path.join("other"));
            }
            let out = command
                .args(["--no-interactive", "global"])
                .args(args)
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(1), "{mode} {args:?} ts={ts}");
            assert!(out.stderr.is_empty());
            for name in ["calls", "actions", "next-cli", "managed"] {
                assert!(!f.path.join(name).exists(), "{mode} {name} ts={ts}");
            }
            let result: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(result["error"]["code"], expected);
            result
        };
        assert_eq!(check(false), check(true), "{mode} {args:?}");
    }
}

fn candidate(mode: &str, ts: bool, args: &[&str]) -> (i32, Value, bool) {
    let f = project(mode);
    let mut c = if ts {
        f.command_at(&reference())
    } else {
        f.cmd()
    };
    let out = c
        .env("HACK_CANDIDATE_DEFAULT", "native")
        .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
        .env("HACK_CANDIDATE_CLI_HOME", f.path.join("next-cli"))
        .env(
            "HACK_CANDIDATE_NATIVE_HOME",
            f.path.join("state/native-runtime"),
        )
        .env("HACK_HOME", f.path.join("state"))
        .env("HACK_NATIVE_BINARY", f.path.join("not-installed"))
        .env(
            "DOCKER_HOST",
            format!("unix://{}", f.path.join("unused.sock").display()),
        )
        .env("HACK_NO_INTERACTIVE", "1")
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    let code = out.status.code().unwrap();
    assert!(!f.path.join("actions").exists());
    assert!(!f.path.join("next-cli").exists());
    let calls = fs::read_to_string(f.path.join("calls")).unwrap_or_default();
    let data = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|_| panic!("candidate {mode}, exit {code}, non-JSON"));
    (code, data, calls.lines().any(|s| s.starts_with("compose ")))
}
#[test]
#[ignore = "requires an empty standard identity and matching TypeScript reference"]
fn candidate_config_read_observes_data_without_starting_either_engine() {
    for mode in [
        "clear",
        "owned",
        "volume",
        "ambiguous",
        "changed",
        "badvolume",
        "unlabeled",
    ] {
        let args = &["config", "get", "runtime.engine"];
        let actual = candidate(mode, false, args);
        let expected = candidate(mode, true, args);
        assert_eq!(actual, expected, "{mode}");
        assert!(!actual.2, "{mode}");
        match mode {
            "clear" => assert_eq!(actual.1["data"]["engine"], "native"),
            "owned" | "volume" => assert_eq!(actual.1["data"]["engine"], "compose"),
            _ => assert_eq!(actual.1["error"]["code"], "E_COMPOSE_FAILED"),
        }
    }
}

#[test]
fn candidate_inventory_rejects_ambiguous_or_changing_data_before_start() {
    for mode in ["ambiguous", "changed", "badvolume", "unlabeled", "both"] {
        let (code, data, dispatched) = candidate(mode, false, &["up"]);
        assert_eq!(code, 1, "{mode}");
        assert_eq!(data["error"]["code"], "E_COMPOSE_FAILED", "{mode}");
        assert!(!dispatched);
    }
}
#[test]
fn candidate_keeps_existing_container_or_volume_data_on_compose() {
    for mode in ["owned", "volume"] {
        let (code, data, dispatched) = candidate(mode, false, &["ps"]);
        assert_eq!(code, 0, "{mode}");
        assert!(dispatched, "{mode}");
        assert_eq!(data["project"], "demo");
        assert_eq!(data["composeProject"], "demo");
        assert_eq!(data["items"], serde_json::json!([]));
    }
}
#[test]
#[ignore = "requires an empty standard identity and matching TypeScript reference"]
fn candidate_inventory_agrees_with_the_typescript_launcher() {
    for mode in [
        "ambiguous",
        "changed",
        "badvolume",
        "unlabeled",
        "owned",
        "volume",
    ] {
        let verb = if matches!(mode, "owned" | "volume") {
            "ps"
        } else {
            "up"
        };
        let (code, actual, dispatched) = candidate(mode, false, &[verb]);
        let (expected, other, called) = candidate(mode, true, &[verb]);
        assert_eq!((code, dispatched), (expected, called), "{mode}");
        if code != 0 {
            assert_eq!(actual["error"], other["error"], "{mode}");
        } else {
            assert_eq!(actual, other, "{mode}");
        }
    }
}

#[test]
#[ignore = "requires an empty standard identity and matching TypeScript reference"]
fn fresh_init_uses_the_destination_and_the_same_default_engine() {
    for format in ["--compose", "--native"] {
        for engine in [None, Some("native"), Some("compose")] {
            let run = |ts: bool| {
                let f = Fixture::new();
                let app = f.path.join("app");
                fs::create_dir(&app).unwrap();
                fs::create_dir(f.path.join("state")).unwrap();
                fs::write(app.join("package.json"), "{}").unwrap();
                if let Some(engine) = engine {
                    fs::write(
                        f.path.join("state/hack.config.json"),
                        serde_json::json!({"runtime":{"engine":engine}}).to_string(),
                    )
                    .unwrap();
                }
                let here = f.path.join("caller/.hack");
                fs::create_dir_all(&here).unwrap();
                fs::write(here.join("docker-compose.yml"), "services: {}\n").unwrap();
                let opposite = if engine == Some("native") {
                    "compose"
                } else {
                    "native"
                };
                fs::write(
                    here.join("hack.config.json"),
                    serde_json::json!({"name":"caller","runtime":{"engine":opposite}}).to_string(),
                )
                .unwrap();
                f.script("docker", "touch \"$HOME/called\";exit 99");
                let mut cmd = if ts {
                    f.command_at(&reference())
                } else {
                    f.cmd()
                };
                let out = cmd
                    .current_dir(f.path.join("caller"))
                    .env("HACK_HOME", f.path.join("state"))
                    .env("HACK_NO_INTERACTIVE", "1")
                    .args([
                        "init", "--auto", "--manual", "--name", "fresh", format, "--path",
                    ])
                    .arg(&app)
                    .output()
                    .unwrap();
                assert!(
                    out.status.success(),
                    "ts={ts} {format} {engine:?} {}",
                    out.status
                );
                assert!(!f.path.join("called").exists());
                let dir = app.join(".hack");
                let config: Value =
                    serde_json::from_slice(&fs::read(dir.join("hack.config.json")).unwrap())
                        .unwrap();
                assert_eq!(config["name"], "fresh");
                if format == "--native" {
                    assert_eq!(
                        config["services"]["app"]["mounts"][0]["access"],
                        if engine == Some("native") {
                            "read-only"
                        } else {
                            "read-write"
                        }
                    );
                } else {
                    let model: Value = serde_yaml_ng::from_str(
                        &fs::read_to_string(dir.join("docker-compose.yml")).unwrap(),
                    )
                    .unwrap();
                    assert_eq!(
                        model["services"]["app"]["healthcheck"].is_object(),
                        engine == Some("native")
                    );
                    return model;
                }
                config
            };
            let actual = run(false);
            assert_eq!(actual, run(true), "{format} {engine:?}");
        }
    }
}

#[test]
#[ignore = "requires an empty standard identity and matching TypeScript reference"]
fn existing_init_observes_only_the_destination_and_refuses_ambiguous_data() {
    for mode in [
        "clear", "owned", "volume", "changed", "both", "pinned", "invalid",
    ] {
        let run = |ts: bool| {
            let f = project(mode);
            if mode == "invalid" {
                fs::write(f.path.join(".hack/hack.env.default.yaml"), "{}\n").unwrap();
            }
            let caller = f.path.join("other/.hack");
            fs::create_dir_all(&caller).unwrap();
            fs::write(caller.join("docker-compose.yml"), "services: {}\n").unwrap();
            fs::write(
                caller.join("hack.config.json"),
                r#"{"runtime":{"engine":"native"}}"#,
            )
            .unwrap();
            let cfg = f.path.join(".hack/hack.config.json");
            if mode == "pinned" {
                fs::write(&cfg, r#"{"name":"demo","runtime":{"engine":"compose"}}"#).unwrap();
            }
            let before = fs::read(&cfg).unwrap();
            let mut cmd = if ts {
                f.command_at(&reference())
            } else {
                f.cmd()
            };
            let out = cmd
                .current_dir(caller.parent().unwrap())
                .env("HACK_HOME", f.path.join("state"))
                .env("HACK_NO_INTERACTIVE", "1")
                .args(["init", "--auto", "--manual", "--compose", "--path"])
                .arg(&f.path)
                .output()
                .unwrap();
            let stderr = String::from_utf8(out.stderr).unwrap();
            let output = String::from_utf8(out.stdout).unwrap();
            assert_eq!(fs::read(&cfg).unwrap(), before);
            let calls = fs::read_to_string(f.path.join("calls")).unwrap_or_default();
            assert!(!f.path.join("actions").exists());
            (
                out.status.code(),
                calls.lines().filter(|l| l.starts_with("info ")).count(),
                stderr.contains("E_COMPOSE_FAILED") || output.contains("E_COMPOSE_FAILED"),
                stderr.contains("E_PROJECT_EXISTS") || output.contains("E_PROJECT_EXISTS"),
            )
        };
        let actual = run(false);
        assert_eq!(actual, run(true), "{mode}");
        assert_eq!(actual.0, Some(1), "{mode}");
        let refused = matches!(mode, "changed" | "both" | "invalid");
        assert_eq!((actual.2, actual.3), (refused, !refused), "{mode}");
        if matches!(mode, "pinned" | "invalid") {
            assert_eq!(actual.1, 0);
        }
        if mode == "changed" {
            assert_eq!(actual.1, 2);
        }
    }
}

#[test]
#[ignore = "requires an empty standard identity and matching TypeScript reference"]
fn legacy_read_evidence_uses_the_exact_copy_without_migrating_or_provisioning() {
    for mode in [
        "saved",
        "overlay",
        "branch",
        "sibling",
        "stale-label",
        "absent",
        "legacy",
        "unreadable",
        "missing",
    ] {
        let check = |ts: bool| {
            let f = project(mode);
            let dir = f.path.join(".hack");
            let internal = dir.join(".internal");
            fs::create_dir(&internal).unwrap();
            let saved = internal.join("runtime-state.json");
            let branch = matches!(mode, "branch" | "stale-label");
            let name = if branch {
                "demo--check"
            } else if mode == "sibling" {
                "demo--other"
            } else {
                "demo"
            };
            if !matches!(mode, "absent" | "missing") {
                let overlay = (mode == "overlay").then_some("qa");
                let entry = serde_json::json!({"composeProject":name,"envName":overlay,"updatedAt":"2000-01-01T00:00:00Z"});
                let mut entries = vec![entry];
                if mode == "stale-label" {
                    entries.push(serde_json::json!({"composeProject":"demo","envName":null,"launchBranch":"check","updatedAt":"2100-01-01T00:00:00Z"}));
                }
                fs::write(&saved, serde_json::json!({"entries":entries}).to_string()).unwrap();
            }
            if mode == "legacy" {
                fs::write(dir.join("hack.env.json"), "unreadable-contract").unwrap();
                fs::write(dir.join(".env"), "MODE=old\n").unwrap();
            }
            if mode == "unreadable" {
                fs::write(dir.join("hack.env.default.yaml"),"version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  app:\n    MODE: {secure: fixture}\n").unwrap();
            }
            let before = fs::read(&saved).ok();
            let mut cmd = if ts {
                f.command_at(&reference())
            } else {
                f.cmd()
            };
            cmd.env("HACK_HOME", f.path.join("state"))
                .env("HACK_NO_INTERACTIVE", "1")
                .args(["ps", "--json"]);
            if branch {
                cmd.args(["--branch", "Check"]);
            }
            if mode == "missing" {
                cmd.args(["--project", "unknown"]);
            }
            let result = cmd.output().unwrap();
            let value: Value = serde_json::from_slice(&result.stdout).unwrap_or_else(|_| {
                panic!(
                    "invalid ps response: ts={ts} mode={mode} exit={}",
                    result.status
                )
            });
            assert_eq!(fs::read(&saved).ok(), before);
            if mode == "legacy" {
                assert_eq!(
                    fs::read_to_string(dir.join("hack.env.json")).unwrap(),
                    "unreadable-contract"
                );
                assert_eq!(fs::read_to_string(dir.join(".env")).unwrap(), "MODE=old\n");
                assert!(!dir.join("hack.env.default.yaml").exists());
            }
            assert!(!f.path.join("actions").exists());
            let calls = fs::read_to_string(f.path.join("calls")).unwrap_or_default();
            let count = |prefix: &str| calls.lines().filter(|l| l.starts_with(prefix)).count();
            (
                result.status.code(),
                value["error"]["code"].clone(),
                value["composeProject"].clone(),
                count("info "),
                count("compose "),
            )
        };
        let result = check(false);
        assert_eq!(result, check(true), "{mode}");
        if matches!(mode, "unreadable" | "missing") {
            assert_eq!(result.0, Some(1));
            assert_eq!((result.3, result.4), (0, 0));
        } else {
            assert_eq!(result.0, Some(0), "{mode}");
            assert_eq!(result.4, 1);
            assert_eq!(
                result.3,
                if matches!(mode, "sibling" | "absent") {
                    2
                } else {
                    0
                }
            );
        }
    }
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn global_dns_uses_machine_settings_before_reading_the_suffix() {
    // No bundle is present. The machine choice is Compose even
    // when the checkout itself pins Native. Never inspect a live resolver.
    for (engine, override_engine, verb, domain, json) in [
        (None, None, "preview", None, true),
        (None, None, "preview", Some("demo.test"), false),
        (None, None, "deactivate", Some("demo.test"), false),
        (Some("bad"), None, "preview", Some("bad...test"), true),
        (
            Some("native"),
            Some("compose"),
            "activate",
            Some("demo.test"),
            false,
        ),
        (Some("compose"), None, "preview", Some("hack.local"), true),
        (Some("native"), None, "activate", Some("hack.local"), false),
        (Some("native"), None, "preview", Some("bad...test"), true),
    ] {
        let f = project("clear");
        let home = f.path.join("state");
        fs::write(
            f.path.join(".hack/hack.config.json"),
            r#"{"runtime":{"engine":"native"}}"#,
        )
        .unwrap();
        if let Some(engine) = engine {
            fs::write(
                home.join("hack.config.json"),
                serde_json::json!({"runtime":{"engine":engine}}).to_string(),
            )
            .unwrap();
        }
        let run = |ts: bool| {
            let mut cmd = if ts {
                f.command_at(&reference())
            } else {
                f.cmd()
            };
            cmd.env("HACK_HOME", &home)
                .args(["--no-interactive", "global", "dns", verb]);
            if let Some(domain) = domain {
                cmd.args(["--domain", domain]);
            }
            if let Some(value) = override_engine {
                cmd.env("HACK_RUNTIME_BACKEND", value);
            }
            if json {
                cmd.arg("--json");
            }
            let output = cmd.output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{engine:?} {verb} ts={ts}");
            assert!(!output.stdout.is_empty() || !output.stderr.is_empty());
            for path in ["calls", "actions", "state/native-runtime", "state/global"] {
                assert!(!f.path.join(path).exists(), "{path} ts={ts}");
            }
            (
                String::from_utf8(output.stdout).unwrap(),
                String::from_utf8(output.stderr).unwrap(),
            )
        };
        assert_eq!(run(true), run(false), "{engine:?} {verb} {domain:?}");
    }
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn global_starts_obey_machine_selection_before_any_action() {
    for (mode, backend, global, verb, json, code, expected) in [
        ("legacy", None, None, "up", true, 1, 2),
        ("legacy", None, None, "install", false, 1, 2),
        ("clear", Some("native"), None, "up", false, 1, 0),
        ("clear", Some("native"), None, "install", true, 1, 0),
        ("clear", None, Some("native"), "up", true, 1, 0),
        ("clear", None, Some("native"), "install", false, 1, 0),
        (
            "clear",
            Some("compose"),
            Some("native"),
            "install",
            true,
            2,
            0,
        ),
        ("clear", None, Some("compose"), "install", true, 2, 0),
        ("clear", None, None, "install", true, 2, 2),
    ] {
        let check = |ts: bool| {
            let f = project(mode);
            let home = f.path.join("state");
            if let Some(engine) = global {
                fs::write(
                    home.join("hack.config.json"),
                    serde_json::json!({"runtime":{"engine":engine}}).to_string(),
                )
                .unwrap();
            }
            let mut command = if ts {
                f.command_at(&reference())
            } else {
                f.cmd()
            };
            command
                .env("HACK_HOME", &home)
                .args(["--no-interactive", "global", verb]);
            if json {
                command.arg("--json");
            }
            if let Some(value) = backend {
                command.env("HACK_RUNTIME_BACKEND", value);
            }
            let result = command.output().unwrap();
            let calls = fs::read_to_string(f.path.join("calls")).unwrap_or_default();
            assert!(!f.path.join("actions").exists());
            assert!(!home.join("global").exists());
            assert_eq!(calls.lines().count(), expected, "{mode} {verb} ts={ts}");
            if expected != 0 {
                assert_eq!(calls, "info --format {{.ID}}\ncompose version --short\n");
            }
            assert_eq!(result.status.code(), Some(code), "{mode} {verb} ts={ts}");
            (result.stdout, result.stderr)
        };
        assert_eq!(
            check(false),
            check(true),
            "{mode} {verb} {backend:?} {global:?}"
        );
    }
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn preflight_counts_literal_alias_defaults_without_ambient_names() {
    let mut reports = Vec::new();
    for ts in [true, false] {
        let f = project("ambiguous");
        fs::write(
            f.path.join(".hack/docker-compose.yml"),
            r#"services:
  api:
    image: scratch
    extra_hosts:
      - '${ALIAS:-lab.hack}:${TARGET:-host-gateway}'
      - '$UNRESOLVED:host-gateway'
      - '${FLAG:+unused}host.docker.internal=host-gateway'
"#,
        )
        .unwrap();
        let mut command = if ts {
            f.command_at(&reference())
        } else {
            f.cmd()
        };
        let result = command
            .env("HACK_HOME", f.path.join("state"))
            .env(
                "DOCKER_HOST",
                format!("unix://{}/absent.sock", f.path.display()),
            )
            .env("HACK_NATIVE_SHARED_SOURCE", "1")
            .env("ALIAS", "ignored.test")
            .env("TARGET", "127.0.0.1")
            .env("UNRESOLVED", "ignored.test")
            .env("FLAG", "1")
            .args(["doctor", "--native-preflight", "--json"])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1));
        assert!(result.stderr.is_empty());
        assert!(!f.path.join("calls").exists());
        let report: Value = serde_json::from_slice(&result.stdout).unwrap();
        let data = &report["data"];
        assert_eq!(data["ready"], false);
        assert!(
            data["blockers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|b| b["code"] == "extra_hosts_without_dependencies"
                    && b["message"].as_str().unwrap().contains(
                        "2 host-gateway alias(es) in extra_hosts, including host.docker.internal"
                    ))
        );
        for value in ["lab.hack", "ignored.test", "UNRESOLVED"] {
            assert!(!report.to_string().contains(value));
        }
        reports.push(report);
    }
    assert_eq!(reports[0], reports[1]);
}

#[test]
#[ignore = "needs the standard TypeScript release and an empty standard identity"]
fn native_preflight_is_independent_of_docker_inventory_and_never_claims_readiness() {
    for arguments in [
        &["doctor", "--native-preflight"][..],
        &["doctor", "--native-preflight", "--profile", "worker,web"],
        &["doctor", "--native-preflight", "--branch", "qa"],
        &["doctor", "--machine", "--path", "."],
    ] {
        for ts in [true, false] {
            let f = project("ambiguous");
            let mut cmd = if ts {
                f.command_at(&reference())
            } else {
                f.cmd()
            };
            let output = cmd
                .env("HACK_HOME", f.path.join("state"))
                .env(
                    "DOCKER_HOST",
                    format!("unix://{}/absent.sock", f.path.display()),
                )
                .env("HACK_NATIVE_SHARED_SOURCE", "1")
                .args(arguments)
                .arg("--json")
                .output()
                .unwrap();
            let v: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert!(!f.path.join("calls").exists(), "{arguments:?} ts={ts}");
            if arguments.contains(&"--branch") || arguments.contains(&"--machine") {
                assert_eq!(v["error"]["code"], "E_USAGE");
                assert_eq!(output.status.code(), Some(1));
            } else {
                assert!(output.status.success());
                assert_eq!(v["data"]["ready"], false);
                assert_eq!(
                    v["data"]["runtime_review"]["code"],
                    "native_selection_incomplete"
                );
            }
        }
    }
}
