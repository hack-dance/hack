//! Local CLI and a scriptable Docker boundary. There is no compatibility
//! executable, existing home, registry, Docker socket or running daemon.
mod common;
#[path = "compose_project/doctor.rs"]
mod doctor;
#[path = "common/helper.rs"]
mod helper;
#[path = "compose_project/intent.rs"]
mod intent;
#[path = "common/repository.rs"]
mod repository;
#[path = "compose_project/shared.rs"]
mod shared;
#[path = "compose_project/supervised.rs"]
mod supervised;
use common::Fixture;
use serde_json::{Value, json};
use std::{
    fs,
    process::{Command, Output},
};

const STATE: &str = ".hack/.internal/runtime-state.json";
const DOCKER: &str = r#"
test "$PWD" = "$HOME/.hack"
echo "$*" >> "$HOME/trace"
case "$1" in
  version) exit ;;
  info) if test -f "$HOME/changed";then echo new-daemon;else echo fixture-daemon;fi ;;
  events) exit 0 ;;
  stop|rm)
    echo "$*" >> "$HOME/actions"
    test "$2" = a1
    test "$#" = 2
    if test "$1" = stop && test -f "$HOME/swap";then touch "$HOME/changed";fi
    if test "$1" = rm;then rm -f "$HOME/left";fi
    exit 0 ;;
  ps) exit ;;
  network) if test -f "$HOME/network"; then echo orchard_default;fi ;;
  compose)
    case " $* " in
      *" version "*) if test -f "$HOME/missing"; then exit 12;fi;echo 2.34.4;;
      *" ps --all --no-trunc "*) if test -f "$HOME/live";then cat "$HOME/rows";fi ;;
      *" ps --all --format json "*)
        if test -f "$HOME/vanish";then
           if test -f "$HOME/seen"; then head -n1 "$HOME/rows";exit;fi
           touch "$HOME/seen"
        fi
        if test -f "$HOME/live";then cat "$HOME/rows";fi ;;
      *" down "*)
        echo "$*" >> "$HOME/actions"
        if test -f "$HOME/after";then /bin/sh "$HOME/after";fi
        if test ! -f "$HOME/left";then rm -f "$HOME/live";fi
        exit 0 ;;
      *" up "*)
        grep -q dockerDaemonIdentity .internal/runtime-state.json
        test "$HACK_ENV_2BCFA4B3E028_MODE" = requested
        grep -q HACK_ENV_2BCFA4B3E028_MODE .internal/compose.env.override.yml
        echo "$*" >> "$HOME/actions"
        case " $* " in
          *" --no-start "*)
            if test -e "$HOME/during"; then /bin/sh "$HOME/during" "$@"; fi
            touch "$HOME/live" ;;
        esac ;;
      *) exit 91;;
    esac ;;
  *) exit 92;;
esac
"#;

fn fixture() -> Fixture {
    let f = Fixture::new();
    fs::write(
        f.path.join(".hack/hack.config.json"),
        r#"{"name":"orchard","dev_host":"orchard.hack","internal":{"dns":false,"tls":false}}"#,
    )
    .unwrap();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "name: orchard\nservices:\n  web:\n    image: scratch\n  db:\n    image: scratch\n",
    )
    .unwrap();
    fs::write(
        f.path.join(".hack/hack.env.default.yaml"),
        "version: 1\nsecretsprovider: project_key\nvalues:\n  web:\n    MODE: requested\n",
    )
    .unwrap();
    let rows=["web","db"].map(|service|json!({"Name":format!("orchard-{service}-1"),"Project":"orchard","ID":if service=="web"{"a1"}else{"b1"},"Service":service,"State":"running","Labels":{"com.docker.compose.project.working_dir":f.path.join(".hack")}}).to_string());
    fs::write(f.path.join("rows"), rows.join("\n") + "\n").unwrap();
    f.script("docker", DOCKER);
    f
}
fn cmd(f: &Fixture, action: &str) -> Command {
    let mut c = f.cmd();
    c.env("HACK_HOME", f.path.join("state"))
        .args(["--no-interactive", action, "--json"]);
    c
}
fn decode(out: &Output) -> Value {
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        !text.contains("requested") && !String::from_utf8_lossy(&out.stderr).contains("requested")
    );
    serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{out:?}"))
}
fn launch(f: &Fixture) -> Value {
    let bytes = fs::read_to_string(f.path.join(STATE)).unwrap();
    assert!(!bytes.contains("requested"));
    let state: Value = serde_json::from_str(&bytes).unwrap();
    state["entries"][0].clone()
}
fn actions(f: &Fixture) -> String {
    fs::read_to_string(f.path.join("actions")).unwrap_or_default()
}

#[test]
fn local_defaults_keep_managed_start_restart_and_stop_on_compose() {
    let f = fixture();
    let file = f.path.join(".hack/hack.config.json");
    let mut cfg: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    cfg["runtime"] = json!({"engine": "compose"});
    cfg["ownership"] = json!({"mode": "local"});
    cfg["localDirectories"] = json!([]);
    fs::write(&file, cfg.to_string()).unwrap();
    let mut previous = Value::Null;
    for verb in ["up", "restart"] {
        let out = cmd(&f, verb).output().unwrap();
        assert!(out.status.success(), "{verb} {:?}", out.status);
        assert_eq!(
            decode(&out)["data"]["services"]["started"],
            json!(["db", "web"])
        );
        let row = launch(&f);
        assert_ne!(row["launchId"], previous);
        assert!(row["envFingerprint"]["services"]["web"].is_string());
        previous = row["launchId"].clone();
    }
    assert!(cmd(&f, "down").output().unwrap().status.success());
    assert_eq!(actions(&f).matches(" down").count(), 1);
}

#[test]
fn local_defaults_launch_with_the_original_read_only_mount_and_stop_after_source_removal() {
    let f = fixture();
    let dir = f.path.join(".hack");
    let file = dir.join("hack.config.json");
    let mut cfg: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    cfg["runtime"] = json!({"engine":"compose"});
    cfg["localDirectories"] = json!(["src/node_modules"]);
    fs::write(file, cfg.to_string()).unwrap();
    let modules = f.path.join("src/node_modules");
    fs::create_dir_all(&modules).unwrap();
    let yaml = dir.join("docker-compose.yml");
    let doc = fs::read_to_string(&yaml).unwrap();
    fs::write(yaml,doc.replacen("    image: scratch","    image: scratch\n    volumes: [{type: bind, source: ../src, target: /app, read_only: true}]",1)).unwrap();
    for verb in ["up", "restart"] {
        let out = cmd(&f, verb).output().unwrap();
        assert!(out.status.success(), "{verb} {:?}", out.status);
        let local = "compose.local-directories.override.yml";
        let mounted: Value =
            serde_yaml_ng::from_slice(&fs::read(dir.join(".internal").join(local)).unwrap())
                .unwrap();
        assert_eq!(
            mounted["services"]["web"]["volumes"],
            json!([{"type":"volume","source":"hack-local-src-node-modules-8ecfeda9","target":"/app/node_modules","read_only":true}])
        );
        let trace = actions(&f);
        let up = trace.lines().rev().find(|l| l.contains(" up ")).unwrap();
        assert!(up.find(local).unwrap() < up.find("compose.runtime.override.yml").unwrap());
    }
    fs::rename(&modules, f.path.join("src/moved")).unwrap();
    assert!(cmd(&f, "down").output().unwrap().status.success());
}

#[test]
fn empty_git_template_startup_keeps_runtime_state_out_of_git() {
    let f = fixture();
    repository::git(&f.path, &["init", "-q", "--template="]);
    let out = cmd(&f, "up").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        decode(&out)["data"]["services"]["started"],
        json!(["db", "web"])
    );
    assert!(f.path.join(STATE).is_file());
    repository::git(&f.path, &["check-ignore", "-q", STATE]);
    assert!(!f.path.join(".hack/.gitignore").exists());
}

#[test]
fn cold_start_and_restart_replace_the_generation_and_verify_both_digests() {
    let f = fixture();
    assert!(!f.path.join("state").exists());
    let mut first = String::new();
    for verb in ["up", "restart"] {
        let out = cmd(&f, verb).output().unwrap();
        let data = decode(&out);
        assert!(out.status.success(), "{data}");
        assert_eq!(data["data"]["services"]["started"], json!(["db", "web"]));
        let row = launch(&f);
        let id = row["launchId"].as_str().unwrap();
        assert_ne!(id, first);
        first = id.into();
        assert_eq!(row["pinnedComposeBase"], "orchard");
        assert_eq!(row["envProjectName"], "orchard");
        assert_eq!(row["envName"], Value::Null);
        assert_eq!(row["composeProfiles"], json!([]));
        let digests = &row["envFingerprint"]["services"];
        assert_eq!(digests["db"].as_str().unwrap().len(), 64);
        assert_eq!(digests["web"].as_str().unwrap().len(), 64);
        assert_ne!(digests["db"], digests["web"]);
    }
    let trace = actions(&f);
    assert_eq!(trace.lines().count(), 4);
    assert_eq!(trace.matches("--force-recreate").count(), 1);
    assert!(!trace.contains("--no-deps"));
}

#[test]
fn confirmed_restart_failure_repairs_once_and_returns_the_original_error() {
    let f = fixture();
    fs::write(
        f.path.join("during"),
        r#"case " $* " in *" --force-recreate "*) exit 17;; esac"#,
    )
    .unwrap();
    let out = cmd(&f, "restart").output().unwrap();
    assert_eq!(out.status.code(), Some(17));
    let data = decode(&out);
    assert_eq!(data["error"]["detail"]["phase"], "up");
    assert_eq!(data["error"]["detail"]["composePhase"], "images");
    assert!(String::from_utf8_lossy(&out.stderr).contains("repaired"));
    let trace = actions(&f);
    assert_eq!(trace.matches("--force-recreate").count(), 1);
    assert_eq!(trace.lines().count(), 3);
    assert!(launch(&f)["launchId"].is_string());
}

#[test]
fn failed_creation_retires_only_a_provably_absent_instance() {
    for cause in ["absent", "network", "owner", "changed", "new-generation"] {
        let f = fixture();
        let script = match cause {
            "network" => r#"touch "$HOME/network""#,
            "owner" => "mkdir .internal/lifecycle",
            "changed" => r#"touch "$HOME/changed""#,
            "new-generation" => {
                r#"echo '{"entries":[{"composeProject":"orchard","launchId":"other"}]}' > .internal/runtime-state.json"#
            }
            _ => ":",
        };
        fs::write(f.path.join("during"), format!("{script}\nexit 12")).unwrap();
        let out = cmd(&f, "up").output().unwrap();
        assert!(!out.status.success());
        assert_eq!(actions(&f).lines().count(), 1);
        assert_eq!(launch(&f).is_null(), cause == "absent", "{cause}");
        if cause == "new-generation" {
            assert_eq!(launch(&f)["launchId"], "other")
        }
    }
}

#[test]
fn a_missing_plugin_or_changed_engine_cannot_start_or_repair() {
    for cause in ["plugin", "engine"] {
        let f = fixture();
        if cause == "plugin" {
            fs::write(f.path.join("missing"), "").unwrap()
        } else {
            fs::write(f.path.join("during"), r#"touch "$HOME/changed""#).unwrap()
        }
        let out = cmd(&f, "up").output().unwrap();
        assert_eq!(decode(&out)["error"]["code"], "E_DOCKER_UNAVAILABLE");
        assert_eq!(actions(&f).lines().count(), usize::from(cause == "engine"));
    }
}

#[test]
fn the_other_service_cannot_hide_a_disappearing_replica() {
    let f = fixture();
    fs::write(f.path.join("vanish"), "").unwrap();
    let out = cmd(&f, "up")
        .env("HACK_COMPOSE_STARTUP_TIMEOUT_MS", "1000")
        .output()
        .unwrap();
    let data = decode(&out);
    assert_eq!(data["error"]["code"], "E_STARTUP_INCOMPLETE");
    assert_eq!(data["error"]["detail"]["running"], json!(["web"]));
    assert_eq!(data["error"]["detail"]["failed"], json!(["db"]));
    assert!(launch(&f)["launchId"].is_string());
}

#[test]
fn shutdown_uses_the_saved_copy_and_retires_only_after_confirmation() {
    for cause in ["ok", "fail", "other", "malformed", "generation"] {
        let f = fixture();
        let up = cmd(&f, "up").output().unwrap();
        assert!(up.status.success(), "{up:?}");
        let prior = launch(&f);
        let after = match cause {
            "fail" => "exit 26",
            "other" => {
                r#"touch "$HOME/left"; echo '{"ID":"c2","Service":"web","State":"running","Labels":{"com.docker.compose.project.working_dir":"/foreign"}}' > "$HOME/rows""#
            }
            "malformed" => r#"touch "$HOME/left"; echo broken > "$HOME/rows""#,
            "generation" => {
                r#"echo '{"entries":[{"composeProject":"orchard","launchId":"newer"}]}' > .internal/runtime-state.json"#
            }
            _ => ":",
        };
        fs::write(f.path.join("after"), after).unwrap();
        let out = cmd(&f, "down").output().unwrap();
        let data = decode(&out);
        let trace = actions(&f);
        assert_eq!(trace.matches(" down").count(), 1, "{cause} {trace}");
        assert!(
            trace
                .lines()
                .last()
                .unwrap()
                .starts_with("compose -p orchard ")
        );
        assert!(!trace.contains("stop ") && !trace.contains("rm "));
        match cause {
            "ok" => {
                assert!(out.status.success(), "{data}");
                assert_eq!(data["data"]["services"]["stopped"], json!(["db", "web"]));
                assert!(launch(&f).is_null())
            }
            "generation" => {
                assert!(!out.status.success());
                assert_eq!(launch(&f)["launchId"], "newer");
            }
            _ => {
                let code = if cause == "fail" {
                    "E_COMPOSE_FAILED"
                } else {
                    "E_DOWN_INCOMPLETE"
                };
                assert_eq!(data["error"]["code"], code, "{cause}: {data}");
                assert_eq!(launch(&f), prior);
            }
        }
    }
}

#[test]
fn a_second_down_may_remove_only_verified_leftovers_from_the_same_daemon() {
    for cause in ["ok", "network", "swap"] {
        let f = fixture();
        assert!(cmd(&f, "up").output().unwrap().status.success());
        let before = launch(&f);
        fs::write(f.path.join("after"),r#"if test ! -f "$HOME/reduced"; then
          touch "$HOME/left" "$HOME/reduced"
          head -n1 "$HOME/rows" > "$HOME/first"
          mv "$HOME/first" "$HOME/rows"
          echo '{"ID":"e8","Service":"web","State":"running","Labels":{"com.docker.compose.oneoff":"True"}}' >> "$HOME/rows"
        fi"#).unwrap();
        fs::write(f.path.join(cause), "").unwrap();
        let out = cmd(&f, "down").output().unwrap();
        let trace = actions(&f);
        assert!(trace.contains("\nstop a1\n"), "{trace} {out:?}");
        assert_eq!(trace.contains("\nrm a1\n"), cause != "swap");
        assert_eq!(
            trace.matches(" down").count(),
            if cause == "swap" { 1 } else { 2 }
        );
        assert_eq!(out.status.success(), cause == "ok", "{out:?}");
        if cause != "ok" {
            assert_eq!(launch(&f), before)
        }
        if cause == "network" {
            assert_eq!(
                decode(&out)["error"]["detail"]["networks"],
                json!(["orchard_default"])
            );
        }
    }
}

#[path = "common/pty.rs"]
mod pty;

fn hooks(f: &Fixture, lifecycle: Value, startup: Value) {
    let doc = json!({"name":"orchard","dev_host":"orchard.hack","internal":{"dns":false,"tls":false},"lifecycle":lifecycle,"startup":startup});
    fs::write(
        f.path.join(".hack/hack.config.json"),
        serde_json::to_vec(&doc).unwrap(),
    )
    .unwrap();
}

#[test]
fn finite_hooks_release_both_claims_and_preserve_restart_and_legacy_order() {
    let f = fixture();
    let step = |name: &str| json!({"name":name,"cwd":".hack","command":format!(r#"test "$PWD" = "$HOME/.hack" && test -z "$(ls -A "$HACK_HOME/autostart-locks")" && test ! -e .internal/compose.env.override.yml.lock && echo {name} >> "$HOME/actions""#)});
    hooks(
        &f,
        json!({"up":{"before":[step("before")],"after":[step("after")]},"down":{"before":[step("stopping")],"after":[step("stopped")]}}),
        json!([step("legacy")]),
    );
    for action in ["up", "restart", "down"] {
        let out = cmd(&f, action).output().unwrap();
        assert!(out.status.success(), "{action} {out:?}");
        assert_eq!(decode(&out)["ok"], true);
    }
    let log = actions(&f);
    let steps = log
        .lines()
        .map(|line| {
            if line.starts_with("compose ") {
                if line.contains(" up ") { "up" } else { "down" }
            } else {
                line
            }
        })
        .collect::<Vec<_>>();
    assert_eq!(
        steps,
        [
            "before", "legacy", "up", "up", "after", "stopping", "stopped", "before", "legacy",
            "up", "up", "after", "stopping", "down", "stopped"
        ]
    );
    let journal = fs::read_to_string(f.path.join(".hack/.internal/lifecycle/orchard.log")).unwrap();
    assert_eq!(journal.matches("\tmeta\t[start]").count(), 10);
    assert_eq!(journal.matches("\tmeta\t[end]").count(), 10);
}

#[test]
fn failed_hook_keeps_managed_output_private_and_requires_human_action_once() {
    let f = fixture();
    fs::write(f.path.join(".hack/hack.env.default.yaml"), "version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  global:\n    CHECK: requested\n  host:\n    HOST_CHECK: host-value-hidden\n  web:\n    MODE: requested\n").unwrap();
    hooks(
        &f,
        json!({"up":{"before":[{"name":"login","command":r#"test -n "$CHECK" && test -n "$HOST_CHECK" && test -z "$HACK_ENV_SECRET_KEY" || exit 42; echo tried >> "$HOME/actions"; printf '%s\n' "$CHECK"; echo "login $CHECK $HOST_CHECK" >&2; exit 80"#}],"after":["exit 13"]}}),
        json!([]),
    );
    // Protect the synthetic marker using the real project layer, then
    // check both delivery to the hook and omission from all three sinks.
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let mut random = [0; 32];
    getrandom::fill(&mut random).unwrap();
    let key = format!("hack-env-key-v2:{}", URL_SAFE_NO_PAD.encode(random));
    let protected = f
        .cmd()
        .env("HACK_ENV_SECRET_KEY", &key)
        .env("HACK_HOME", f.path.join("state"))
        .args(["env", "protect", "CHECK", "HOST_CHECK"])
        .output()
        .unwrap();
    assert!(protected.status.success());
    let out = cmd(&f, "up")
        .env("HACK_ENV_SECRET_KEY", &key)
        .output()
        .unwrap();
    let obj = decode(&out);
    assert_eq!(out.status.code(), Some(80), "{obj}");
    assert_eq!(obj["error"]["code"], "E_LIFECYCLE_HUMAN_REQUIRED");
    assert_eq!(obj["error"]["detail"]["retryable"], false);
    assert_eq!(obj["error"]["detail"]["hook"], "login");
    assert_eq!(actions(&f), "tried\n");
    let journal = fs::read_to_string(f.path.join(".hack/.internal/lifecycle/orchard.log")).unwrap();
    assert!(!journal.contains("requested"));
    assert!(!journal.contains("host-value-hidden"));
    assert!(!String::from_utf8_lossy(&out.stderr).contains("host-value-hidden"));
    assert!(!String::from_utf8_lossy(&out.stdout).contains("host-value-hidden"));
    assert!(journal.contains("[end] Lifecycle (up before): exit 80"));
    assert!(!f.path.join(STATE).exists());
}

#[test]
fn before_hook_cannot_authorize_a_different_engine_or_launch() {
    for change in [
        r#"touch "$HOME/changed""#,
        r#"echo '{"entries":[{"composeProject":"orchard","launchId":"replacement"}]}' > .hack/.internal/runtime-state.json"#,
    ] {
        let f = fixture();
        hooks(
            &f,
            json!({"up":{"before":[format!("echo once >> actions; {change}"),"echo duplicate >> actions"]}}),
            json!([]),
        );
        let out = cmd(&f, "up").output().unwrap();
        assert!(!out.status.success(), "{out:?}");
        assert_eq!(actions(&f), "once\n");
        if change.contains("replacement") {
            assert_eq!(launch(&f)["launchId"], "replacement");
        }
    }
}

#[test]
fn interrupting_a_before_hook_restores_echo_without_dispatching_compose() {
    let f = fixture();
    hooks(
        &f,
        json!({"up":{"before":[r#"trap 'echo stopped >> actions;exit 130' INT; stty -echo || exit 98; echo waiting-for-input >&2; read -r input"#]}}),
        json!([]),
    );
    let mut c = f.cmd();
    c.env("HACK_HOME", f.path.join("state"))
        .args(["--no-interactive", "up", "-d"]);
    let mut tty = pty::Pty::spawn(&mut c);
    tty.until(|p| p.sent("waiting-for-input\r\n"));
    tty.send(b"\x03");
    tty.expect_exit(130);
    assert_eq!(actions(&f), "stopped\n");
}

#[test]
fn stop_requires_the_selected_owner_and_a_complete_receipt_before_retirement() {
    use hack_runtime_core::Hex;
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;
    for case in [
        "good",
        "missing",
        "unknown",
        "adopted",
        "late",
        "wrong-owner",
        "pending",
        "never-started",
    ] {
        let f = fixture();
        hooks(
            &f,
            json!({"runner":"supervisor","processes":[{"name":"api","command":"exit 97"}]}),
            json!([]),
        );
        let checkout = f.path.join("app");
        let dir = checkout.join(".hack");
        fs::create_dir(&checkout).unwrap();
        fs::rename(f.path.join(".hack"), &dir).unwrap();
        let root = f.path.join("state/lifecycle-supervisors").join(format!(
            "{:x}",
            Hex(Sha256::digest(
                serde_json::to_vec(&json!([dir, "orchard"])).unwrap()
            ))
        ));
        let folder = dir.join(".internal/lifecycle");
        for path in [&folder, &root] {
            fs::create_dir_all(path).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let state = folder.join("state.json");
        let selected = json!({"backend":"supervisor","sessionName":"worker","projectName":"orchard",
            "composeProject":"orchard","updatedAt":"2026-01-01","ownershipToken":"fixture-controller",
            "supervisorRoot":root,"cleanupEpoch":"first","supervisorLaunchAttempted":case!="never-started","processes":[]});
        let mut other = selected.clone();
        other["composeProject"] = json!("orchard-copy");
        let before = json!({"entries":[selected,other]});
        let mut after = before.clone();
        after["entries"][0]["cleanupEpoch"] = json!("second");
        fs::write(&state, before.to_string()).unwrap();
        fs::set_permissions(&state, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(f.path.join("replacement"), after.to_string()).unwrap();
        f.script(
            "hack-cli-compat",
            "echo replay >> \"$HOME/actions\"; exit 93",
        );
        f.script("docker", &DOCKER.replace("$HOME/.hack", "$HOME/app/.hack"));
        if case == "pending" {
            let bytes=serde_json::to_vec(&json!({"version":1,"supervisorPid":0,
                "outcome":"unknown","reason":"stop-incomplete","processes":[],"liveProcessNames":[],"unknownProcessNames":[]})).unwrap();
            let mut response = (bytes.len() as u32).to_be_bytes().to_vec();
            response.extend(bytes);
            fs::write(f.path.join("pending"), response).unwrap();
        }
        let script = r#"
dir=${0%/*}
test -z "${HOME+x}${HACK_HOME+x}"
if test "$1" = --version; then echo PROTOCOL; exit; fi
test "$1" = stop
test "$#" = 1
test -f "$dir/app/.hack/.internal/lifecycle/orchard.log.controller.lock"
echo stop >> "$dir/actions"
/bin/cat > "$dir/frame"
if test -f "$dir/pending";then
    /bin/mv "$dir/pending" "$dir/observing"
    /bin/cat "$dir/observing"
    exit 1
fi
DURING
/bin/cat "$dir/reply"
"#;
        let replace =
            r#"/bin/cat "$dir/replacement" > "$dir/app/.hack/.internal/lifecycle/state.json""#;
        f.script(
            "hack-lifecycle-supervisor",
            &script
                .replace("PROTOCOL", hack_lifecycle_supervisor::VERSION)
                .replace("DURING", if case == "adopted" { replace } else { ":" }),
        );
        if case == "late" {
            fs::write(
                f.path.join("after"),
                r#"cat "$HOME/replacement" > .internal/lifecycle/state.json"#,
            )
            .unwrap();
        }
        let mut receipt = json!({"version":1,"supervisorPid":0,"outcome":"stopped",
            "processes":[],"liveProcessNames":[],"unknownProcessNames":[]});
        if case == "unknown" {
            receipt["outcome"] = json!("unknown");
        }
        if case == "wrong-owner" {
            receipt["processes"] = json!([{"version":1,"name":"process",
            "ownerToken":"other","guardPid":3610,"processGroupId":3610,"guardStartTime":1,
            "bootId":"seed","uid":unsafe{libc::getuid()},"phase":"stopped"}]);
        }
        let bytes = serde_json::to_vec(&receipt).unwrap();
        let mut response = (bytes.len() as u32).to_be_bytes().to_vec();
        if case != "missing" {
            response.extend(&bytes);
        }
        fs::write(f.path.join("reply"), response).unwrap();
        let out = cmd(&f, "down").current_dir(checkout).output().unwrap();
        let ok = matches!(case, "good" | "pending" | "never-started");
        let trace = actions(&f);
        assert_eq!(out.status.success(), ok, "{case} {out:?} {trace}");
        assert_eq!(decode(&out)["ok"], ok, "{case}");
        assert!(!trace.contains("replay"));
        assert_eq!(trace.matches(" down").count(), 1, "{case} {trace}");
        assert_eq!(
            trace.lines().filter(|l| *l == "stop").count(),
            match case {
                "late" | "never-started" => 0,
                "pending" => 2,
                _ => 1,
            },
            "{case} {trace}"
        );
        assert_eq!(
            fs::metadata(&state).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let got: Value = serde_json::from_slice(&fs::read(&state).unwrap()).unwrap();
        assert_eq!(
            got,
            if ok {
                json!({"entries":[other]})
            } else if matches!(case, "adopted" | "late") {
                after
            } else {
                before
            },
            "{case}"
        );
        assert!(!folder.join("state.lock").exists());
        assert!(!folder.join("orchard.log.controller.lock").exists());
        if case == "good" {
            let request = fs::read(f.path.join("frame")).unwrap();
            assert_eq!(&request[..4], ((request.len() - 4) as u32).to_be_bytes());
            let msg: Value = serde_json::from_slice(&request[4..]).unwrap();
            assert_eq!(
                msg,
                json!({"version":1,"root":root,"ownerToken":"fixture-controller"})
            );
        }
    }
}

#[test]
fn lifecycle_uses_host_values_only_without_a_service_named_host() {
    for service in [false, true] {
        let f = fixture();
        if service {
            let path = f.path.join(".hack/docker-compose.yml");
            fs::write(
                &path,
                fs::read_to_string(&path)
                    .unwrap()
                    .replace("  db:", "  host:"),
            )
            .unwrap();
        }
        fs::write(f.path.join(".hack/hack.env.default.yaml"), "version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  global:\n    SHARED: base\n  host:\n    SHARED: dedicated\n    HOST_ONLY: separate\n  web:\n    MODE: requested\n").unwrap();
        let check = if service {
            r#"test "$SHARED" = base && test -z "$HOST_ONLY""#
        } else {
            r#"test "$SHARED" = dedicated && test "$HOST_ONLY" = separate"#
        };
        hooks(
            &f,
            json!({"up":{"before":[{"name":"scope","command":format!(r#"{check} && test -z "$MODE" && echo verified >> "$HOME/actions"; exit 80"#)}]}}),
            json!([]),
        );
        let out = cmd(&f, "up").output().unwrap();
        assert_eq!(out.status.code(), Some(80), "{out:?}");
        assert_eq!(actions(&f), "verified\n");
        assert!(!f.path.join(STATE).exists());
    }
}
