//! Exercise real usage parsing, selection and the terminal loop with no companion.
mod common;
#[path = "common/pty.rs"]
mod pty;
#[path = "common/usage.rs"]
mod usage;
use common::Fixture;
use serde_json::{Value, json};
use std::{fs, process::Command};

fn setup() -> (Fixture, Command) {
    let f = Fixture::new();
    let mut cmd = f.cmd();
    cmd.env("HACK_HOME", f.path.join("state")).arg("usage");
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "name: orchard\nservices:\n  web: {image: example}\n",
    )
    .unwrap();
    usage::install(&f);
    (f, cmd)
}

#[test]
fn replicas_are_counted_per_service_and_per_branch() {
    let (_f, mut cmd) = setup();
    let output = cmd.args(["--by-service", "--json"]).output().unwrap();
    assert!(output.status.success());
    let data: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        data,
        json!({"ok":true,"data":{"schema":"hack.usage.by-service.v1","project":"orchard","backend":"compose",
 "services":[{"composeProject":"orchard","service":"web","containers":2,"cpuPercent":25,"memUsedBytes":2097152,"memLimitBytes":33554432},
 {"composeProject":"orchard--qa","service":"web","containers":1,"cpuPercent":12.5,"memUsedBytes":1048576,"memLimitBytes":16777216}]}})
    );
}

#[test]
fn a_restart_during_sampling_invalidates_the_start_time() {
    let (f, mut cmd) = setup();
    f.script("docker",r#"
 case "$1" in
 ps) echo '{"ID":"112233445566","Names":"app","State":"running"}';;
 inspect) if [ "$2" = --type ];then
     printf '{"id":"112233445566","startedAt":"%s"}\n' "$(cat "$HOME/second")"
   else
     echo '{"Id":"112233445566","Config":{"Labels":{"com.docker.compose.project":"orchard","com.docker.compose.service":"web"}},"Memory":4194304,"State":{"Status":"running","StartedAt":"2026-11-21T01:02:03Z"}}'
   fi;;
 stats) echo '{"ID":"112233445566","NetIO":"1.20MB / 512B","MemUsage":"512KiB / 4MiB","MemPerc":"12.3%"}';;
 esac
 "#);
    cmd.args(["--no-host", "--json", "--details"]);
    for (start, expected) in [
        ("2026-11-21T01:02:03Z", json!("2026-11-21T01:02:03Z")),
        ("2026-11-21T01:02:04Z", Value::Null),
    ] {
        fs::write(f.path.join("second"), start).unwrap();
        let out = cmd.output().unwrap();
        assert!(out.status.success());
        let data: Value = serde_json::from_slice(&out.stdout).unwrap();
        let detail = &data["containers"][0];
        assert_eq!(detail["startedAt"], expected);
        assert_eq!(detail["configuredMemoryLimitBytes"], 4194304);
        assert_eq!(detail["ioCounterErrorBytes"]["netInput"], 5000);
        assert_eq!(detail["ioCounterErrorBytes"]["netOutput"], 0);
        assert_eq!(detail["memPercent"], 12.3);
        assert_eq!(data["total"]["memPercent"], 12.5);
        assert!(data["total"]["cpuPercent"].is_null());
    }
}

#[test]
fn watch_uses_global_history_and_restores_the_terminal() {
    let (f, mut cmd) = setup();
    fs::create_dir(f.path.join("state")).unwrap();
    fs::write(
        f.path.join("state/hack.config.json"),
        br#"{"controlPlane":{"usage":{"watchIntervalMs":42,"historySize":2}}}"#,
    )
    .unwrap();
    let mut p = pty::Pty::spawn(cmd.args(["--watch", "--project", "orchard", "--no-host"]));
    p.until(|p| {
        String::from_utf8_lossy(&p.bytes)
            .matches("Trends (most recent right)")
            .count()
            >= 3
    });
    assert!(p.sent("interval 250ms"));
    assert!(p.sent("CPU: -- 37.5%"));
    assert!(!p.sent("CPU: --- "));
    p.send(b"\x03");
    p.expect_exit(0);
}
