use super::*;
use crate::activity::Lifecycle;
use crate::native::direct::{definition::Definition, intent::Intent};
use std::{env, process::Command};

const CHILD: &str = "HACK_TEST_DIRECT_MANUAL_HOME";

#[test]
fn manual_commands_only_change_the_matching_registration() {
    if let Some(home) = env::var_os(CHILD) {
        let home = std::path::PathBuf::from(home);
        let root = env::current_dir().unwrap();
        assert_eq!(home, root.parent().unwrap().join("native"));
        if crate::settings::pending_candidate() {
            borrowed(&home);
        } else {
            manual(&root, &home);
        }
        return;
    }

    // Exercise the real registry writer without using the contributor's home.
    let (_base, p, h) = fixture();
    let mut run = Command::new(env::current_exe().unwrap());
    run.args([
        "--exact",
        "native::direct::tests::intent::manual_commands_only_change_the_matching_registration",
        "--nocapture",
    ])
    .current_dir(&p.root)
    .env_clear()
    .env("PATH", "/usr/bin:/bin")
    .env("HOME", &h)
    .env("HACK_RUNTIME_BACKEND", "native")
    .env(CHILD, &h);
    let check = |cmd: &mut Command| {
        let result = cmd.output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"));
        result
    };
    check(&mut run);
    let state = h.join(".hack/projects.json");
    let before = fs::read(&state).unwrap();
    let candidate = h.join("candidate");
    let result = check(
        run.env("HACK_CANDIDATE_DEFAULT", "native")
            .env("HACK_CANDIDATE_ENTRYPOINT", h.join("hack-next"))
            .env("HACK_CANDIDATE_CLI_HOME", &candidate)
            .env("HACK_CANDIDATE_NATIVE_HOME", h.join("vm"))
            .env("HACK_NATIVE_BINARY", h.join("fake-runtime")),
    );
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(stdout.contains("E_USAGE") && stdout.contains("no registration for this name"));
    assert_eq!(before, fs::read(&state).unwrap());
    assert!(!candidate.join("projects.json").exists());
}

fn borrowed(home: &Path) {
    let cmd = CLI
        .parse(&["up", "--project", "project", "--always", "-d", "--json"].map(Into::into))
        .unwrap();
    let p = Project::select_direct(&cmd).unwrap();
    assert_eq!(p.borrowed_registration(), Some(true));
    let signal = AtomicUsize::new(0);
    let path = home.join("fake-runtime");
    let client = Client {
        project: &p,
        branch: None,
        home,
        binary: &path,
        pin: RuntimeFile::executable(&path, true).unwrap().0,
        signal: &signal,
        validate: &|| Some(()),
        authority: &|| Some(()),
    };
    let activity = Lifecycle::select(&cmd, &p).unwrap();
    let definition = Definition::read(&cmd, &p).unwrap();
    let Some(Err(answer)) = Intent::select(activity, &cmd, &client, &definition) else {
        panic!("borrowed project must not opt in");
    };
    assert_ne!(answer.unwrap(), ExitCode::SUCCESS);
}

fn manual(root: &Path, home: &Path) {
    assert_eq!(
        crate::project::registration::home(),
        Some(home.join(".hack"))
    );
    let state = home.join(".hack/projects.json");
    assert!(!state.exists());
    let p = Project::exact(root, &root.join(".hack")).unwrap();
    let path = respond(home, "exit 99");
    let signal = AtomicUsize::new(0);
    let read = || serde_json::from_slice::<Value>(&fs::read(&state).unwrap()).unwrap();
    let parse = |args: &[&str]| {
        CLI.parse(&args.iter().copied().map(Into::into).collect::<Vec<_>>())
            .unwrap()
    };
    let apply = |args: &[&str], late: bool| {
        let cmd = parse(args);
        let client = Client {
            project: &p,
            branch: cmd.value("branch"),
            home,
            binary: &path,
            pin: RuntimeFile::executable(&path, true).unwrap().0,
            signal: &signal,
            validate: &|| Some(()),
            authority: &|| Some(()),
        };
        let definition = Definition::read(&cmd, &p).expect("project format");
        let selected = Lifecycle::select(&cmd, &p).unwrap();
        let intent = Intent::select(selected, &cmd, &client, &definition)
            .unwrap()
            .unwrap();
        if late {
            let mut data = read();
            data["projects"][0]["autostart"]["lastAttemptBootId"] = json!("new");
            fs::write(&state, data.to_string()).unwrap();
            assert!(!intent.admitted());
        }
        let effect = intent.publish(&cmd, &client, &definition);
        if effect.is_some() {
            assert!(intent.admitted());
        }
        effect
    };

    assert_eq!(apply(&["up", "-d"], false), Some(false));
    assert!(!state.exists());
    assert_eq!(apply(&["up", "-d", "--always"], false), Some(true));
    let mut data = read();
    let row = &mut data["projects"][0];
    assert_eq!(row["autostart"]["paused"], false);
    row["autostart"]["future"] = json!([true]);
    row["worktrees"] = json!([{"path": home.join("other-checkout"),"branch":"topic"}]);
    let mut expected = row["autostart"].clone();
    fs::write(&state, data.to_string()).unwrap();
    let assert_marker = |expected: &Value| {
        let current = read();
        assert_eq!(&current["projects"][0]["autostart"], expected);
        assert_eq!(
            current["projects"][0]["worktrees"],
            data["projects"][0]["worktrees"]
        );
    };
    for authored in [false, true] {
        if authored {
            if !cfg!(direct_authored) {
                break;
            }
            fs::remove_file(p.dir.join("docker-compose.yml")).unwrap();
            fs::write(p.dir.join("hack.project.json"),r#"{"schema_version":1,"name":"project","services":{"app":{"image":"busybox:1.37"}}}"#).unwrap();
        }
        assert_eq!(apply(&["down", "--branch", "topic"], false), Some(false));
        assert_marker(&expected);
        assert_eq!(apply(&["down"], false), Some(true));
        expected["paused"] = json!(true);
        assert_marker(&expected);
        assert_eq!(apply(&["restart"], false), Some(false));
        assert_marker(&expected);
        assert_eq!(apply(&["up", "-d"], false), Some(true));
        expected["paused"] = json!(false);
        assert_marker(&expected);
    }
    assert_eq!(apply(&["down"], true), None);
    expected["lastAttemptBootId"] = json!("new");
    assert_marker(&expected);
}
