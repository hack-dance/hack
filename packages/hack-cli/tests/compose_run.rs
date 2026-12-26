//! One-off Compose commands inherit the foreground streams. Every effect
//! must happen once, even when the dependency check or the child fails.
#[path = "compose_run/aliases.rs"]
mod aliases;
#[path = "compose_run/branch.rs"]
mod branch;
#[path = "common/checkout.rs"]
mod checkout;
mod common;
#[path = "compose_run/environment.rs"]
mod environment;
#[path = "compose_run/ingress.rs"]
mod ingress;
#[path = "compose_run/internal.rs"]
mod internal;
#[path = "common/pty.rs"]
mod pty;

use common::Fixture;
use serde_json::json;
use std::{
    fs,
    io::Write,
    os::unix::fs::{MetadataExt, symlink},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const BASE: &str =
    "name: shop\nservices:\n  api:\n    image: scratch\n  worker:\n    image: scratch\n";
const CONFIG: &str =
    r#"{"name":"dashboard","dev_host":"shop.hack.local","internal":{"dns":false,"tls":false}}"#;
const LISTING: &str = r#"{"Service":"api","State":"running"}"#;

const DOCKER: &str = r#"
test "$PWD" = "$HOME/.hack"
test "$1" = compose
test -z "${HACK_ENV_SECRET_KEY+x}${HACK_SECRETS_FILE_KEY+x}${HACK_CANDIDATE_DEFAULT+x}"
if test -n "${RUN_BRANCH:-}"; then
    test -s ".branch/compose.$RUN_BRANCH.runtime.override.yml"
    test -s .internal/branch-usage.json
    test "$2" = -p
    test "$3" = "${RUN_BASE:-shop}--$RUN_BRANCH"
else
    test -s .internal/compose.runtime.override.yml
fi
test ! -e .internal/compose.env.override.yml.lock
case "${DELIVERY:-}" in
    base|qa)
        test -s .internal/compose.env.override.yml
        test "$HACK_ENV_6F7A4FE7E9F1_YES" = enabled
        test "$HACK_ENV_920FB0FB7675_ROLE" = service-value
        test "$HACK_ENV_C6D2CBC6F55B_ROLE" = work-value
        test -z "${ROLE+x}"
        if test "$DELIVERY" = base;then
            test "$DEMO" = global-value
            test "$HACK_ENV_91C84CF6E9AB_DEMO" = global-value
            test "$HACK_ENV_8C4FE84A996F_DEMO" = "$EXPECTED"
            test "$HACK_ENV_F7B0FF1A823A_MODULE" = common
        else
            test "$DEMO" = override
            test "$HACK_ENV_91C84CF6E9AB_DEMO" = override
            test -z "${HACK_ENV_8C4FE84A996F_DEMO+x}${HACK_ENV_F7B0FF1A823A_MODULE+x}"
            test "$HACK_ENV_F7F5377099B3_MODULE" = restored
        fi ;;
esac
printf '%s\000' "$@" > "$HOME/args"
while test "$#" -gt 0; do
    case "$1" in
        compose) shift ;;
        -f|-p|--project-directory|--profile) shift 2 ;;
        *) break ;;
    esac
done
echo "$1" >> "$HOME/calls"
if test "$1" = ps; then
    test "$*" = 'ps --format json'
    case "$MODE" in
        dotenv) echo 'PRIVATE_MARKER=changed' > .env ;;
        aliases) printf '{"second":"host-gateway","first":"host-gateway"}' > .internal/extra-hosts.json ;;
        inherited) echo '{}' > "$HOME/../.hack/.internal/extra-hosts.json" ;;
        metadata) echo changed > .internal/compose.runtime.override.yml ;;
        localfile) echo changed > .internal/compose.local-directories.override.yml ;;
        localdir) mv ../src/node_modules ../src/old && mkdir ../src/node_modules ;;
        layer) echo changed > hack.env.default.yaml ;;
    registry) echo changed >> "$HOME/.npmrc" ;;
        reference) echo changed > .internal/compose.env.override.yml ;;
        claim) echo other > .internal/compose.env.override.yml.lock ;;
        labels) echo changed > ".branch/compose.$RUN_BRANCH.override.yml" ;;
        branch-meta) echo changed > ".branch/compose.$RUN_BRANCH.runtime.override.yml" ;;
        switch) git checkout -qb another-copy ;;
        pki-change) mv "$HACK_HOME/caddy/pki" "$HACK_HOME/caddy/previous";mkdir "$HACK_HOME/caddy/pki" ;;
        internal) for f in "$HACK_HOME"/compose-overrides/*/@base.yml; do echo changed > "$f"; done ;;
        replace-store) mv "$HACK_HOME/compose-overrides" "$HACK_HOME/old";cp -R "$HACK_HOME/old" "$HACK_HOME/compose-overrides" ;;
        stack-installed) mkdir -p "$HACK_HOME/caddy";echo 'services: {}' > "$HACK_HOME/caddy/docker-compose.yml" ;;
        config) echo '{}' > hack.config.json ;;
        new) echo '{"entries":[]}' > .internal/runtime-state.json ;;
        block) echo ready > "$HOME/ready"; sleep 9; exit 99 ;;
        error) echo 'synthetic probe detail' >&2; cat "$HOME/result";exit 5 ;;
    esac
    cat "$HOME/result"
    exit 0
fi
test "$1" = run
test "$2" = --rm
case "$MODE" in
    tty)
        test -t 0 && test -t 1
        test "$*" = 'run --rm --no-deps api tool'
        echo connected
        read -r reply
        echo "received:$reply"
        exit 23 ;;
    hold)
        trap 'echo done > "$HOME/ended";exit 0' TERM
        echo ready > "$HOME/ready"
        i=0;while test "$i" -lt 160;do sleep 0.05; i=$((i+1));done
        exit 99 ;;
    error) exit 0 ;;
esac
printf 'ran\000'
cat
printf 'child stderr\n' >&2
exit "$MODE"
"#;

fn setup() -> Fixture {
    let f = Fixture::new();
    fs::write(f.path.join(".hack/hack.config.json"), CONFIG).unwrap();
    fs::write(f.path.join(".hack/docker-compose.yml"), BASE).unwrap();
    fs::write(f.path.join("result"), LISTING).unwrap();
    f.script("docker", DOCKER);
    f.script(
        "hack-cli-compat",
        r#"echo transfer >> "$HOME/transfers";exit 42"#,
    );
    f
}

fn cmd(f: &Fixture, mode: &str) -> Command {
    let mut c = f.cmd();
    c.env("HACK_HOME", f.path.join("state"))
        .env("HACK_ENV_SECRET_KEY", "SYNTHETIC")
        .env("MODE", mode)
        .arg("run");
    c
}

fn args(f: &Fixture) -> Vec<String> {
    let raw = fs::read_to_string(f.path.join("args")).unwrap();
    raw.strip_suffix('\0')
        .unwrap()
        .split('\0')
        .map(str::to_owned)
        .collect()
}

fn calls(f: &Fixture, expected: &str) {
    assert_eq!(fs::read_to_string(f.path.join("calls")).unwrap(), expected);
    assert!(!f.path.join("transfers").exists());
}

#[test]
fn run_inherits_piped_bytes_and_a_failure_is_never_explained_with_exec_or_retried() {
    let f = setup();
    let mut child = cmd(&f, "1")
        .args([
            "--workdir",
            " /app root ",
            "--profile",
            "alpha, beta,alpha",
            "api",
            "--",
            "printf",
            "--help",
            "--",
            "a b",
            "; $HOME",
            "",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"payload\xff\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(out.stdout, b"ran\0payload\xff\n");
    assert_eq!(out.stderr, b"child stderr\n");
    calls(&f, "ps\nrun\n");
    let dir = f.path.join(".hack");
    let compose = dir.join("docker-compose.yml");
    let override_file = dir.join(".internal/compose.runtime.override.yml");
    assert_eq!(
        args(&f),
        [
            "compose",
            "--project-directory",
            dir.to_str().unwrap(),
            "-f",
            compose.to_str().unwrap(),
            "-f",
            override_file.to_str().unwrap(),
            "--profile",
            "alpha",
            "--profile",
            "beta",
            "run",
            "--rm",
            "--no-deps",
            "-w",
            "/app root",
            "api",
            "printf",
            "--help",
            "--",
            "a b",
            "; $HOME",
            ""
        ]
    );
    assert_eq!(override_file.metadata().unwrap().mode() & 0o777, 0o600);
    assert_eq!(
        dir.join(".internal").metadata().unwrap().mode() & 0o777,
        0o700
    );
}

#[test]
fn local_defaults_allow_one_off_and_still_refuse_a_late_replacement() {
    for mode in ["0", "config"] {
        let f = setup();
        let mut cfg: serde_json::Value = serde_json::from_str(CONFIG).unwrap();
        cfg["runtime"] = serde_json::json!({"engine":"compose"});
        cfg["ownership"] = serde_json::json!({"mode":"local"});
        cfg["localDirectories"] = serde_json::json!([]);
        fs::write(f.path.join(".hack/hack.config.json"), cfg.to_string()).unwrap();
        let out = cmd(&f, mode).arg("api").output().unwrap();
        if mode == "config" {
            assert_eq!(out.status.code(), Some(1));
            calls(&f, "ps\n");
        } else {
            assert!(out.status.success(), "{:?}", out.status);
            calls(&f, "ps\nrun\n");
        }
    }
}

#[test]
fn local_defaults_bind_the_cache_before_a_one_off() {
    for (mode, fresh) in [
        ("0", false),
        ("0", true),
        ("localfile", false),
        ("localdir", true),
    ] {
        let f = setup();
        let mut cfg: serde_json::Value = serde_json::from_str(CONFIG).unwrap();
        cfg["runtime"] = json!({"engine":"compose"});
        cfg["localDirectories"] = json!(["src/node_modules"]);
        let dir = f.path.join(".hack");
        let leaf = f.path.join("src/node_modules");
        fs::create_dir(f.path.join("src")).unwrap();
        if !fresh {
            fs::create_dir(&leaf).unwrap();
        }
        fs::write(dir.join("hack.config.json"), cfg.to_string()).unwrap();
        fs::write(
            dir.join("docker-compose.yml"),
            BASE.replacen(
                "    image: scratch",
                "    image: scratch\n    volumes: [../src:/app]",
                1,
            ),
        )
        .unwrap();
        let out = cmd(&f, mode).arg("api").output().unwrap();
        if mode != "0" {
            assert_eq!(out.status.code(), Some(1));
            calls(&f, "ps\n");
            continue;
        }
        assert!(out.status.success(), "{:?}", out.status);
        calls(&f, "ps\nrun\n");
        assert!(leaf.is_dir());
        if fresh {
            assert_eq!(leaf.metadata().unwrap().mode() & 0o777, 0o700);
        }
        let path = dir.join(".internal/compose.local-directories.override.yml");
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
        let files = args(&f);
        let at = files
            .iter()
            .position(|f| f == path.to_str().unwrap())
            .unwrap();
        assert_eq!(files[at - 1], "-f");
        assert!(files[at + 2].ends_with("/compose.runtime.override.yml"));
        let doc: serde_json::Value = serde_yaml_ng::from_slice(&fs::read(path).unwrap()).unwrap();
        let vol = "hack-local-src-node-modules-8ecfeda9";
        assert_eq!(
            doc,
            json!({
                "services":{"api":{"volumes":[{"type":"volume","source":vol,"target":"/app/node_modules"}]}},
                "volumes":{(vol):{"labels":{"hack.local-directory":"src/node_modules","hack.cache.disposable":"true"}}}
            })
        );
    }
}

#[test]
fn local_defaults_do_not_create_directories_in_an_alias_or_uncovered_checkout() {
    use std::os::unix::fs::symlink;
    for alias in [false, true] {
        let f = setup();
        let dir = f.path.join(".hack");
        let mut cfg: serde_json::Value = serde_json::from_str(CONFIG).unwrap();
        cfg["runtime"] = json!({"engine":"compose"});
        cfg["localDirectories"] = json!(["src/node_modules"]);
        fs::write(dir.join("hack.config.json"), cfg.to_string()).unwrap();
        fs::create_dir(f.path.join("real")).unwrap();
        if alias {
            symlink("real", f.path.join("src")).unwrap();
            fs::write(
                dir.join("docker-compose.yml"),
                BASE.replacen(
                    "    image: scratch",
                    "    image: scratch\n    volumes: [../src:/app]",
                    1,
                ),
            )
            .unwrap();
        } else {
            fs::create_dir(f.path.join("src")).unwrap();
        }
        assert_eq!(
            cmd(&f, "0").arg("api").output().unwrap().status.code(),
            Some(42)
        );
        assert!(!f.path.join("calls").exists());
        assert!(!f.path.join("src/node_modules").exists());
        assert!(!dir.join(".internal").exists());
    }
}

#[test]
fn local_defaults_never_ignore_mounts_or_other_owners() {
    for field in [
        r#""localDirectories":["node_modules"]"#,
        r#""ownership":{"mode":"shared"}"#,
        r#""ownership":{"mode":"local","owner_id":"user"}"#,
        r#""ownership":{"mode":0}"#,
    ] {
        let f = setup();
        let cfg = CONFIG.replacen(
            '{',
            &format!(r#"{{"runtime":{{"engine":"compose"}},{field},"#),
            1,
        );
        fs::write(f.path.join(".hack/hack.config.json"), cfg).unwrap();
        assert_eq!(
            cmd(&f, "0").arg("api").output().unwrap().status.code(),
            Some(42)
        );
        assert!(!f.path.join("calls").exists());
        assert!(!f.path.join(".hack/.internal").exists());
    }
}

#[test]
fn only_a_successful_json_line_for_the_selected_service_can_skip_dependencies() {
    let f = setup();
    for (listing, mode, reuse) in [
        (
            "broken\n{\"Service\":\" api \",\"State\":\" RUNNING \"}\n",
            "0",
            true,
        ),
        (r#"[{"Service":"api","State":"running"}]"#, "0", false),
        (r#"{"Service":"worker","State":"running"}"#, "0", false),
        (r#"{"Service":"api","State":"starting"}"#, "0", false),
        ("", "0", false),
        (LISTING, "error", false),
    ] {
        fs::write(f.path.join("result"), listing).unwrap();
        let out = cmd(&f, mode).arg("api").output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let actual = args(&f);
        assert_eq!(actual.last().unwrap(), "api");
        assert_eq!(actual.iter().any(|s| s == "--no-deps"), reuse);
        assert!(!actual.iter().any(|s| s == "-T"));
        assert!(!String::from_utf8_lossy(&out.stderr).contains("synthetic"));
    }
    calls(&f, &"ps\nrun\n".repeat(6));
}

#[test]
fn saved_copy_selects_the_pin_while_an_env_change_requires_dependency_reconciliation() {
    let f = setup();
    let internal = f.path.join(".hack/.internal");
    fs::create_dir(&internal).unwrap();
    let mut history = String::new();
    for (base, overlay, requested, pin, probe) in [
        ("shop", None, None, None, true),
        ("old", None, None, Some("old"), true),
        ("shop", Some("qa"), None, Some("shop"), true),
        ("shop", Some("qa"), Some("base"), None, false),
        ("shop", None, Some("qa"), None, false),
        ("shop", Some("qa"), Some("qa"), None, true),
    ] {
        let state=json!({"entries":[{"composeProject":base,"launchComposeBase":base,"launchBranch":null,"envName":overlay,"updatedAt":"2026-01-01T00:00:00Z"}]}).to_string();
        let path = internal.join("runtime-state.json");
        fs::write(&path, &state).unwrap();
        let mut c = cmd(&f, "35");
        if let Some(name) = requested {
            c.args(["--env", name]);
        }
        let out = c.arg("api").output().unwrap();
        assert_eq!(out.status.code(), Some(35), "{out:?}");
        if probe {
            history.push_str("ps\n");
        }
        history.push_str("run\n");
        calls(&f, &history);
        let actual = args(&f);
        assert_eq!(
            actual
                .windows(2)
                .find(|a| a[0] == "-p")
                .map(|a| a[1].as_str()),
            pin
        );
        assert_eq!(actual.iter().any(|s| s == "--no-deps"), probe);
        assert_eq!(fs::read_to_string(path).unwrap(), state);
        let file = fs::read_to_string(internal.join("compose.runtime.override.yml")).unwrap();
        assert!(file.contains(&format!("HACK_COMPOSE_PROJECT: {base}\n")));
    }
}

#[test]
fn runtime_metadata_keeps_declared_keys_and_only_reports_concrete_service_urls() {
    let f = setup();
    let dir = f.path.join(".hack");
    fs::write(
        dir.join("hack.config.json"),
        CONFIG.replace("\"name\":", r#""oauth":{"enabled":true},"name":"#),
    )
    .unwrap();
    fs::write(
        dir.join("docker-compose.yml"),
        r#"name: shop
services:
  api:
    image: scratch
    environment: [HACK_DEV_HOST=mine, HACK_SERVICE_NAME]
    labels:
      caddy: https://api.shop.hack.local/path, api.shop.hack.local, http://docs.hack, localhost:9000
  worker:
    image: scratch
    environment:
      HACK_BRANCH: visible
"#,
    )
    .unwrap();
    let out = cmd(&f, "0").arg("api").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let path = dir.join(".internal/compose.runtime.override.yml");
    let text = fs::read_to_string(&path).unwrap();
    let parsed: serde_yaml_ng::Value = serde_yaml_ng::from_str(&text).unwrap();
    let services = &parsed["services"];
    let api = &services["api"]["environment"];
    assert!(api.get("HACK_DEV_HOST").is_none() && api.get("HACK_SERVICE_NAME").is_none());
    assert_eq!(api["HACK_BRANCH"], "");
    assert_eq!(api["HACK_SERVICE_URL"], "https://api.shop.hack.local");
    assert_eq!(api["HACK_ALIAS_URL"], "https://shop.hack.gy");
    let worker = &services["worker"]["environment"];
    assert!(worker.get("HACK_BRANCH").is_none());
    assert_eq!(worker["HACK_SERVICE_URLS"], "[]");
    let doc: serde_json::Value =
        serde_json::from_str(worker["HACK_RUNTIME_METADATA"].as_str().unwrap()).unwrap();
    assert_eq!(
        doc,
        json!({"version":1,"branch":null,"composeProject":"shop","hosts":{"dev":"shop.hack.local","alias":"shop.hack.gy"},"services":{"api":{"urls":["https://api.shop.hack.local","https://docs.hack"]}}})
    );
    let ino = fs::metadata(&path).unwrap().ino();
    assert!(cmd(&f, "0").arg("api").output().unwrap().status.success());
    assert_eq!(fs::metadata(&path).unwrap().ino(), ino);
    calls(&f, "ps\nrun\nps\nrun\n");
}

#[test]
fn local_git_exclusions_preserve_existing_lines_and_permissions_without_editing_tracked_files() {
    let f = setup();
    let path = checkout::init_with_exclude(&f.path, "# custom\nmy-pattern", 0o600);
    for _ in 0..2 {
        let out = cmd(&f, "0").arg("api").output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let result = fs::read_to_string(&path).unwrap();
        assert!(result.starts_with("# custom\nmy-pattern\n\n# managed by hack"));
        assert_eq!(result.matches("/.hack/.internal/\n").count(), 1);
        assert!(result.contains("\n!/.hack/.env.example\n"));
        assert!(result.ends_with("# end managed by hack: /.hack/\n"));
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
        assert!(!f.path.join(".hack/.gitignore").exists());
    }
    calls(&f, "ps\nrun\nps\nrun\n");
}

#[test]
fn stale_git_exclusions_update_only_the_selected_project_without_replaying_a_run() {
    let f = setup();
    let sibling = "# managed by hack — machine-local generated files under /other/.hack/ (do not edit between markers)\r\n/other/.hack/local\r\n# end managed by hack: /other/.hack/\r\n";
    let begin = "# managed by hack — machine-local generated files under /.hack/ (do not edit between markers)";
    let end = "# end managed by hack: /.hack/";
    let old = format!("{sibling}  {begin}\r\n/.hack/obsolete\r\n{end} \r\n# user\r\nkeep");
    let path = checkout::init_with_exclude(&f.path, &old, 0o640);
    let run = || {
        let out = cmd(&f, "0").arg("api").output().unwrap();
        assert!(out.status.success(), "{out:?}");
        fs::read_to_string(&path).unwrap()
    };
    let current = run();
    assert!(current.starts_with(&format!("{sibling}{begin}\n")));
    assert!(current.ends_with(&format!("{end}\n# user\r\nkeep\n")));
    assert!(!current.contains("obsolete"));
    assert_eq!(current.matches("/.hack/.internal/\n").count(), 1);
    checkout::git(&f.path, &["check-ignore", "-q", ".hack/.internal/test"]);
    let info = path.metadata().unwrap();
    assert_eq!(info.mode() & 0o777, 0o640);
    assert_eq!(run(), current);
    assert_eq!(path.metadata().unwrap().ino(), info.ino());
    assert!(!f.path.join(".hack/.gitignore").exists());
    calls(&f, "ps\nrun\nps\nrun\n");
}

#[test]
fn empty_git_template_creates_one_local_exclusion_block() {
    let f = setup();
    checkout::git(&f.path, &["init", "-q", "--template="]);
    let info = f.path.join(".git/info");
    assert!(!info.exists());
    for _ in 0..2 {
        let out = cmd(&f, "0").arg("api").output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let text = fs::read_to_string(info.join("exclude")).unwrap();
        assert_eq!(text.matches("/.hack/.internal/\n").count(), 1);
        assert!(!f.path.join(".hack/.gitignore").exists());
        checkout::git(&f.path, &["check-ignore", "-q", ".hack/.internal/test"]);
    }
    calls(&f, "ps\nrun\nps\nrun\n");
}

#[test]
fn empty_git_template_with_read_only_git_still_runs_once() {
    use std::os::unix::fs::PermissionsExt;
    let f = setup();
    checkout::git(&f.path, &["init", "-q", "--template="]);
    let git = f.path.join(".git");
    let prior = git.metadata().unwrap().permissions();
    fs::set_permissions(&git, fs::Permissions::from_mode(0o555)).unwrap();
    let out = cmd(&f, "0").arg("api").output().unwrap();
    fs::set_permissions(&git, prior).unwrap();
    assert!(out.status.success(), "{out:?}");
    // SAFETY: geteuid has no preconditions. Root can create info despite 0555.
    if unsafe { libc::geteuid() } != 0 {
        assert!(!git.join("info").exists());
    }
    calls(&f, "ps\nrun\n");
}

#[test]
fn unsupported_git_exclusions_defer_before_listing_or_launch() {
    checkout::check_handoff(setup, |f| {
        let out = cmd(f, "0").arg("api").output().unwrap();
        assert_eq!(out.status.code(), Some(42), "{out:?}");
        assert!(!f.path.join("calls").exists());
        assert!(!f.path.join(".hack/.internal").exists());
    });
}

#[test]
fn read_only_exclusions_are_preserved_even_for_a_privileged_caller() {
    let stale = "# managed by hack — machine-local generated files under /.hack/ (do not edit between markers)\nold\n# end managed by hack: /.hack/\n";
    for prior in ["# local\n", stale] {
        let f = setup();
        let path = checkout::init_with_exclude(&f.path, prior, 0o444);
        let out = cmd(&f, "0").arg("api").output().unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(fs::read_to_string(path).unwrap(), prior);
        calls(&f, "ps\nrun\n");
    }
}

#[test]
fn changes_during_the_listing_cancel_the_one_off_without_transfer() {
    for mode in ["config", "metadata", "new"] {
        let f = setup();
        let out = cmd(&f, mode).arg("api").output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("E_COMPOSE_FAILED"));
        assert!(out.stdout.is_empty());
        calls(&f, "ps\n");
    }
}

#[test]
fn cancelling_worktree_selection_never_transfers_the_one_off() {
    for signal in [libc::SIGINT, libc::SIGTERM] {
        let f = setup();
        fs::write(f.path.join(".git"), "gitdir: .fixture/worktree\n").unwrap();
        f.script("git", r#"touch "$HOME/selecting"; exec sleep 6"#);
        f.script("docker", r#"touch "$HOME/docker-called"; exit 91"#);
        let mut child = cmd(&f, "ok")
            .env("HACK_RUNTIME_BACKEND", "compose")
            .args(["api", "task"])
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        while !f.path.join("selecting").exists() {
            assert!(child.try_wait().unwrap().is_none() && Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        // SAFETY: the CLI is our own unreaped child.
        assert_eq!(unsafe { libc::kill(child.id() as i32, signal) }, 0);
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(128 + signal), "{out:?}");
        assert!(!f.path.join("transfers").exists());
        assert!(!f.path.join("docker-called").exists());
        assert!(
            !f.path
                .join(".hack/.internal/compose.env.override.yml")
                .exists()
        );
    }
}

#[test]
fn an_unsupported_request_transfers_before_local_writes_or_docker() {
    let f = setup();
    let dir = f.path.join(".hack");
    for args in [&["--detach", "missing"][..], &["missing"]] {
        let out = cmd(&f, "0").args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(42), "{out:?}");
    }
    let invalid = cmd(&f, "0")
        .args(["--branch", "feature", "--env", "??", "api"])
        .output()
        .unwrap();
    assert_eq!(invalid.status.code(), Some(1));
    assert!(
        String::from_utf8(invalid.stderr)
            .unwrap()
            .contains("Invalid --env value.")
    );
    for line in [
        "    labels: [hack.dependencies.cache-protocol=unknown]",
        "    extends: other",
    ] {
        fs::write(dir.join("docker-compose.yml"), format!("{BASE}{line}\n")).unwrap();
        let out = cmd(&f, "0").arg("worker").output().unwrap();
        assert_eq!(out.status.code(), Some(42), "{line} {out:?}");
    }
    fs::write(dir.join("docker-compose.yml"), BASE).unwrap();
    for cfg in [
        r#"{"internal":{"tls":"unknown"}}"#,
        r#"{"internal":{"dns":false,"tls":false},"localDirectories":{}}"#,
        r#"{"internal":{"dns":false,"tls":false},"open":{"prefer":"invalid"}}"#,
        r#"{"internal":{"dns":false,"tls":false},"defaultEnvConfig":"??"}"#,
    ] {
        fs::write(dir.join("hack.config.json"), cfg).unwrap();
        let out = cmd(&f, "0").arg("api").output().unwrap();
        assert_eq!(out.status.code(), Some(42), "{out:?}");
    }
    assert!(!dir.join(".internal").exists());
    assert!(!f.path.join("calls").exists());
    assert_eq!(
        fs::read_to_string(f.path.join("transfers")).unwrap(),
        "transfer\n".repeat(8)
    );
}

#[test]
fn a_redirected_override_or_unmanaged_env_file_is_left_to_its_owner() {
    let f = setup();
    let dir = f.path.join(".hack/.internal");
    fs::create_dir(&dir).unwrap();
    let outside = f.path.join("unrelated");
    fs::write(&outside, "preserved").unwrap();
    let path = dir.join("compose.runtime.override.yml");
    symlink(&outside, &path).unwrap();
    let out = cmd(&f, "0").arg("api").output().unwrap();
    assert_eq!(out.status.code(), Some(42), "{out:?}");
    assert_eq!(fs::read_to_string(&outside).unwrap(), "preserved");
    fs::remove_file(&path).unwrap();
    let env = dir.join("compose.env.override.yml");
    fs::write(&env, "other").unwrap();
    let out = cmd(&f, "0").arg("api").output().unwrap();
    assert_eq!(out.status.code(), Some(42), "{out:?}");
    assert_eq!(fs::read_to_string(env).unwrap(), "other");
    assert!(!path.exists() && !f.path.join("calls").exists());
}

#[test]
fn foreground_tty_is_inherited_without_forcing_compose_tty_flags() {
    let f = setup();
    let mut term = pty::Pty::spawn(cmd(&f, "tty").args(["api", "tool"]));
    term.until(|t| t.sent("connected"));
    term.send(b"hello\n");
    term.until(|t| t.sent("received:hello"));
    term.expect_exit(23);
    calls(&f, "ps\nrun\n");
}

#[test]
fn a_signal_during_the_probe_or_child_never_launches_a_second_program() {
    for (mode, expected) in [("block", "ps\n"), ("hold", "ps\nrun\n")] {
        let f = setup();
        let mut child = cmd(&f, mode).arg("api").spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        while !f.path.join("ready").exists() {
            assert!(child.try_wait().unwrap().is_none() && Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        // SAFETY: the test owns the still-unreaped CLI.
        assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
        assert_eq!(child.wait().unwrap().code(), Some(143));
        if mode == "hold" {
            assert!(f.path.join("ended").exists());
        }
        calls(&f, expected);
    }
}

#[test]
fn plain_dotenv_changed_during_the_probe_refuses_dispatch() {
    let f = setup();
    fs::write(f.path.join(".hack/.env"), "PRIVATE_MARKER=not-for-client\n").unwrap();
    let out = cmd(&f, "dotenv").args(["api", "tool"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    calls(&f, "ps\n");
    assert!(!String::from_utf8_lossy(&out.stderr).contains("not-for-client"));
}

#[test]
fn inspection_preserves_stdin_and_does_not_replay_run_when_inputs_change() {
    for late in [false, true] {
        let f = setup();
        fs::write(
            f.path.join(".hack/docker-compose.yml"),
            format!("{BASE}    build: ..\n"),
        )
        .unwrap();
        let config = json!({"services":{"worker":{"build":{"context":f.path}}}});
        fs::write(f.path.join("summary"), config.to_string()).unwrap();
        f.script(
            "docker",
            &DOCKER.replace(
                "test \"$1\" = run",
                r#"
if test "$1" = config;then
    test "$*" = 'config --format=json --no-env-resolution worker'
    if read -r line; then exit 90;fi
    if test "$LATE" = true;then echo changed > .internal/compose.runtime.override.yml;fi
    cat "$HOME/summary"
    exit 0
fi
test "$1" = run"#,
            ),
        );
        let mut child = cmd(&f, "7")
            .env("LATE", late.to_string())
            .args(["worker", "tool"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(b"input\n").unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("WARNING: Compose can send"),
            "{out:?}"
        );
        if late {
            calls(&f, "ps\nconfig\n");
            assert_eq!(out.status.code(), Some(1));
        } else {
            calls(&f, "ps\nconfig\nrun\n");
            assert_eq!(out.status.code(), Some(7));
            assert_eq!(out.stdout, b"ran\0input\n");
        }
        assert!(!f.path.join("transfers").exists());
    }
}

#[test]
fn registry_references_use_only_the_installing_services_managed_values() {
    let f = setup();
    let dir = f.path.join(".hack");
    let config = dir.join("hack.env.default.yaml");
    fs::write(
        f.path.join(".npmrc"),
        "registry=${REGISTRY_URL}\nname=${REGISTRY_URL}\n",
    )
    .unwrap();
    fs::write(f.path.join("bunfig.toml"), "scope=\"${EXAMPLE_SCOPE}\"\n").unwrap();
    fs::write(&config,"version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  api:\n    REGISTRY_URL: api-only\n").unwrap();
    for spec in [
        "    command: [bun, install]",
        "    command: pnpm run ci",
        "    labels: [hack.dependencies.bootstrap=true]",
        "    labels:\n      hack.dependencies.bootstrap: true",
    ] {
        fs::write(dir.join("docker-compose.yml"), format!("{BASE}{spec}\n")).unwrap();
        let result = cmd(&f, "0")
            .env("REGISTRY_URL", "ambient")
            .arg("worker")
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1), "{result:?}");
        let text = String::from_utf8(result.stderr).unwrap();
        assert!(text.contains("Missing package-registry credentials for service worker: REGISTRY_URL, EXAMPLE_SCOPE"),"{text}");
        assert!(
            text.contains(".npmrc:1, ")
                && text.contains(".npmrc:2, ")
                && text.contains("bunfig.toml:1.")
        );
        assert!(!text.contains("api-only") && !text.contains("ambient"));
    }
    assert!(!f.path.join("calls").exists());
    assert!(!f.path.join("transfers").exists());
    assert!(cmd(&f, "0").arg("api").output().unwrap().status.success());
    fs::write(&config,"version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  global:\n    EXAMPLE_SCOPE: global\n  worker:\n    REGISTRY_URL: worker.test\n").unwrap();
    assert!(
        cmd(&f, "0")
            .arg("worker")
            .output()
            .unwrap()
            .status
            .success()
    );
    let result = cmd(&f, "registry").arg("worker").output().unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    calls(&f, "ps\nrun\nps\nrun\nps\n");
}

#[test]
fn restart_checks_registry_inputs_before_invoking_the_down_hook() {
    let f = setup();
    let dir = f.path.join(".hack");
    fs::write(
        f.path.join(".yarnrc.yml"),
        "registry: \"${EXAMPLE_REGISTRY}\"\n",
    )
    .unwrap();
    fs::write(
        dir.join("docker-compose.yml"),
        format!("{BASE}    entrypoint: [yarn]\n    command: install\n"),
    )
    .unwrap();
    let mut cfg: serde_json::Value = serde_json::from_str(CONFIG).unwrap();
    cfg["lifecycle"] =
        json!({"down":{"before":["touch stopped"]},"up":{"before":["touch started"]}});
    fs::write(dir.join("hack.config.json"), cfg.to_string()).unwrap();
    f.script(
        "docker",
        r#"
case " $* " in
 *" info "*) echo fixture-daemon;;
 *" version "*) echo 2.34.1;;
 *" ps "*) echo '[]';;
 *" network "*) echo '[]';;
 *) echo change >> "$HOME/effects";exit 98;;
esac
"#,
    );
    for cmd in ["up", "restart"] {
        let output = f
            .cmd()
            .env("HACK_HOME", f.path.join("state"))
            .args([cmd, "--json"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let parsed = serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap();
        assert_eq!(parsed["error"]["code"], "E_ENV_KEY_MISSING", "{output:?}");
        assert_eq!(
            parsed["error"]["detail"]["keys"],
            json!(["EXAMPLE_REGISTRY"])
        );
    }
    for file in ["stopped", "started", "transfers", "effects"] {
        assert!(!f.path.join(file).exists())
    }
}

// TypeScript v2 reference fingerprint for linux/amd64 and two files. A
// cache hit needs independent evidence of these exact mounts on the target.
#[test]
fn dependency_cache_pins_the_files_and_verifies_the_running_mount() {
    let f = setup();
    let dir = f.path.join(".hack");
    let model = "name: app_demo\nservices:\n  api:\n    image: scratch\n    platform: linux/amd64\n    volumes: [shared_data:/app/data]\n    labels: [hack.dependencies.cache-volume=shared_data]\nvolumes:\n  shared_data: {}\n";
    fs::write(dir.join("docker-compose.yml"), model).unwrap();
    fs::write(f.path.join("bun.lock"), "example-v1\n").unwrap();
    fs::write(f.path.join("package.json"), "{}\n").unwrap();
    let path = dir.join(".internal/compose.dependencies.override.yml");
    f.script("docker",r#"
dir=$(dirname "$0")
case " $* " in
 *" inspect "*)
   test "$4" != ""
   cache=$(grep -Eo 'hack-cache-[a-zA-Z0-9_.-]+' "$dir/.hack/.internal/compose.dependencies.override.yml")
   id=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
   if test "$(cat "$dir/mode")" = wrong;then cache=older;fi
   printf '{"id":"%s","running":true,"project":"app_demo","service":"api","mounts":[{"Type":"volume","Name":"%s"}]}\n' "$id" "$cache";;
 *" ps "*)
   if test "$MODE" = change;then echo changed >> "$HOME/bun.lock";fi
   echo '{"Service":"api","State":"running","ID":"aaaaaaaaaaaa"}';;
 *" run "*)
   case "$*" in *compose.dependencies.override.yml*) ;; *) exit 98;;esac
   case " $* " in *" --no-deps "*) echo skip >> "$HOME/calls";; *) echo update >> "$HOME/calls";;esac;;
 *) exit 97;;
esac
"#);
    for mode in ["hit", "wrong", "change"] {
        fs::write(f.path.join("mode"), mode).unwrap();
        let result = cmd(&f, mode).arg("api").output().unwrap();
        assert_eq!(
            result.status.code(),
            Some(i32::from(mode == "change")),
            "{result:?}"
        );
        let data: serde_json::Value =
            serde_yaml_ng::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            data["volumes"]["shared_data"]["name"],
            "hack-cache-app-demo-shared_data-d3764f8255d517dd"
        );
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    }
    calls(&f, "skip\nupdate\n");
    let first = fs::read_to_string(&path).unwrap();
    assert!(cmd(&f, "hit").arg("api").output().unwrap().status.success());
    assert_ne!(fs::read_to_string(path).unwrap(), first);
    calls(&f, "skip\nupdate\nskip\n");
}

// The initializer is a read-only bind for a potentially non-root container.
// Neither the initializer nor any argument runs on the host.
#[test]
fn locked_cache_uses_a_separate_script_and_rechecks_it_before_run() {
    let f = setup();
    let dir = f.path.join(".hack");
    let model = r#"name: app_demo
services:
  api:
    image: scratch
    platform: linux/amd64
    entrypoint: []
    command: ["install-tool", "it's @@TARGET@@"]
    volumes: [shared_data:/deps]
    labels:
      hack.dependencies.cache-volume: shared_data
      hack.dependencies.cache-protocol: locked-v1
      hack.dependencies.cache-verify: '["verify-tool","@@VERIFY@@"]'
volumes:
  shared_data: {}
"#;
    fs::write(dir.join("docker-compose.yml"), model).unwrap();
    fs::write(f.path.join("bun.lock"), "example-v1\n").unwrap();
    fs::write(f.path.join("package.json"), "{}\n").unwrap();
    f.script("docker",r#"
case " $* " in
  *" ps "*)
    if test "$MODE" = change;then
      for script in "$HOME"/.hack/.internal/dependency-cache-*.sh; do echo changed >> "$script"; done
    fi;;
  *" run "*) echo consumer >> "$HOME/calls";;
  *) exit 97;;
esac
"#);
    let out = cmd(&f, "first").arg("api").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let file = dir.join(".internal/compose.dependencies.override.yml");
    let data: serde_json::Value =
        serde_yaml_ng::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(
        data["services"]["api"]["entrypoint"],
        json!(["/bin/sh", "/hack-dependency-cache-install.sh"])
    );
    assert_eq!(
        data["volumes"]["shared_data"]["name"],
        "hack-cache-app-demo-shared_data-e5f102fd51178cd1"
    );
    let bind = &data["services"]["api"]["volumes"][0];
    assert_eq!(bind["read_only"], true);
    let path = std::path::Path::new(bind["source"].as_str().unwrap());
    assert_eq!(path.parent().unwrap(), dir.join(".internal"));
    let script = fs::read_to_string(path).unwrap();
    assert!(script.contains(r#"'it'\''s @@TARGET@@'"#));
    assert!(script.contains("'verify-tool' '@@VERIFY@@'"));
    assert_eq!(fs::metadata(path).unwrap().mode() & 0o777, 0o644);
    assert_eq!(fs::metadata(file).unwrap().mode() & 0o777, 0o600);
    let second = cmd(&f, "change").arg("api").output().unwrap();
    assert_eq!(second.status.code(), Some(1), "{second:?}");
    calls(&f, "consumer\n");
}

fn cached_consumer() -> Fixture {
    let f = setup();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        r#"name: shop
services:
  deps:
    image: scratch
    platform: linux/amd64
    labels:
      hack.dependencies.cache-volume: modules
    volumes: [modules:/pkg]
    command: [bun, install]
  api:
    image: scratch
    volumes: [modules:/app:ro]
volumes:
  modules: {}
"#,
    )
    .unwrap();
    fs::write(f.path.join("bun.lock"), "first\n").unwrap();
    f.script(
        "docker",
        r#"
case " $* " in
 *" run --rm --no-deps deps ")
    echo init >> "$HOME/calls"
    echo installer-stdout
    echo installer-stderr >&2
    case "$MODE" in
    change) echo updated >> "$HOME/bun.lock";;
    fail) exit 27;;
    block)
      trap 'echo TERM >> "$HOME/ended";exit 0' TERM
      trap 'echo HUP >> "$HOME/ended";exit 0' HUP
      # The child must be in the group before readiness. Otherwise a shell
      # can fork sleep after the signal and postpone its trap until forced exit.
      sh -c 'echo ready > "$HOME/ready"; exec sleep 9';exit 73;;
    esac ;;
 *" ps --format json ") echo ps >> "$HOME/calls";;
 *" run --rm api task ") echo task >> "$HOME/calls";echo result;;
 *) exit 71;;
esac
"#,
    );
    f
}

#[test]
fn installer_precedes_the_probe_and_cannot_be_replayed_after_changes_or_failure() {
    for (mode, exit, expected) in [
        ("ok", 0, "init\nps\ntask\n"),
        ("change", 1, "init\n"),
        ("fail", 27, "init\n"),
    ] {
        let f = cached_consumer();
        let out = cmd(&f, mode).args(["api", "task"]).output().unwrap();
        assert_eq!(out.status.code(), Some(exit), "{out:?}");
        assert_eq!(
            out.stdout,
            if exit == 0 {
                b"result\n".as_slice()
            } else {
                b""
            }
        );
        let err = String::from_utf8(out.stderr).unwrap();
        for message in [
            "Initializing dependency cache with deps",
            "installer-stdout",
            "installer-stderr",
        ] {
            assert!(err.contains(message), "{err}")
        }
        assert_eq!(
            err.contains("initialization failed for deps (exit 27)"),
            exit == 27
        );
        calls(&f, expected)
    }
}
#[test]
fn detached_runs_and_missing_installer_inputs_refuse_before_dispatch() {
    let f = cached_consumer();
    let out = cmd(&f, "ok")
        .args(["--detach", "--json", "api", "task"])
        .output()
        .unwrap();
    let data: serde_json::Value =
        serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{out:?}"));
    assert_eq!(data["error"]["code"], "E_USAGE", "{out:?}");
    assert!(
        data["error"]["message"]
            .as_str()
            .unwrap()
            .contains("shared dependency cache")
    );
    fs::write(f.path.join(".npmrc"), "registry=${REGISTRY_URL}\n").unwrap();
    let missing = cmd(&f, "ok").args(["api", "task"]).output().unwrap();
    assert!(
        String::from_utf8_lossy(&missing.stderr)
            .contains("credential for service deps: REGISTRY_URL"),
        "{missing:?}"
    );
    assert!(!f.path.join("calls").exists());
    assert!(!f.path.join("transfers").exists());
}
#[test]
fn interrupted_initializer_cannot_start_a_consumer() {
    for (signal, expected) in [(libc::SIGTERM, "TERM\n"), (libc::SIGHUP, "HUP\n")] {
        let f = cached_consumer();
        let mut child = cmd(&f, "block")
            .args(["api", "task"])
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        while !f.path.join("ready").exists() {
            assert!(child.try_wait().unwrap().is_none() && Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10))
        }
        // SAFETY: the CLI is our own unreaped child.
        assert_eq!(unsafe { libc::kill(child.id() as i32, signal) }, 0);
        assert_eq!(child.wait().unwrap().code(), Some(128 + signal));
        assert_eq!(fs::read_to_string(f.path.join("ended")).unwrap(), expected);
        calls(&f, "init\n")
    }
}

#[path = "common/lifecycle.rs"]
mod lifecycle;
#[test]
fn a_one_off_command_has_no_authority_over_lifecycle_ownership() {
    let f = setup();
    lifecycle::unrelated_owner(&f, || {
        let out = cmd(&f, "0").args(["api", "--", "true"]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        calls(&f, "ps\nrun\n");
    });
}
