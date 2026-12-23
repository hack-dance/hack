//! These commands must resolve the store before looking at command-specific
//! inputs. A default engine cannot override a checkout's explicit choice.
use super::{project, reference};
use serde_json::{Value, json};
use std::fs;

const COMMANDS: &[&[&str]] = &[
    &["files", "ls", "app", "/", "--json"],
    &["files", "cat", "$bad", "/foo", "--json"],
    &["use", "--no-interactive"],
    &["data", "cleanup", "--json"],
    &["data", "import", "absent", "--json"],
    &["data", "export", "--json"],
];

#[derive(Clone, Copy, Debug)]
enum Selection {
    Project(&'static str, &'static str),
    Override,
    Candidate(&'static str, bool),
}

#[derive(Debug, PartialEq)]
struct Response {
    code: i32,
    output: Value,
    error: String,
    inspected: bool,
}

fn invoke(selection: Selection, args: &[&str], ts: bool) -> Response {
    let f = project(match selection {
        Selection::Candidate(mode, _) => mode,
        Selection::Project("compose", _) => "truncated",
        _ => "empty",
    });
    f.script("hack-cli-compat", r#"touch "$HOME/transferred"; exit 42"#);
    f.script("hack-native", r#"touch "$HOME/started"; exit 98"#);
    let mut c = if ts {
        f.command_at(&reference())
    } else {
        f.cmd()
    };
    c.env("HACK_HOME", f.path.join("state"))
        .env(
            "DOCKER_HOST",
            format!("unix://{}", f.path.join("unused.sock").display()),
        )
        .env("HACK_NO_INTERACTIVE", "1");
    match selection {
        Selection::Project(_, _) | Selection::Override => {
            let (local, global) = if let Selection::Project(local, global) = selection {
                (local, global)
            } else {
                c.env("HACK_RUNTIME_BACKEND", "native");
                ("compose", "compose")
            };
            fs::write(
                f.path.join(".hack/hack.config.json"),
                json!({"name":"demo","runtime":{"engine":local}}).to_string(),
            )
            .unwrap();
            fs::write(
                f.path.join("state/hack.config.json"),
                json!({"runtime":{"engine":global}}).to_string(),
            )
            .unwrap();
        }
        Selection::Candidate(_, conflict) => {
            c.env("HACK_CANDIDATE_DEFAULT", "native")
                .env("HACK_CANDIDATE_ENTRYPOINT", &f.binary)
                .env("HACK_CANDIDATE_CLI_HOME", f.path.join("next-cli"))
                .env("HACK_CANDIDATE_NATIVE_HOME", f.path.join("next-native"))
                .env("HACK_NATIVE_BINARY", f.path.join("not-installed"));
            if conflict {
                c.env("HACK_NATIVE_HOME", f.path.join("caller-native"));
            }
        }
    }
    let out = c.args(args).output().unwrap();
    for name in [
        "started",
        "actions",
        "transferred",
        "caller-native",
        "next-native",
        "next-cli",
    ] {
        assert!(
            !f.path.join(name).exists(),
            "{selection:?} {args:?} ts={ts} touched {name}"
        );
    }
    let canonical = |bytes: Vec<u8>| {
        String::from_utf8(bytes)
            .unwrap()
            .replace(f.path.to_str().unwrap(), "<fixture>")
    };
    let mut stdout = canonical(out.stdout);
    // An inconclusive helper create returns a per-attempt cleanup command.
    // Check the label and command agree before comparing the rest of the JSON.
    if args[0..2] == ["data", "export"] && stdout.contains("--nonce=") {
        let value: Value = serde_json::from_str(&stdout).unwrap();
        let detail = &value["error"]["detail"]["cleanup"];
        let nonce = detail["label"]
            .as_str()
            .unwrap()
            .strip_prefix("io.hack.data-backup.nonce=")
            .unwrap();
        assert_eq!(nonce.len(), 32);
        assert!(nonce.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(
            detail["hackCommand"]
                .as_str()
                .unwrap()
                .ends_with(&format!("data cleanup --nonce={nonce}"))
        );
        assert_eq!(stdout.matches(nonce).count(), 4);
        let record = f
            .path
            .join("state/data-cleanup")
            .join(format!("{nonce}.json"));
        let receipt: Value = serde_json::from_slice(&fs::read(record).unwrap()).unwrap();
        assert_eq!(receipt["unresolvedCreates"].as_array().unwrap().len(), 1);
        let calls = fs::read_to_string(f.path.join("calls")).unwrap();
        assert_eq!(
            calls
                .lines()
                .filter(|line| line.starts_with("create "))
                .count(),
            1
        );
        assert!(
            !calls
                .lines()
                .any(|line| line.starts_with("rm ") || line.starts_with("container rm "))
        );
        stdout = stdout.replace(nonce, "<nonce>");
    }
    let output = if args.contains(&"--json") {
        serde_json::from_str(&stdout)
            .unwrap_or_else(|_| panic!("{selection:?} {args:?} ts={ts} expected JSON"))
    } else {
        Value::String(stdout)
    };
    Response {
        code: out.status.code().unwrap(),
        output,
        error: canonical(out.stderr),
        inspected: f.path.join("calls").exists(),
    }
}

#[test]
fn explicit_engine_precedes_global_settings_and_invalid_cleanup_nonce() {
    use Selection::*;
    for selection in [Project("native", "compose"), Override] {
        for &args in COMMANDS {
            let response = invoke(selection, args, false);
            assert_eq!(response.code, 1, "{selection:?} {args:?}");
            assert!(!response.inspected);
            if args[0] == "use" {
                assert!(response.error.contains("requires the Compose backend"));
            } else {
                let expected = if args.contains(&"$bad") {
                    "E_USAGE"
                } else {
                    "E_NATIVE_PROJECT_UNSUPPORTED"
                };
                assert_eq!(response.output["error"]["code"], expected, "{args:?}");
            }
        }
    }
    let compose = Project("compose", "native");
    assert_eq!(
        invoke(compose, COMMANDS[3], false).output["error"]["code"],
        "E_USAGE"
    );
    assert_eq!(
        invoke(compose, COMMANDS[4], false).output["error"]["code"],
        "E_BACKUP_INVALID"
    );
    assert!(invoke(compose, COMMANDS[0], false).inspected);
    let failed = invoke(compose, COMMANDS[5], false);
    assert_eq!(failed.code, 1);
    assert_eq!(
        failed.output["error"]["detail"]["cleanup"]["outcome"],
        "unknown"
    );
}

#[test]
fn only_a_native_choice_activates_candidate_homes() {
    for (mode, conflict, expected) in [
        ("ambiguous", true, "E_COMPOSE_FAILED"),
        ("empty", true, "E_CONFIG_INVALID"),
        ("empty", false, "E_NATIVE_PROJECT_UNSUPPORTED"),
        ("owned", true, "E_USAGE"),
        ("volume", true, "E_USAGE"),
    ] {
        let reply = invoke(Selection::Candidate(mode, conflict), COMMANDS[3], false);
        assert!(reply.inspected, "{mode}");
        assert_eq!(reply.code, 1);
        assert_eq!(reply.output["error"]["code"], expected, "{mode}");
    }
}

#[test]
#[ignore = "requires an empty standard identity and matching TypeScript reference"]
fn compose_only_commands_resolve_the_same_store_as_typescript() {
    use Selection::*;
    for selection in [
        Project("native", "compose"),
        Project("compose", "native"),
        Override,
        Candidate("ambiguous", true),
        Candidate("empty", true),
        Candidate("empty", false),
        Candidate("owned", true),
        Candidate("volume", true),
    ] {
        for &args in COMMANDS {
            let rust = invoke(selection, args, false);
            let ts = invoke(selection, args, true);
            assert_eq!(rust, ts, "{selection:?} {args:?}");
        }
    }
}
