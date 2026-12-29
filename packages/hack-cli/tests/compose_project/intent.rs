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

// Use a pending Apple Silicon preview selection on all test hosts. The
// missing Native executable must never be needed for retained Compose data.
fn preview(f: &Fixture) -> std::process::Command {
    let mut command = f.cmd();
    command
        .env("HACK_HOME", f.path.join("state"))
        .env("HACK_CANDIDATE_DEFAULT", "native")
        .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
        .env("HACK_CANDIDATE_CLI_HOME", f.path.join("preview"))
        .env("HACK_CANDIDATE_NATIVE_HOME", f.path.join("preview/native"))
        .env("HACK_NATIVE_BINARY", f.path.join("no-vm"))
        .arg("--no-interactive");
    command
}

fn inspect_preview(f: &Fixture) -> std::process::Output {
    preview(f)
        .args(["config", "get", "runtime.engine", "--json"])
        .output()
        .unwrap()
}

#[test]
fn generated_inputs_keep_a_stopped_project_on_compose_without_volumes() {
    let f = marked();
    assert!(cmd(&f, "down").output().unwrap().status.success());
    let state: Value =
        serde_json::from_slice(&fs::read(f.path.join(super::STATE)).unwrap()).unwrap();
    assert_eq!(state["entries"], json!([]));
    assert!(!f.path.join("live").exists());
    let before = actions(&f);
    let probe = inspect_preview(&f);
    assert!(probe.status.success(), "{:?}", decode(&probe));
    let choice = decode(&probe);
    assert_eq!(choice["data"]["engine"], "compose");
    assert_eq!(choice["data"]["engine_source"], "default");
    assert_eq!(actions(&f), before);
    let start = preview(&f).args(["up", "--json"]).output().unwrap();
    assert!(start.status.success(), "{:?}", decode(&start));
    assert!(f.path.join("live").exists());
    assert_eq!(registered(&f)["projects"][0]["autostart"]["paused"], false);
    assert!(!f.path.join("preview/projects.json").exists());
    assert!(!actions(&f).contains("replay"));
}

#[test]
fn branch_checks_the_main_copy_separately_before_and_after_its_first_launch() {
    let f = marked();
    assert!(cmd(&f, "down").output().unwrap().status.success());
    let main = f.path.join(".hack/.internal/compose.runtime.override.yml");
    let original = fs::read_to_string(&main).unwrap();
    let rows = f.path.join("rows");
    fs::write(
        &rows,
        fs::read_to_string(&rows)
            .unwrap()
            .replace("orchard", "orchard--qa"),
    )
    .unwrap();
    for _ in 0..2 {
        let before = actions(&f);
        fs::write(&main, original.replace("orchard", "another")).unwrap();
        let refused = preview(&f)
            .args(["up", "--branch", "qa", "--json"])
            .output()
            .unwrap();
        assert!(!refused.status.success());
        assert_eq!(decode(&refused)["error"]["code"], "E_COMPOSE_FAILED");
        assert_eq!(actions(&f), before);
        fs::write(&main, &original).unwrap();
        for verb in ["up", "down"] {
            let result = preview(&f)
                .args([verb, "--branch", "qa", "--json"])
                .output()
                .unwrap();
            assert!(result.status.success(), "{}: {:?}", verb, decode(&result));
            assert_eq!(fs::read_to_string(&main).unwrap(), original);
            assert_eq!(registered(&f)["projects"][0]["autostart"]["paused"], true);
        }
    }
    assert!(!actions(&f).contains("replay"));
}

#[test]
fn stopping_with_internal_dns_and_tls_preserves_the_exact_private_route() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let f = fixture();
    let pki = f.path.join("state/caddy/pki");
    fs::create_dir_all(&pki).unwrap();
    fs::set_permissions(f.path.join("state"), fs::Permissions::from_mode(0o700)).unwrap();
    let cert = pki.join("caddy-local-authority.crt");
    fs::write(&cert, "synthetic public export").unwrap();
    fs::set_permissions(&cert, fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(
        f.path.join(".hack/hack.config.json"),
        r#"{"name":"orchard","dev_host":"orchard.hack"}"#,
    )
    .unwrap();
    let file = f.path.join(".hack/docker-compose.yml");
    let model = fs::read_to_string(&file).unwrap();
    fs::write(
        file,
        model.replace("image: scratch", "image: scratch\n    networks: [hack-dev]"),
    )
    .unwrap();
    let routed = |mut command: std::process::Command, dns: &str| {
        command
            .env("HACK_COREDNS_IP", dns)
            .env("HACK_CADDY_IP", "192.0.2.3");
        command
    };
    for verb in ["up", "down"] {
        let out = routed(cmd(&f, verb), "192.0.2.2").output().unwrap();
        assert!(out.status.success(), "{verb}: {:?}", decode(&out));
    }
    let store = f.path.join("state/compose-overrides");
    let instance = fs::read_dir(&store)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("@base.yml");
    let text = fs::read_to_string(&instance).unwrap();
    assert!(text.contains("192.0.2.2") && text.contains("caddy-local-authority.crt"));
    let stats = || {
        [&instance, &cert].map(|file| {
            let m = fs::metadata(file).unwrap();
            (m.ino(), m.mode(), m.ctime(), m.ctime_nsec())
        })
    };
    let before = stats();
    for (dns, ok) in [("192.0.2.2", true), ("192.0.2.9", false)] {
        let result = routed(preview(&f), dns)
            .args(["config", "get", "runtime.engine", "--json"])
            .output()
            .unwrap();
        assert_eq!(result.status.success(), ok, "{:?}", decode(&result));
        if ok {
            assert_eq!(decode(&result)["data"]["engine"], "compose");
        } else {
            assert_eq!(decode(&result)["error"]["code"], "E_COMPOSE_FAILED");
        }
        assert_eq!(stats(), before);
    }
}

#[test]
fn compose_selection_keeps_the_callers_autostart_registry() {
    use std::os::unix::fs::PermissionsExt;
    for pinned in [false, true] {
        let f = marked();
        if pinned {
            let path = f.path.join(".hack/hack.config.json");
            let mut cfg: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            cfg["runtime"] = json!({"engine":"compose"});
            fs::write(path, serde_json::to_vec(&cfg).unwrap()).unwrap();
        }
        let dir = f.path.join("preview");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let list = dir.join("projects.json");
        let original = br#"{"projects":[]}"#;
        fs::write(&list, original).unwrap();
        fs::set_permissions(&list, fs::Permissions::from_mode(0o600)).unwrap();
        let before = actions(&f);
        let mismatch = preview(&f)
            .args([
                "down",
                "--target",
                "local",
                "--expect-compose-project",
                "other",
                "--json",
            ])
            .output()
            .unwrap();
        assert!(!mismatch.status.success());
        assert_eq!(registered(&f)["projects"][0]["autostart"]["paused"], false);
        assert_eq!(fs::read(&list).unwrap(), original);
        assert_eq!(actions(&f), before);
        for (verb, paused) in [("down", true), ("up", false)] {
            let out = preview(&f).args([verb, "--json"]).output().unwrap();
            assert!(out.status.success(), "{verb} {pinned}: {:?}", decode(&out));
            assert_eq!(registered(&f)["projects"][0]["autostart"]["paused"], paused);
            assert_eq!(fs::read(&list).unwrap(), original);
            assert!(!dir.join("autostart-locks").exists());
            assert!(!dir.join("activity.jsonl").exists());
        }
        assert!(!actions(&f).contains("replay"));
    }
}

#[test]
fn stopped_metadata_does_not_override_uncertain_inventory() {
    use std::os::unix::fs::symlink;
    let f = marked();
    assert!(cmd(&f, "down").output().unwrap().status.success());
    let runtime = f.path.join(".hack/.internal/compose.runtime.override.yml");
    let environment = f.path.join(".hack/.internal/compose.env.override.yml");
    let original = fs::read_to_string(&runtime).unwrap();
    let inputs = fs::read_to_string(&environment).unwrap();
    let before = actions(&f);
    let refuse = || {
        let out = inspect_preview(&f);
        assert!(!out.status.success());
        assert_eq!(decode(&out)["error"]["code"], "E_COMPOSE_FAILED");
        assert_eq!(actions(&f), before);
    };
    fs::write(&runtime, original.replace("orchard", "another")).unwrap();
    refuse();
    fs::write(&runtime, &original).unwrap();
    fs::write(&environment, format!("{inputs}volumes: {{other: {{}}}}\n")).unwrap();
    refuse();
    fs::write(
        &environment,
        "services:\n  web:\n    environment:\n      MODE: \"${MODE}\"\n",
    )
    .unwrap();
    refuse();
    fs::write(&environment, &inputs).unwrap();
    let moved = f.path.join("other");
    fs::rename(&runtime, &moved).unwrap();
    symlink(&moved, &runtime).unwrap();
    refuse();
    fs::remove_file(&runtime).unwrap();
    fs::rename(&moved, &runtime).unwrap();
    f.script("docker", &format!(r#"
if test "$1" = info; then
    if test -f "$HOME/probed";then echo 'volumes: {{extra: {{}}}}' >> "$HOME/.hack/.internal/compose.env.override.yml";fi
    touch "$HOME/probed"
fi
{}"#,super::DOCKER));
    refuse();
    assert_ne!(fs::read_to_string(&environment).unwrap(), inputs);
    fs::write(&environment, &inputs).unwrap();
    f.script(
        "docker",
        &format!(
            r#"
if test "$1" = info; then
    if test -f "$HOME/queried";then echo swapped;exit;fi
    touch "$HOME/queried"
fi
{}"#,
            super::DOCKER
        ),
    );
    refuse();
    f.script(
        "docker",
        &format!(
            r#"
if test "$1" = volume && test "$4" = name=orchard_items;then echo orchard_items;exit;fi
{}"#,
            super::DOCKER
        ),
    );
    let file = f.path.join(".hack/docker-compose.yml");
    let model = fs::read_to_string(&file).unwrap();
    fs::write(&file, format!("{model}volumes:\n  items: {{}}\n")).unwrap();
    refuse();
    f.script("docker", super::DOCKER);
    assert_eq!(decode(&inspect_preview(&f))["data"]["engine"], "compose");
}
