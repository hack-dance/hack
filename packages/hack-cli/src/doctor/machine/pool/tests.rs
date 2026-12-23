use super::*;

fn live() -> Value {
    json!({"phase":"running","process_alive":true,"pool_idle":true,"graph_runs":0,"guest_memory_mib":4096,"provider_memory":{"physical_footprint_bytes":(3_u64<<29)}})
}

#[test]
fn idle_requires_positive_evidence_and_uses_the_selected_home() {
    let show = |status: &Value| idle(status, "/a b/hack-native", "/runtime root");
    let mut v = live();
    let check = show(&v);
    assert_eq!(check.report["state"], "idle");
    assert!(check.detail.contains("1.5 GiB"));
    assert!(
        check
            .detail
            .ends_with("'/a b/hack-native' --candidate-root '/runtime root' runtime down --json")
    );
    v["pool_idle"] = Value::Null;
    assert_eq!(show(&v).report["state"], "unknown");
    v["pool_idle"] = json!(false);
    v["graph_runs"] = json!(2);
    assert!(show(&v).detail.contains("2 project graphs"));
    v["process_alive"] = json!(false);
    let down = show(&v);
    assert_eq!(down.report["state"], "stopped");
    assert!(down.report["memoryBytes"].is_null());
}

#[test]
fn only_the_second_status_can_skip_the_probe() {
    for (a, b, expected) in [
        (Value::Null, live(), vec![STATUS, STATUS]),
        (live(), Value::Null, vec![STATUS, STATUS, PROBE]),
    ] {
        let mut data = [a, b, json!({"admitted":false})].into_iter();
        let mut calls = Vec::new();
        inspect(&mut Audit::default(), "binary", "home", |args| {
            calls.push(args.join(" "));
            data.next()
        });
        assert_eq!(
            calls,
            expected.iter().map(|v| v.join(" ")).collect::<Vec<_>>()
        );
    }
}

fn admitted() -> Value {
    json!({"admitted":true,"disk_free_bytes":(2_u64<<30)-1,"minimum_disk_free_bytes":(1_u64<<30)+1,"disk_budget_basis":admission::NEW,"free_plus_file_cache_estimate_bytes":7_u64<<30,"minimum_free_memory_bytes":3_u64<<30})
}
fn refused() -> Value {
    json!({"admitted":false,"refusal":{"version":1,"reasons":[{"kind":"disk","basis":admission::NEW,"free_bytes":60700000000_u64,"required_bytes":58_u64<<30,"existing_pool_required_bytes":16_u64<<30}]}})
}

#[test]
fn refusal_does_not_leak_unrecognized_runtime_messages() {
    let mut invalid = refused();
    invalid["refusal"]["reasons"][0]["kind"] = json!("private-diagnostic");
    let report = capacity(false, &invalid);
    assert_eq!(report.report["state"], "refused");
    assert_eq!(report.report["reasons"], json!([]));
    assert!(!report.detail.contains("private-diagnostic"));
    assert!(
        capacity(false, &refused())
            .detail
            .contains("This check does not cover Direct VMs.")
    );
    assert!(
        capacity(false, &admitted())
            .detail
            .contains("1.9 GiB (a first start needs 1.1 GiB)")
    );
    assert_eq!(capacity(true, &refused()).report["state"], "running");
}

#[test]
#[ignore = "requires the TypeScript CLI sources and pinned Bun"]
fn compare_status_capacity_commands_and_reports() {
    use std::process::{Command, Stdio};
    let binary = "/a b/hack-native";
    let home = "/a b/x'y";
    let statuses = [
        Value::Null,
        live(),
        json!({"phase":"stopped","graph_runs":1}),
        json!({"phase":"starting"}),
        json!({"phase":"running","process_alive":true,"pool_idle":false,"graph_runs":1}),
        json!({"phase":"running","process_alive":true,"pool_idle":false,"live_runs":[]}),
    ];
    let probes = [
        Value::Null,
        admitted(),
        refused(),
        json!({"admitted":false}),
        json!({"admitted":true,"disk_budget_basis":admission::STOPPED}),
    ];
    let script = r#"
        import {nativePoolIdleCheck} from './src/lib/doctor-native-pool.ts';
        import {nativeStartCapacityCheck} from './src/lib/doctor-native-capacity.ts';
        const {runtime,statuses,probes}=await Bun.stdin.json();
        process.stdout.write(JSON.stringify([
            ...statuses.map(status=>nativePoolIdleCheck({status,runtime})),
            ...[true,false].flatMap(running=>probes.map(probe=>nativeStartCapacityCheck({running,probe})))
        ]));
    "#;
    let mut bun = Command::new("bun")
        .current_dir(std::env::var_os("HACK_CLI_REFERENCE_ROOT").unwrap())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .args(["--no-env-file", "-e", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    serde_json::to_writer(
        bun.stdin.take().unwrap(),
        &json!({"runtime":{"binary":binary,"home":home},"statuses":statuses,"probes":probes}),
    )
    .unwrap();
    let out = bun.wait_with_output().unwrap();
    assert!(out.status.success());
    let checks: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(checks.len(), statuses.len() + 2 * probes.len());
    for (check, item) in statuses
        .iter()
        .map(|v| idle(v, binary, home))
        .chain(
            [true, false]
                .into_iter()
                .flat_map(|running| probes.iter().map(move |p| capacity(running, p))),
        )
        .zip(checks)
    {
        assert_eq!(check.report, item[check.field]);
        assert_eq!(check.detail, item["message"]);
        assert_eq!(check.level, item["status"]);
    }
}
