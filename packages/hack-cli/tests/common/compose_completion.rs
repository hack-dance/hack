//! Verify the literal Docker operations as well as the reported end state.
use super::*;

const COMPOSE: &str = r#"name: app
services:
  web:
    image: scratch
    profiles: [dev]
    depends_on:
      db:
        condition: service_completed_successfully
  db:
    image: scratch
"#;

const SCRIPT: &str = r#"
echo "$*" >> "$HOME/trace"
case " $* " in
  " info "*) echo fixture-daemon;;
  *" down "*) echo "[]" > "$HOME/rows";;
  *" up --no-start"*) test -f .internal/runtime-state.json;;
  *" up -d "*)
    if test -e "$HOME/slow";then
      touch "$HOME/busy"
      sleep 2
      rm "$HOME/busy"
    fi ;;
  *" ps --all --no-trunc "*) cat "$HOME/rows";;
  *" ps --all --format json "*)
    if test -e "$HOME/busy";then
      if test -e "$HOME/stalled";then sleep 15;fi
      cat "$HOME/building"
    else
      cat "$HOME/rows"
    fi ;;
esac
"#;

fn fixture() -> Fixture {
    let f = change_fixture();
    f.script("docker", SCRIPT);
    fs::write(f.path.join(".hack/docker-compose.yml"), COMPOSE).unwrap();
    let web = row(&f, "a1", "running");
    let mut db = row(&f, "b2", "running");
    db["Service"] = json!("db");
    fs::write(f.path.join("building"), json!([web, db]).to_string()).unwrap();
    db["State"] = json!("exited");
    db["ExitCode"] = json!(0);
    rows(&f, &[web, db]);
    f
}

fn full(f: &Fixture, action: &str) -> Command {
    let mut cmd = f.cmd();
    cmd.env("HACK_COMPOSE_STARTUP_TIMEOUT_MS", "2000")
        .env("HACK_HOME", f.path.join("state"))
        .args([
            "--no-interactive",
            action,
            "--json",
            "--path",
            f.path.to_str().unwrap(),
            "--target",
            "local",
            "--branch",
            "test-copy",
            "--expect-compose-project",
            "app--test-copy",
        ]);
    cmd
}

#[test]
fn profile_union_survives_replacement_and_wait_belongs_to_start_only() {
    let f = fixture();
    let out = full(&f, "up")
        .env("COMPOSE_PROFILES", "dev,old,dev")
        .arg("--wait")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let services = &decode(&out)["data"]["services"];
    assert_eq!(services["completed"], json!(["db"]));
    assert_eq!(services["started"], json!(["web"]));
    let log = trace(&f);
    assert_eq!(log.matches("--wait").count(), 1);
    assert!(log.contains(" up -d --no-build --wait"));
    assert!(!log.contains("--profile"));
    let out = full(&f, "restart")
        .args(["--profile", "dev, extra, dev"])
        .env("COMPOSE_PROFILES", "ignored")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let record: Value = serde_json::from_slice(&bytes(&f)).unwrap();
    assert_eq!(
        record["entries"][0]["composeProfiles"],
        json!(["dev", "old", "extra"])
    );
    assert!(trace(&f).contains("--profile dev --profile extra up --no-start --force-recreate"));
    let out = full(&f, "down")
        .args(["--profile", "last"])
        .env("COMPOSE_PROFILES", "dev,new")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(
        trace(&f).contains(
            "--profile dev --profile old --profile extra --profile last --profile new down"
        )
    );
}

#[test]
fn exited_zero_only_counts_for_selected_dependencies_and_declared_one_shots() {
    let f = fixture();
    let off = full(&f, "up")
        .env("COMPOSE_PROFILES", "dev")
        .args(["--profile", "other"])
        .output()
        .unwrap();
    assert_eq!(
        decode(&off)["error"]["code"],
        "E_STARTUP_INCOMPLETE",
        "{off:?}"
    );
    let direct = full(&f, "restart").arg("db").output().unwrap();
    assert_eq!(
        decode(&direct)["data"]["services"]["completed"],
        json!(["db"]),
        "{direct:?}"
    );
    let labels = COMPOSE.replace("    profiles: [dev]", "    profiles: [other]")
        + "    labels:\n      hack.service.one-shot: true\n";
    fs::write(f.path.join(".hack/docker-compose.yml"), labels).unwrap();
    let web = row(&f, "a1", "running");
    let mut db = row(&f, "b2", "running");
    db["Service"] = json!("db");
    let mut other = db.clone();
    other["ID"] = json!("b3");
    other["State"] = json!("exited");
    other["ExitCode"] = json!("0");
    rows(&f, &[web.clone(), db.clone(), other.clone()]);
    let out = full(&f, "up").output().unwrap();
    let data = &decode(&out)["data"]["services"];
    assert_eq!(data["completed"], json!(["db"]), "{out:?}");
    assert_eq!(data["started"], json!(["db", "web"]));
    for status in [json!(2), Value::Null] {
        other["ExitCode"] = status;
        rows(&f, &[web.clone(), db.clone(), other.clone()]);
        let out = full(&f, "up").output().unwrap();
        assert_eq!(
            decode(&out)["error"]["detail"]["failed"],
            json!(["db"]),
            "{out:?}"
        );
    }
}

#[test]
fn active_one_shot_extends_idle_but_never_the_ceiling_or_a_stalled_inspection() {
    for (scenario, ceiling, exit) in [
        ("progress", "5000", 0),
        ("ceiling", "1600", 124),
        ("stalled", "5000", 124),
    ] {
        let f = fixture();
        fs::write(f.path.join("slow"), "").unwrap();
        if scenario == "stalled" {
            fs::write(f.path.join("stalled"), "").unwrap();
        }
        let before = std::time::Instant::now();
        let out = full(&f, "up")
            .args(["--profile", "dev"])
            .env("HACK_COMPOSE_STARTUP_TIMEOUT_MS", "1200")
            .env("HACK_COMPOSE_STARTUP_CEILING_MS", ceiling)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(exit), "{scenario}: {out:?}");
        assert!(before.elapsed() < Duration::from_secs(9));
        let log = trace(&f);
        assert_eq!(log.matches(" up -d ").count(), 1);
        assert!(log.contains(" ps --all --format json"));
        if exit != 0 {
            let error = &decode(&out)["error"];
            assert_eq!(error["code"], "E_STARTUP_TIMEOUT");
            if scenario == "ceiling" {
                assert_eq!(error["detail"]["inProgress"], json!(["db"]));
                assert_eq!(error["detail"]["budgetMs"], 1600);
            } else {
                assert_eq!(error["detail"]["budgetMs"], 1200);
            }
        }
    }
}

#[test]
fn wait_refusals_do_not_touch_launch_or_docker() {
    for action in ["up", "restart"] {
        let f = fixture();
        let prior = bytes(&f);
        let mut command = if action == "restart" {
            full(&f, action)
        } else {
            let mut c = f.cmd();
            c.env("HACK_HOME", f.path.join("state")).args([
                "up",
                "--branch",
                "test-copy",
                "--target",
                "local",
                "--expect-compose-project",
                "app--test-copy",
            ]);
            c
        };
        let out = command.arg("--wait").output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        if action == "restart" {
            assert_eq!(decode(&out)["error"]["code"], "E_USAGE");
        } else {
            assert!(String::from_utf8_lossy(&out.stderr).contains("--wait needs -d"));
        }
        assert_eq!(prior, bytes(&f));
        assert!(trace(&f).is_empty());
        assert!(f.path.join("state/activity.jsonl").exists());
    }
}

#[test]
fn timeout_repairs_only_whole_restart_and_rechecks_before_repair() {
    for mode in ["whole", "service", "changed"] {
        let f = fixture();
        let trigger = if mode == "changed" {
            "echo replacement > \"$HOME/.hack/docker-compose.yml\""
        } else {
            ":"
        };
        f.script(
            "docker",
            &SCRIPT.replace(
                "if test -e \"$HOME/slow\";then",
                &format!(
                    r#"
    if ! test -e "$HOME/tried";then
      touch "$HOME/tried"
      {trigger}
      exit 124
    fi
    if test -e "$HOME/slow";then"#
                ),
            ),
        );
        let mut command = full(&f, "restart");
        if mode == "service" {
            command.arg("web");
        }
        let out = command.output().unwrap();
        assert!(!out.status.success(), "{out:?}");
        if mode != "changed" {
            assert_eq!(out.status.code(), Some(124), "{out:?}");
        }
        let log = trace(&f);
        assert_eq!(
            log.matches(" up --no-start --force-recreate").count(),
            1,
            "{out:?}"
        );
        let count = if mode == "whole" { 2 } else { 1 };
        assert_eq!(log.matches(" up --no-start").count(), count);
        assert_eq!(log.matches(" up -d ").count(), count);
    }
}

#[test]
fn a_live_one_shot_waits_for_approval_before_project_hooks_or_replacement() {
    for (action, reply, extra) in [
        ("restart", b"\r".as_slice(), false),
        ("restart", b"\x03", false),
        ("restart", b"n", true),
        ("down", b"n", false),
        ("restart", b"y", true),
    ] {
        let f = fixture();
        fs::copy(f.path.join("building"), f.path.join("rows")).unwrap();
        fs::write(f.path.join(".hack/hack.config.json"),r#"{"name":"dashboard","dev_host":"app.hack","lifecycle":{"down":{"before":["echo ran > mark"]}}}"#).unwrap();
        let saved = bytes(&f);
        let mut cmd = f.cmd();
        cmd.env("HACK_HOME", f.path.join("state"))
            .args([action, "--branch", "test-copy"]);
        if extra {
            cmd.arg("db");
        }
        let mut term = pty::Pty::spawn(&mut cmd);
        term.until(|p| p.sent("The one-shot service db is still running"));
        assert!(!f.path.join("mark").exists());
        term.send(reply);
        if reply == b"y" {
            term.expect_exit(0);
            assert_eq!(trace(&f).matches(" up ").count(), 2);
            assert!(term.sent("interrupted the one-shot service db"));
        } else {
            term.expect_exit(1);
            assert!(term.sent("db keeps running"));
            assert!(!trace(&f).contains(" up ") && !trace(&f).contains(" down "));
            assert_eq!(saved, bytes(&f));
        }
        assert!(!f.path.join("mark").exists());
    }
}

#[test]
fn shutdown_checks_for_new_one_shot_work_after_the_hook() {
    let f = fixture();
    fs::write(f.path.join(".hack/hack.config.json"),r#"{"name":"dashboard","dev_host":"app.hack","lifecycle":{"down":{"before":["cp building rows"]}}}"#).unwrap();
    let mut cmd = f.cmd();
    cmd.env("HACK_HOME", f.path.join("state"))
        .args(["down", "--branch", "test-copy"]);
    let mut term = pty::Pty::spawn(&mut cmd);
    term.until(|p| p.sent("The one-shot service db is still running"));
    term.send(b"n");
    term.expect_exit(1);
    assert_eq!(
        fs::read(f.path.join("building")).unwrap(),
        fs::read(f.path.join("rows")).unwrap()
    );
    assert!(!trace(&f).contains(" down "));
}
