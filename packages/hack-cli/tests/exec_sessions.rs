//! Drive the installed command layout with an inert runtime. No fallback is
//! allowed after the first request, including when its output is incomplete.
mod common;
use common::Fixture;
use serde_json::{Value, json};
use std::{fs, process::Command};

fn candidate(f: &Fixture) -> Command {
    let mut cmd = f.cmd();
    cmd.env("HACK_CANDIDATE_DEFAULT", "native")
        .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
        .env("HACK_NATIVE_BINARY", f.path.join("hack-native"))
        .env("HACK_CANDIDATE_NATIVE_HOME", f.path.join("managed"))
        .env("HACK_CANDIDATE_CLI_HOME", f.path.join("cli"))
        .env("HACK_HOME", f.path.join("caller"))
        .env("PRIVATE_TEST_MARKER", "present")
        .arg("exec-sessions");
    cmd
}

const SESSION: &str = "00000000-0000-4000-8000-000000000001";
const RUN: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const RUNTIME: &str = r#"
printf 'called\n' >> "$HOME/count"
test "$#" = 6 && test "$1" = --candidate-root && test "$2" = "$HOME/managed" || exit 86
test "$3 $4 $5 $6" = "graph interactive-sessions --reconcile --json"
test -z "${PRIVATE_TEST_MARKER+x}${HACK_CANDIDATE_DEFAULT+x}${HACK_NATIVE_BINARY+x}${HACK_CANDIDATE_NATIVE_HOME+x}${HACK_HOME+x}"
cat "$HOME/reply"
"#;

#[test]
fn incomplete_reconciliation_keeps_the_current_listing_and_exits_one() {
    let f = Fixture::new();
    f.script("hack-native", RUNTIME);
    let reply = json!({"reconciled":false,"version":1,"sessions":[{
        "has_exec":true,"service":"web.1","session":SESSION,"run":RUN
    }]});
    fs::write(f.path.join("reply"), reply.to_string()).unwrap();
    let result = candidate(&f)
        .args(["--reconcile", "--json"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert!(result.stderr.is_empty());
    let expected = format!(
        r#"{{"version":1,"sessions":[{{"session":"{SESSION}","run":"{RUN}","service":"web.1","has_exec":true}}],"reconciled":false}}"#
    );
    assert_eq!(result.stdout, format!("{expected}\n").as_bytes());
    let result = candidate(&f).arg("--reconcile").output().unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(result.stderr.is_empty());
    assert_eq!(
        String::from_utf8(result.stdout).unwrap(),
        format!(
            "1 retained interactive session(s) in this native home.\nweb.1 run={RUN} session={SESSION} exec recorded\nRun hack exec-sessions --reconcile to clear proven exits; otherwise use hack down for the affected project.\nReconciliation was incomplete; the listing above reflects the evidence that remains.\n"
        )
    );
    fs::write(
        f.path.join("reply"),
        r#"{"reconciled":true,"version":1,"sessions":[]}"#,
    )
    .unwrap();
    let result = candidate(&f).arg("--reconcile").output().unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"0 retained interactive session(s) in this native home.\n"
    );
    assert_eq!(
        fs::read_to_string(f.path.join("count")).unwrap(),
        "called\n".repeat(3)
    );
}

#[test]
fn malformed_and_failed_reconciliation_never_replays_or_discloses_detail() {
    let f = Fixture::new();
    f.script("hack-cli-compat", "touch replayed; exit 83");
    f.script("hack-native", RUNTIME);
    let row = json!({"service":"web","session":SESSION,"run":RUN,"has_exec":false});
    let mut untrusted = row.clone();
    untrusted["argv"] = json!(["private-canary"]);
    let run = || {
        let result = candidate(&f)
            .args(["--reconcile", "--json"])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1), "{result:?}");
        assert!(result.stderr.is_empty());
        assert!(!String::from_utf8_lossy(&result.stdout).contains("private-canary"));
        let doc: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(doc["error"]["code"], "E_UNEXPECTED");
        doc["error"]["message"].as_str().unwrap().to_owned()
    };
    for (value, expected) in [
        (
            json!({"version":1,"sessions":[untrusted],"reconciled":false}),
            "invalid",
        ),
        (
            json!({"version":1,"sessions":[row,row],"reconciled":false}),
            "duplicate",
        ),
        (
            json!({"version":1,"sessions":[],"argv":"private-canary"}),
            "unavailable",
        ),
    ] {
        fs::write(f.path.join("reply"), value.to_string()).unwrap();
        assert!(run().contains(expected));
    }
    fs::write(f.path.join("reply"), "private-canary").unwrap();
    assert!(run().contains("invalid control response"));
    f.script(
        "hack-native",
        r#"echo called >> "$HOME/count"
echo '{"code":"session_store_changed","message":"private-canary"}' >&2
exit 2"#,
    );
    assert_eq!(
        run(),
        "Native runtime request failed (session_store_changed); inspect owned state before retrying."
    );
    assert_eq!(
        fs::read_to_string(f.path.join("count")).unwrap(),
        "called\n".repeat(5)
    );
    assert!(!f.path.join("replayed").exists());
}

#[test]
fn debug_does_not_change_session_ownership_or_echo_untrusted_output() {
    let f = Fixture::new();
    f.script("hack-native", RUNTIME);
    f.script("hack-cli-compat", "touch replayed; exit 83");
    fs::write(f.path.join("reply"), "untrusted-reply").unwrap();
    for setting in ["1", "yes", "  TRUE ", "On", "no"] {
        let result = candidate(&f)
            .env("HACK_DEBUG", setting)
            .arg("--reconcile")
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1));
        assert!(result.stdout.is_empty());
        let error = String::from_utf8(result.stderr).unwrap();
        assert_eq!(error.matches("invalid control response").count(), 1);
        assert_eq!(
            error.matches("DEBUG:").count(),
            usize::from(setting != "no")
        );
        assert!(!error.contains("untrusted-reply"));
        assert!(!error.contains(f.path.to_str().unwrap()));
    }
    let result = candidate(&f)
        .env("HACK_DEBUG", "1")
        .args(["--reconcile", "--json"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(result.stderr.is_empty());
    let json: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(json["ok"], false);
    assert!(!json.to_string().contains("untrusted-reply"));
    assert!(!json.to_string().contains("DEBUG:"));
    assert_eq!(
        fs::read_to_string(f.path.join("count")).unwrap(),
        "called\n".repeat(6)
    );
    assert!(!f.path.join("replayed").exists());
}

#[test]
fn project_then_caller_selection_precedes_candidate_activation() {
    let f = Fixture::new();
    f.script("hack-native", RUNTIME);
    f.script("hack-cli-compat", "touch deferred; exit 83");
    fs::create_dir(f.path.join("caller")).unwrap();
    let global = f.path.join("caller/hack.config.json");
    fs::write(&global, r#"{"runtime":{"engine":"compose"}}"#).unwrap();
    fs::write(
        f.path.join("reply"),
        r#"{"version":1,"sessions":[],"reconciled":true}"#,
    )
    .unwrap();
    let run = || candidate(&f).arg("--reconcile").output().unwrap();
    let compose = run();
    assert_eq!(compose.status.code(), Some(1));
    assert!(compose.stdout.is_empty());
    assert_eq!(
        compose.stderr,
        b"ERROR: exec-sessions requires the native candidate CLI and its selected native home.\n"
    );
    let project = f.path.join(".hack/hack.config.json");
    fs::write(
        &project,
        r#"{"schema_version":1,"runtime":{"engine":"native"}}"#,
    )
    .unwrap();
    assert!(run().status.success());
    fs::write(&global, r#"{"runtime":{"engine":"native"}}"#).unwrap();
    fs::write(
        &project,
        r#"{"schema_version":1,"runtime":{"engine":"compose"}}"#,
    )
    .unwrap();
    let overridden = candidate(&f)
        .env("HACK_NATIVE_HOME", f.path.join("other"))
        .arg("--json")
        .output()
        .unwrap();
    let doc: Value = serde_json::from_slice(&overridden.stdout).unwrap();
    assert_eq!(doc["error"]["code"], "E_UNEXPECTED");
    let mismatch = candidate(&f)
        .env("HACK_RUNTIME_BACKEND", "native")
        .env("HACK_NATIVE_HOME", f.path.join("other"))
        .arg("--json")
        .output()
        .unwrap();
    let doc: Value = serde_json::from_slice(&mismatch.stdout).unwrap();
    assert_eq!(doc["error"]["code"], "E_CONFIG_INVALID");
    assert_eq!(
        fs::read_to_string(f.path.join("count")).unwrap(),
        "called\n"
    );
    assert!(!f.path.join("deferred").exists());
    fs::write(&project, "{}").unwrap();
    fs::write(f.path.join(".hack/docker-compose.yml"), "services: {}").unwrap();
    assert_eq!(run().status.code(), Some(83));
    assert!(f.path.join("deferred").is_file());
    assert_eq!(
        fs::read_to_string(f.path.join("count")).unwrap(),
        "called\n"
    );
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn linked_listing_reports_only_public_fields_without_acquiring_the_mutation_lock() {
    use hack_runtime_core::{
        Candidate,
        provider::interactive_session::{self, Backend, Binding},
    };
    use std::os::unix::fs::DirBuilderExt;
    let f = Fixture::new();
    f.script("hack-native", "touch invoked; exit 85");
    let home = f.path.join("managed");
    let missing = candidate(&f).arg("--json").output().unwrap();
    let value: Value = serde_json::from_slice(&missing.stdout).unwrap();
    assert!(
        value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("invalid_candidate_home")
    );
    assert!(!home.exists());
    fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
    let empty = candidate(&f).arg("--json").output().unwrap();
    assert_eq!(
        empty.stdout,
        b"{\"version\":1,\"sessions\":[],\"reconciled\":null}\n"
    );
    assert!(!home.join(".hack-local").exists());
    let state = Candidate::discover_installed(&home).unwrap();
    let binding = Binding {
        backend: Backend::Authored,
        namespace: "a".repeat(64),
        run: RUN.into(),
        owner: "c".repeat(32),
        boot: "00000000-0000-4000-8000-000000000002".into(),
        container: "d".repeat(64),
        generation: "2026-11-12T01:02:03.123456789Z".into(),
        service: "web".into(),
    };
    let intent = interactive_session::admit(&state, binding, SESSION).unwrap();
    let listed = candidate(&f).output().unwrap();
    assert!(listed.status.success(), "{listed:?}");
    assert!(
        String::from_utf8(listed.stdout)
            .unwrap()
            .contains("intent only")
    );
    intent.record_exec(&state, &"e".repeat(64)).unwrap();
    let listing = candidate(&f).arg("--json").output().unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&listing.stdout).unwrap(),
        json!({
            "version":1,"sessions":[{"session":SESSION,"run":RUN,"service":"web","has_exec":true}],"reconciled":null
        })
    );
    assert_eq!(interactive_session::retained(&state).unwrap().len(), 1);
    assert!(!f.path.join("invoked").exists());
}
