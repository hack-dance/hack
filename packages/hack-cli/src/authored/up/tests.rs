use super::*;
use crate::authored::tests::{Store, mkdir, parse, write};
use hack_runtime_core::project::execution::Condition;
use report::{Answer, Observed};
use serde_json::json;

fn snapshot(f: &Store, observation: Value) -> Value {
    f.reply(json!({"outcome":"observed","snapshot":{
        "receipt":f.wire["record"]["receipt"],"observations":{"web":observation}
    }}))
}

fn observe(
    f: &Store,
    args: &[&str],
    read: impl FnOnce(String) -> Option<Value>,
) -> Option<Observed> {
    let cmd = parse(args);
    let up = Up::parse(&cmd).unwrap();
    up.observe(&mut f.select()?, &f.dir, &mut Timings::start()?, read)
        .map(|(result, _)| result)
}

#[test]
fn foreground_and_detached_starts_have_the_same_selector_boundary() {
    let accepted = |args: &[&str]| Up::parse(&parse(args)).is_some();
    assert!(accepted(&["up", "-d", "--no-interactive"]));
    assert!(accepted(&["up", "-d", "web"]));
    assert!(accepted(&["up", "-d", "--timings"]));
    assert!(accepted(&["up", "--json", "--timings-file", "report"]));
    assert!(accepted(&["up", "--json", "--wait", "--offline"]));
    assert!(accepted(&["up"]));
    assert!(accepted(&["up", "--timings"]));
    assert!(accepted(&["up", "--timings-file", "report"]));
    assert!(accepted(&["restart"]));
    for args in [
        &["up", "--json", "--target", "local"][..],
        &["up", "-d", "--always"],
        &["up", "--json", "--offline", "--refresh-images"],
        &["up", "-d", "--env", "BAD=value"],
        &["up", "-d", "--branch", ""],
    ] {
        assert!(!accepted(args), "{args:?}");
    }
}

#[test]
fn ready_requires_a_live_same_run_reply_and_stable_receipts() {
    let f = Store::new();
    let args = ["up", "--json"];
    assert!(observe(&f, &args, |_| panic!("no saved run")).is_none());
    f.save();
    let value = snapshot(&f, json!({"state":"running","health":"healthy"}));
    let direct = observe(&f, &args, |run| {
        assert_eq!(run, "a".repeat(32));
        Some(value.clone())
    });
    assert!(matches!(direct, Some(Observed::Running(_))));
    assert!(observe(&f, &args, |_| None).is_none());
    let mut foreign = value.clone();
    foreign["run"] = json!("b".repeat(32));
    assert!(observe(&f, &args, |_| Some(foreign)).is_none());
    let mut replaced = value.clone();
    replaced["result"]["snapshot"]["receipt"]["resources"]["container:web"]["id"] =
        json!("7".repeat(64));
    assert!(observe(&f, &args, |_| Some(replaced)).is_none());
    assert!(
        observe(&f, &args, |_| {
            fs::rename(&f.record, f.record.with_extension("old")).unwrap();
            write(&f.record, &serde_json::to_vec(&f.wire).unwrap());
            Some(value)
        })
        .is_none()
    );
}

#[test]
fn owner_diagnostics_hand_off_untouched_even_when_they_appear_during_status() {
    let f = Store::new();
    f.save();
    let args = ["up", "--json"];
    let diagnostic = f.record.with_extension("owner-stderr");
    assert!(
        observe(&f, &args, |_| {
            write(&diagnostic, b"retained");
            Some(snapshot(&f, json!({"state":"running","health":"healthy"})))
        })
        .is_none()
    );
    assert!(observe(&f, &args, |_| panic!("retire before answering")).is_none());
    assert_eq!(fs::read(&diagnostic).unwrap(), b"retained");
    fs::remove_file(&diagnostic).unwrap();
    let failed = f.record.parent().unwrap().join("failed-start-example");
    mkdir(&failed);
    assert!(observe(&f, &args, |_| panic!("retire before answering")).is_none());
    assert!(failed.is_dir());
}

#[test]
fn only_successful_repeats_warn_about_explicit_settings_and_timeout_precedence() {
    let doc = json!({"internal":false,"logs":{},"native":{"startTimeoutSeconds":301.0}});
    let machine = Observed::Running(Default::default())
        .report(
            &parse(&["up", "--json"]),
            "demo",
            Instant::now(),
            Path::new("/bin/hack"),
        )
        .unwrap();
    let human = Answer::Text("already running".into());
    let notes = machine.warnings(&doc, false);
    assert_eq!(notes.lines().count(), 3);
    assert!(notes.starts_with("internal is set, not applied by the native engine"));
    assert!(notes.contains("\nlogs is set, not applied by the native engine"));
    assert!(notes.ends_with("supports at most 300 seconds. hack up refuses it."));
    assert_eq!(
        human.warnings(&doc, false),
        notes
            .lines()
            .map(|line| format!("WARN: {line}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let override_notes = machine.warnings(&doc, true);
    assert_eq!(override_notes.lines().count(), 3);
    assert!(override_notes.ends_with("HACK_COMPOSE_STARTUP_TIMEOUT_MS wins for this invocation."));
    for seconds in [
        json!(300),
        json!(300.1),
        json!("301"),
        json!(9007199254740992_u64),
    ] {
        assert!(
            machine
                .warnings(&json!({"native":{"startTimeoutSeconds":seconds}}), false)
                .is_empty()
        );
    }
    assert!(
        refusal::targeted(&parse(&["up", "-d", "web"]))
            .warnings(&doc, false)
            .is_empty()
    );
}

#[test]
fn selection_is_bound_to_the_run_and_precedes_partial_refusal() {
    let f = Store::new();
    f.save();
    let down = || Some(snapshot(&f, json!({"state":"exited","code":0})));
    let partial = Some(Observed::Partial(vec!["web".into()]));
    let explicit = [
        "up",
        "--json",
        "--profile",
        " beta,alpha,beta,, ",
        "--env",
        "t2",
    ];
    let empty = ["up", "--json", "--env", "BASE", "--profile", ""];
    assert_eq!(observe(&f, &["up", "--json"], |_| down()), partial);
    assert_eq!(observe(&f, &explicit, |_| down()), Some(Observed::Mismatch));
    assert_eq!(observe(&f, &empty, |_| down()), Some(Observed::Mismatch));
    let parent = f.dir.join(".internal/native-env-fingerprints");
    mkdir(&parent);
    let path = parent.join("896b549e03e38481d584860b6394de698b0e3d3a5eaa6494e95ee9e31bbf83bf.json");
    let entry = |run: &str, selection: Value| {
        serde_json::to_vec(&json!({
            "version":1, "run":run.repeat(32), "owner":"authored","selection":selection,
            "fingerprint":{"version":1,"salt":"1".repeat(32),"services":{"web":"2".repeat(64)}}
        }))
        .unwrap()
    };
    let selected = json!({"overlay":"t2","profiles":["alpha","beta"]});
    write(&path, &entry("b", selected.clone()));
    assert_eq!(observe(&f, &explicit, |_| down()), Some(Observed::Mismatch));
    fs::write(&path, entry("a", selected)).unwrap();
    assert_eq!(observe(&f, &explicit, |_| down()), partial);
    assert_eq!(observe(&f, &empty, |_| down()), Some(Observed::Mismatch));
    assert!(
        observe(&f, &explicit, |_| {
            fs::write(&path, entry("a", json!({"overlay":null,"profiles":[]}))).unwrap();
            down()
        })
        .is_none()
    );
    assert_eq!(observe(&f, &empty, |_| down()), partial);
    fs::write(&path, entry("a", json!({}))).unwrap();
    assert_eq!(observe(&f, &empty, |_| down()), Some(Observed::Mismatch));
    for invalid in [
        json!({"unexpected":1}),
        json!({"profiles":[null]}),
        json!({"profiles":["x".repeat(257)]}),
        json!({"profiles":vec!["a";65]}),
        json!({"overlay":"Bad Name"}),
        json!({"profiles":vec!["x".repeat(128);33]}),
    ] {
        fs::write(&path, entry("a", invalid)).unwrap();
        assert!(observe(&f, &empty, |_| panic!("unsafe record")).is_none());
    }
}

fn row(service: &str, state: &'static str, health: Option<&str>, exit_code: Option<i32>) -> Row {
    Row {
        service: service.into(),
        address: None,
        container: "private".into(),
        state,
        health: health.map(str::to_owned),
        exit_code,
    }
}

#[test]
fn goals_distinguish_started_healthy_and_completed_and_exclude_nonready_phases() {
    let goals = [
        ("build".to_owned(), Condition::Completed),
        ("db".into(), Condition::Healthy),
        ("web".into(), Condition::Started),
    ]
    .into();
    let mut status = Status::empty("observed", Some("a".repeat(32)));
    status.phase = Some("ready-observed".into());
    assert!(report::classify(&status, &goals, true).is_none());
    status.items = vec![
        row("build", "exited", None, Some(0)),
        row("db", "running", Some("healthy"), None),
        row("web", "running", Some("none"), None),
    ];
    let ready = report::classify(&status, &goals, true).unwrap();
    let cmd = parse(&["up", "--json", "--branch", "feature-x"]);
    let mut timings = Timings::start().unwrap();
    for step in ["cli.autostart", "runtime.request", "runtime.request"] {
        timings.measure(step, || Some(())).unwrap();
    }
    let Some(Answer::Json(mut data)) =
        ready.report(&cmd, "demo", Instant::now(), Path::new("/bin/hack"))
    else {
        panic!("ready")
    };
    data.timings = timings.complete(false);
    let data = serde_json::to_value(data).unwrap();
    assert_eq!(data["action"], "up");
    assert_eq!(data["alreadyRunning"], true);
    assert_eq!(data["composeProject"], "demo--feature-x");
    assert_eq!(data["readiness"], "ready");
    assert_eq!(
        data["services"],
        json!({"started":["db","web"],"completed":["build"],"warming":[],"failed":[],"stopped":[]})
    );
    let records = data["timings"].as_array().unwrap();
    assert_eq!(records.len(), 4);
    let total = &records[3];
    assert!(total["parent"].is_null());
    assert_eq!(total["step"], "command.total");
    let mut spans = std::collections::HashSet::new();
    for record in records {
        assert_eq!(record["trace"], total["trace"]);
        assert_eq!(record["trace"].as_str().unwrap().len(), 32);
        assert_eq!(record["span"].as_str().unwrap().len(), 16);
        assert!(spans.insert(&record["span"]));
        if record["step"] != "command.total" {
            assert_eq!(record["parent"], total["span"]);
        }
        assert!(
            record["start_us"].as_u64().unwrap() + record["dur_us"].as_u64().unwrap()
                <= total["dur_us"].as_u64().unwrap()
        );
    }
    status.items = vec![
        row("build", "running", Some("healthy"), None),
        row("db", "running", Some("none"), None),
        row("web", "running", Some("starting"), None),
    ];
    assert_eq!(
        report::classify(&status, &goals, true),
        Some(Observed::Partial(vec![
            "build".into(),
            "db".into(),
            "web".into()
        ]))
    );
    for phase in ["starting", "stopped", "sleeping", "stop-intent"] {
        status.phase = Some(phase.into());
        assert!(report::classify(&status, &goals, false).is_none());
    }
}

#[test]
fn guidance_scopes_only_the_instance_and_omits_private_selectors() {
    let args = [
        "up",
        "--json",
        "--path",
        "d'ir",
        "--branch",
        "x y",
        "--profile",
        "private",
    ];
    let cmd = parse(&args);
    for (observed, action) in [
        (Observed::Partial(vec!["db".into()]), "restart"),
        (Observed::Mismatch, "down"),
    ] {
        let Some(Answer::Refused {
            code,
            message,
            detail: None,
        }) = observed.report(&cmd, "demo", Instant::now(), Path::new("/bin/hack"))
        else {
            panic!("refused")
        };
        assert_eq!(code, "E_STARTUP_INCOMPLETE");
        assert!(message.contains(&format!(r"hack {action} --path 'd'\''ir' --branch 'x y'")));
        assert!(!message.contains("private"));
    }
}

#[test]
fn terminal_blockers_scope_the_action_and_hide_pasted_assignments() {
    let exe = Path::new("/tmp/hack");
    let display = |cmd: &Invocation, down: Option<&[String]>| {
        let Some(Answer::Blocked {
            code: "E_STARTUP_INCOMPLETE",
            display,
        }) = refusal::selection(cmd, exe, down)
        else {
            panic!("text")
        };
        display
    };
    let allowed = parse(&[
        "up",
        "-d",
        "--path",
        "dir with space",
        "--branch",
        "feat/a",
        "--profile",
        "not-shown",
    ]);
    let text = display(&allowed, Some(&["db".into(), "worker".into()]));
    assert!(
        text.contains("already running with services not at their required state (db, worker)")
    );
    assert!(text.ends_with(" restart '--path=dir with space' --branch=feat/a"));
    assert!(!text.contains("not-shown"));
    for args in [
        ["up", "-d", "--path", " VALUE=private"],
        ["up", "-d", "--branch", "bad name"],
        ["up", "-d", "--project", "My_Project"],
    ] {
        let blocked = display(&parse(&args), None);
        assert_eq!(blocked.lines().count(), 1);
        assert!(!blocked.contains("private") && !blocked.contains("bad name"));
    }
    let named = parse(&["up", "-d", "--project", "dev", "--branch", "qa"]);
    assert!(display(&named, None).ends_with(" down --project=dev --branch=qa"));
    let alias = parse(&["up", "--json", "--project", "My_Project", "--branch", "qa"]);
    let Some(Answer::Refused { message, .. }) =
        Observed::Mismatch.report(&alias, "demo", Instant::now(), exe)
    else {
        panic!("missing refusal")
    };
    assert!(message.contains("hack down --project my-project --branch qa"));
    let Answer::Refused {
        message,
        code: "E_NATIVE_PROJECT_UNSUPPORTED",
        detail: None,
    } = refusal::targeted(&parse(&["up", "--json", "web"]))
    else {
        panic!("targeted")
    };
    assert!(message.starts_with("hack up: chosen services"));
    assert!(!message.contains("web"));
}

const ATTEMPT: &str = "failed-start-0188525d-f22c-7988-b321-5ea1b387602a";
fn legacy_tail() -> String {
    format!(
        "{}.json.{}.{}.owner-stderr",
        "a".repeat(64),
        "0".repeat(64),
        "b".repeat(36)
    )
}

#[test]
fn a_successful_repeat_can_retire_only_the_prior_failed_attempts_in_both_stores() {
    let f = Store::new();
    f.save();
    let authored = f.record.parent().unwrap();
    let other = f.dir.join(".internal/native-runs");
    mkdir(&other);
    write(&other.join(".gitignore"), b"*\n");
    for store in [authored, other.as_path()] {
        mkdir(&store.join(ATTEMPT));
        if store == authored {
            write(&store.join(ATTEMPT).join("owner.stderr"), b"");
        }
        write(&store.join(legacy_tail()), b"old format");
        write(&store.join("other.json"), b"retained");
    }
    let cmd = parse(&["up", "--json"]);
    let up = Up::parse(&cmd).unwrap();
    let mut selected = f.select().unwrap();
    let check = |observation| {
        up.observe(
            &mut f.select().unwrap(),
            &f.dir,
            &mut Timings::start().unwrap(),
            |_| Some(snapshot(&f, observation)),
        )
    };
    let (partial, _) = check(json!({"state":"exited","code":1})).unwrap();
    assert!(matches!(partial, Observed::Partial(_)));
    assert!(authored.join(ATTEMPT).exists() && other.join(legacy_tail()).exists());
    let (ready, plan) = up
        .observe(
            &mut selected,
            &f.dir,
            &mut Timings::start().unwrap(),
            |_| Some(snapshot(&f, json!({"state":"running","health":"healthy"}))),
        )
        .unwrap();
    assert!(matches!(ready, Observed::Running(_)));
    assert!(authored.join(ATTEMPT).exists() && other.join(legacy_tail()).exists());
    plan.retire(|| selected.check().is_some());
    for store in [authored, other.as_path()] {
        assert!(absent(&store.join(ATTEMPT)) && absent(&store.join(legacy_tail())));
        assert_eq!(fs::read(store.join("other.json")).unwrap(), b"retained");
        assert_eq!(fs::read(store.join(".gitignore")).unwrap(), b"*\n");
    }
    selected.check().unwrap();
}

#[test]
fn owner_stderr_is_preserved_on_drift_or_interruption_before_retirement() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    for invalid in [
        "replace",
        "append",
        "hard-link",
        "redirect",
        "sibling",
        "marker",
        "mode",
        "oversize",
        "parent",
        "cancel",
        "new",
    ] {
        let f = Store::new();
        f.save();
        let store = f.record.parent().unwrap();
        let dir = store.join(ATTEMPT);
        mkdir(&dir);
        let tail = dir.join("owner.stderr");
        write(&tail, b"initial");
        let before = Diagnostics::capture(&f.dir).unwrap();
        let alternate = store.join("before");
        match invalid {
            "replace" => {
                fs::rename(&tail, &alternate).unwrap();
                write(&tail, b"replacement");
            }
            "append" => fs::write(&tail, b"new content").unwrap(),
            "hard-link" => fs::hard_link(&tail, &alternate).unwrap(),
            "redirect" => {
                fs::rename(&tail, &alternate).unwrap();
                symlink(&alternate, &tail).unwrap();
            }
            "sibling" => write(&dir.join("unrelated"), b"keep"),
            "marker" => fs::write(store.join(".gitignore"), b"X\n").unwrap(),
            "mode" => fs::set_permissions(&tail, fs::Permissions::from_mode(0o640)).unwrap(),
            "oversize" => fs::write(&tail, vec![0; 65537]).unwrap(),
            "parent" => {
                fs::rename(&dir, &alternate).unwrap();
                mkdir(&dir);
                write(&tail, b"new");
            }
            "new" => write(&store.join(legacy_tail()), b"new"),
            "cancel" => (),
            _ => unreachable!(),
        }
        assert_eq!(before.check().is_some(), invalid == "cancel", "{invalid}");
        if matches!(
            invalid,
            "hard-link" | "redirect" | "sibling" | "marker" | "mode" | "oversize"
        ) {
            assert!(Diagnostics::capture(&f.dir).is_none(), "{invalid}");
        }
        before.retire(|| invalid != "cancel");
        assert!(tail.is_file(), "{invalid}");
        if invalid == "parent" {
            assert!(alternate.join("owner.stderr").is_file())
        }
    }
}

#[test]
fn a_new_failure_during_status_defers_without_touching_either_attempt() {
    let f = Store::new();
    f.save();
    let dir = f.record.parent().unwrap().join(ATTEMPT);
    let other = f.record.parent().unwrap().join(legacy_tail());
    write(&other, b"earlier");
    let result = observe(&f, &["up", "-d"], |_| {
        mkdir(&dir);
        write(&dir.join("owner.stderr"), b"new");
        Some(snapshot(&f, json!({"state":"running","health":"healthy"})))
    });
    assert!(result.is_none());
    assert!(dir.join("owner.stderr").exists() && other.is_file());
}

#[test]
fn the_authored_cap_is_a_launch_refusal_only_without_a_host_override() {
    let doc = json!({"internal":false,"native":{"startTimeoutSeconds":301.0}});
    let json = parse(&["up", "--json"]);
    let human = parse(&["up", "-d"]);
    let error = refusal::start_cap(&json, &doc, false).unwrap();
    assert_eq!(error.error(), Some("E_CONFIG_INVALID"));
    let notes = error.warnings(&doc, false);
    assert_eq!(notes.lines().count(), 2);
    assert!(notes.ends_with("supports at most 300 seconds. hack up refuses it."));
    let Answer::Refused {
        message,
        detail: None,
        ..
    } = error
    else {
        panic!("machine")
    };
    assert_eq!(
        message,
        "native.startTimeoutSeconds is 301 seconds; a native-format project on the native engine supports at most 300 seconds. Lower it, or set HACK_COMPOSE_STARTUP_TIMEOUT_MS for one invocation."
    );
    let error = refusal::start_cap(&human, &doc, false).unwrap();
    assert_eq!(
        error
            .warnings(&doc, false)
            .lines()
            .filter(|s| s.starts_with("WARN: "))
            .count(),
        2
    );
    let Answer::Blocked { display, .. } = error else {
        panic!("human")
    };
    assert_eq!(display, format!("ERROR: E_CONFIG_INVALID: {message}"));
    assert!(refusal::start_cap(&json, &doc, true).is_none());
    for seconds in [
        json!(300),
        json!(500.25),
        json!("301"),
        json!(9007199254740992_u64),
        Value::Null,
    ] {
        assert!(
            refusal::start_cap(
                &json,
                &json!({"native":{"startTimeoutSeconds":seconds}}),
                false
            )
            .is_none()
        );
    }
}
