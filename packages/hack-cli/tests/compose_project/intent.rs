use super::{Fixture, actions, cmd, decode, fixture, hooks};
use serde_json::{Value, json};
use std::{fs, path::Path};

fn registered(f: &Fixture) -> Value {
    let raw = fs::read(f.path.join("state/projects.json")).unwrap();
    let data: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(data["projects"].as_array().unwrap().len(), 1);
    data
}

fn save(f: &Fixture, state: &Value) {
    fs::write(
        f.path.join("state/projects.json"),
        serde_json::to_vec_pretty(state).unwrap(),
    )
    .unwrap();
}

fn marked() -> Fixture {
    let f = fixture();
    f.script(
        "hack-cli-compat",
        "echo replay >> \"$HOME/actions\";exit 42",
    );
    let up = cmd(&f, "up").arg("--always").output().unwrap();
    assert!(up.status.success(), "{up:?}");
    let data = registered(&f);
    assert_eq!(
        data["projects"][0]["autostart"],
        json!({"branch":null,"paused":false,"lastAttemptBootId":null,"lastResult":null})
    );
    f
}

#[test]
fn stop_pauses_and_start_resumes_only_the_marked_instance() {
    let f = marked();
    let mut data = registered(&f);
    let row = &mut data["projects"][0];
    row["autostart"]["lastAttemptBootId"] = json!("saved-boot");
    row["autostart"]["lastResult"] =
        json!({"status":"failed","at":"then","reason":"offline","future":true});
    row["autostart"]["future"] = json!([1, 2]);
    let mut expected = row["autostart"].clone();
    data["autostartGlobal"] = json!({"paused":true});
    save(&f, &data);
    for (verb, paused) in [("down", true), ("up", false)] {
        let out = cmd(&f, verb).output().unwrap();
        let report = decode(&out);
        assert!(out.status.success(), "{report}");
        expected["paused"] = json!(paused);
        let now = registered(&f);
        assert_eq!(now["projects"][0]["autostart"], expected);
        assert_eq!(now["autostartGlobal"], data["autostartGlobal"]);
    }
    let mut prior = registered(&f);
    prior["projects"][0]["autostart"]["branch"] = json!("other");
    save(&f, &prior);
    let out = cmd(&f, "down").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(registered(&f)["projects"][0]["autostart"]["paused"], false);
    assert!(!actions(&f).contains("replay"));
}

#[test]
fn restart_preserves_a_pause_and_an_explicit_opt_in_retains_history() {
    let f = marked();
    let mut prior = registered(&f);
    let policy = &mut prior["projects"][0]["autostart"];
    policy["paused"] = json!(true);
    policy["lastAttemptBootId"] = json!("boot");
    save(&f, &prior);
    let out = cmd(&f, "restart").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        registered(&f)["projects"][0]["autostart"],
        prior["projects"][0]["autostart"]
    );
    let out = cmd(&f, "up").arg("--always").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    prior["projects"][0]["autostart"]["paused"] = json!(false);
    assert_eq!(
        registered(&f)["projects"][0]["autostart"],
        prior["projects"][0]["autostart"]
    );
}

#[test]
fn a_hook_cannot_retarget_a_marker_and_authorize_the_next_dispatch() {
    let f = fixture();
    f.script(
        "hack-cli-compat",
        "echo replay >> \"$HOME/actions\";exit 42",
    );
    hooks(
        &f,
        json!({"up":{"before":[
            r#"echo once >> actions; test ! -e "$HACK_HOME/projects.json.lock" || exit 94; sed 's/"paused": false/"paused": true/' "$HACK_HOME/projects.json" > "$HACK_HOME/updated";mv "$HACK_HOME/updated" "$HACK_HOME/projects.json""#,
            "echo duplicate >> actions"
        ]}}),
        json!([]),
    );
    let out = cmd(&f, "up").arg("--always").output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(actions(&f), "once\n");
    assert_eq!(registered(&f)["projects"][0]["autostart"]["paused"], true);
}

#[test]
fn a_mismatched_desktop_target_cannot_pause_an_opted_in_project() {
    let f = marked();
    let before = registered(&f);
    let n = actions(&f);
    let out = cmd(&f, "down")
        .args(["--target", "local", "--expect-compose-project", "elsewhere"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(registered(&f), before);
    assert_eq!(actions(&f), n);
}

fn exercise(use_reference: bool) -> Vec<Value> {
    let f = fixture();
    let reference = std::env::var_os("HACK_CLI_REFERENCE").unwrap();
    let exe = if use_reference {
        Path::new(&reference)
    } else {
        &f.binary
    };
    let mut history = vec![];
    for args in [
        &["up", "--always"][..],
        &["restart"],
        &["down"],
        &["up"],
        &["down"],
    ] {
        let out = f
            .command_at(exe)
            .env("HACK_HOME", f.path.join("state"))
            .arg("--no-interactive")
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        let report = decode(&out);
        assert!(out.status.success(), "{args:?}: {report}");
        let state = registered(&f);
        let row = &state["projects"][0];
        assert_eq!(row["repoRoot"], f.path.to_str().unwrap());
        assert_eq!(row["projectDir"], f.path.join(".hack").to_str().unwrap());
        history.push(json!([
            row["name"],
            row["autostart"],
            report["ok"],
            actions(&f).lines().count()
        ]));
    }
    history
}

#[test]
#[ignore = "requires a compiled TypeScript reference"]
fn compose_opt_in_matches_the_reference_across_restarts_and_stops() {
    assert_eq!(exercise(false), exercise(true));
    assert_eq!(branch_history(false), branch_history(true));
}

fn branch_history(use_reference: bool) -> Vec<Value> {
    let f = fixture();
    f.script(
        "hack-cli-compat",
        "echo replay >> \"$HOME/actions\";exit 42",
    );
    let file = f.path.join("rows");
    let rows = fs::read_to_string(&file)
        .unwrap()
        .replace("orchard", "orchard--qa");
    fs::write(&file, rows).unwrap();
    let reference = std::env::var_os("HACK_CLI_REFERENCE");
    let exe = if use_reference {
        Path::new(reference.as_deref().unwrap())
    } else {
        &f.binary
    };
    let mut history = Vec::new();
    for (verb, always, paused) in [
        ("up", true, false),
        ("down", false, true),
        ("up", false, false),
        ("down", false, true),
    ] {
        let mut command = f.command_at(exe);
        command
            .env("HACK_HOME", f.path.join("state"))
            .arg("--no-interactive")
            .arg(verb)
            .args(["--branch", "qa", "--json"]);
        if always {
            command.arg("--always");
        }
        let out = command.output().unwrap();
        assert!(out.status.success(), "{verb}: {out:?}");
        let state = registered(&f);
        let policy = &state["projects"][0]["autostart"];
        assert_eq!(policy["branch"], "qa");
        assert_eq!(policy["paused"], paused);
        history.push(json!([policy, decode(&out)["ok"]]));
    }
    assert!(!actions(&f).contains("replay"));
    history
}
#[test]
fn branch_opt_in_follows_the_explicit_instance() {
    branch_history(false);
}
