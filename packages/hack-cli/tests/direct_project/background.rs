//! End-to-end detached commands with the release supervisor, private journal
//! and a real Direct VM. The installed archive has no compatibility launcher.
use super::*;

fn receipt(project: &Project, args: &[&str], reused: bool) -> String {
    let result: Value = serde_json::from_slice(&project.run(args)).unwrap();
    let data = &result["data"];
    assert_eq!(result["ok"], true);
    assert_eq!(data["reused"], reused);
    assert_eq!(data["stallDetection"], "unavailable");
    assert_eq!(data["liveOutput"], "unavailable");
    data["commandId"].as_str().unwrap().to_owned()
}

fn events(project: &Project, id: &str) -> Vec<Value> {
    let response = project.run(&[
        "commands",
        "read",
        id,
        "--follow",
        "--wait-ms",
        "20000",
        "--json",
    ]);
    let mut events: Vec<Value> = std::str::from_utf8(&response)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events.pop().unwrap()["ended"], true);
    for kind in ["command.accepted", "command.started", "command.ended"] {
        assert_eq!(
            events.iter().filter(|e| e["type"] == kind).count(),
            1,
            "{kind}"
        );
    }
    events
}

#[test]
#[ignore = "requires an isolated Apple Silicon installation and access to the fixture registry"]
fn installed_background_commands() {
    assert_eq!((env::consts::OS, env::consts::ARCH), ("macos", "aarch64"));
    let project = Project::create();
    fs::write(project.root.join("project/.hack/hack.env.default.yaml"),
        "version: 1\nsecretsprovider: project_key\nvalues:\n  app:\n    DETACHED_MARK: from-the-layer\n").unwrap();
    project.run(&["up", "-d", "--wait", "--json"]);
    let before = project.observe()["data"]["run"].clone();
    assert!(before.is_object() || before.is_string());
    for (op, code) in [("exec", 7), ("run", 0)] {
        let expected = code.to_string();
        let args = [
            op,
            "--detach",
            "--json",
            "--request-key",
            op,
            "--workdir=/tmp",
            "app",
            "--",
            "/bin/sh",
            "-ec",
            r#"
                test "$PWD" = /tmp
                test "$DETACHED_MARK" = from-the-layer
                if IFS= read -r line; then exit 42; fi
                printf '%s\n' "$1"
                exit "$2"
            "#,
            "verify",
            "--json",
            &expected,
        ];
        let id = receipt(&project, &args, false);
        assert_eq!(id, receipt(&project, &args, true));
        let events = events(&project, &id);
        let end = &events.last().unwrap()["payload"];
        assert_eq!(end["exitCode"], code, "{op}");
        assert_eq!(
            end["outcome"],
            if code == 0 { "succeeded" } else { "failed" }
        );
        assert!(end.get("containerProcess").is_none());
        let mut stdout = String::new();
        for e in &events {
            if e["type"] == "command.output" && e["payload"]["stream"] == "stdout" {
                stdout.push_str(e["payload"]["text"].as_str().unwrap());
            }
        }
        assert!(stdout == "--json\n", "unexpected {op} stream shape");
        assert_eq!(id, receipt(&project, &args, true));
    }
    let long = [
        "run",
        "--detach",
        "--request-key=long",
        "--json",
        "--timeout-ms=2000",
        "app",
        "--",
        "/bin/sh",
        "-c",
        "exec sleep 15",
    ];
    let id = receipt(&project, &long, false);
    let journal = events(&project, &id);
    let end = &journal.last().unwrap()["payload"];
    assert_eq!(end["outcome"], "timed_out");
    assert_eq!(end["containerProcess"], "not_confirmed");
    assert!(project.observe()["data"]["run"] == before);
    project.run(&["down", "--json"]);
    project.quiet();
    assert_eq!(id, receipt(&project, &long, true));
    assert!(!project.root.join("n/.hack-local/pool").exists());
}
