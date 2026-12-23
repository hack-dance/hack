use super::*;
use std::os::unix::process::ExitStatusExt;

fn boot(report: Value) -> Output {
    Output {
        status: std::process::ExitStatus::from_raw(2 << 8),
        stdout: Vec::new(),
        stderr: serde_json::to_vec(
            &json!({"code":CODE,"message":"hidden diagnostic","admission":report}),
        )
        .unwrap(),
    }
}

fn disk() -> Value {
    json!({"kind":"disk","basis":NEW,"free_bytes":60700000000_u64,
        "required_bytes":58_u64<<30,"existing_pool_required_bytes":16_u64<<30})
}

#[test]
fn reason_round_trip_keeps_only_public_counts_and_bases() {
    let data = json!({"version":1,"reasons":[disk()]});
    let error = Refused::from_boot(&boot(data.clone())).unwrap();
    let frame = error.encode().unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&frame).unwrap(), data);
    let result = Refused::decode(&frame).unwrap();
    assert_eq!(
        result.message("hack"),
        "Native start refused (admission_rejected): the native VM was not started. Free disk is 56.5 GiB. The first pool start needs 58 GiB free (42 GiB for the VM's disks plus a 16 GiB reserve), and later starts with the VM in place need 16 GiB. Free disk space, then run the command again."
    );
    assert_eq!(
        result.detail(),
        json!({"nativeCode":CODE,"stage":"runtime-start","canceled":false,"outcome":"not-started","admission":{"reasons":[{
            "kind":"disk","basis":NEW,"freeBytes":60700000000_u64,"requiredBytes":58_u64<<30,"existingPoolRequiredBytes":16_u64<<30
        }]}})
    );
}

#[test]
fn unknown_or_inconsistent_diagnostics_do_not_partially_render() {
    let reports = [
        json!({"version":2,"reasons":[disk()]}),
        json!({"version":1,"reasons":[disk(),disk()]}),
        json!({"version":1,"reasons":[disk(),{"kind":"opaque"}]}),
        json!({"version":1,"reasons":[{"kind":"thermal","message":"hidden diagnostic"}]}),
        json!({"version":1,"reasons":[{"kind":"memory_pressure","state":"normal"}]}),
        json!({"version":1,"reasons":[{"kind":"memory","basis":AVAILABLE,"available_bytes":9,"required_bytes":9}]}),
        json!({"version":1,"reasons":[{"kind":"disk","basis":LIVE,"free_bytes":1,"required_bytes":7,"existing_pool_required_bytes":3}]}),
        json!({"version":1,"reasons":[{"kind":"disk","basis":NEW,"free_bytes":0,"required_bytes":7,"existing_pool_required_bytes":7}]}),
        json!({"version":1,"reasons":[{"kind":"disk","basis":NEW,"free_bytes":0,"required_bytes":1_u64<<53}]}),
        json!({"version":1,"reasons":[]}),
    ];
    for data in reports {
        let failure = Refused::from_boot(&boot(data.clone())).unwrap();
        let bytes = failure.encode().unwrap();
        assert_eq!(bytes, b"null");
        let result = Refused::decode(&bytes).unwrap();
        assert!(result.detail().get("admission").is_none());
        assert!(result.message("hack-next").contains("Run hack-next doctor"));
        assert!(Refused::decode(&serde_json::to_vec(&data).unwrap()).is_none());
    }
}

#[test]
fn a_lost_or_ambiguous_reply_does_not_prove_a_refusal() {
    for data in [
        b"".as_slice(),
        br#"{"code":"admission_rejected""#,
        br#"{"code":"other"}"#,
        br#"{"code":"other","code":"admission_rejected"}"#,
        br#"{"code":"admission_rejected"} {}"#,
    ] {
        let mut out = boot(Value::Null);
        out.stderr = data.to_vec();
        assert!(Refused::from_boot(&out).is_none());
    }
    let mut out = boot(Value::Null);
    out.stdout.extend_from_slice(b"extra");
    assert!(Refused::from_boot(&out).is_none());
    out.stdout.clear();
    for code in [0, 1 << 8, libc::SIGTERM] {
        out.status = std::process::ExitStatus::from_raw(code);
        assert!(Refused::from_boot(&out).is_none());
    }
}

#[test]
fn round_observations_down_and_minimums_up() {
    assert_eq!(observed((1 << 30) - 1), "0.9 GiB");
    assert_eq!(required((1 << 30) + 1), "1.1 GiB");
    let data = json!({"version":1,"reasons":[
        {"kind":"memory","basis":AVAILABLE,"available_bytes":0,"required_bytes":1},
        {"kind":"memory_pressure","state":"critical"},
        {"kind":"load"},{"kind":"thermal"},{"kind":"swap"},disk()
    ]});
    let failure = Refused::from_boot(&boot(data)).unwrap();
    let reason = failure.message("hack");
    assert!(
        reason.contains(
            "Free disk space, close applications to free memory and let the machine settle"
        )
    );
    assert_eq!(
        failure.detail()["admission"]["reasons"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
}

#[test]
#[ignore = "requires the TypeScript CLI sources and pinned Bun"]
fn compare_pool_refusals_with_the_typescript_client() {
    use std::process::{Command, Stdio};
    let script = r#"
      import {readNativeAdmissionRefusal,nativeAdmissionRefusalMessage} from './src/backends/native-admission-refusal.ts';
      const admission=readNativeAdmissionRefusal(await Bun.stdin.json());
      if (!admission) process.exit(2);
      process.stdout.write(JSON.stringify({admission,message:nativeAdmissionRefusalMessage(admission)}));
    "#;
    for reasons in [
        json!([disk()]),
        json!([{"kind":"disk","basis":LIVE,"free_bytes":1,"required_bytes":7}]),
        json!([{"kind":"disk","basis":STOPPED,"free_bytes":18,"required_bytes":100}]),
        json!([{"kind":"host"},{"kind":"memory","basis":RAW,"available_bytes":1073741823_u64,"required_bytes":1073741825_u64},{"kind":"memory_pressure","state":"unknown"},{"kind":"disk","basis":FLOOR,"free_bytes":2,"required_bytes":8}]),
        json!([{"kind":"memory_pressure","state":"warning"},{"kind":"thermal"}]),
        json!([{"kind":"memory","basis":AVAILABLE,"available_bytes":1,"required_bytes":2},{"kind":"memory_pressure","state":"critical"},{"kind":"load"},{"kind":"swap"},disk()]),
    ] {
        let report = json!({"version":1,"reasons":reasons});
        let failure = Refused::from_boot(&boot(report.clone())).unwrap();
        let path = std::env::var_os("PATH").unwrap();
        let mut bun = Command::new("bun")
            .current_dir(std::env::var_os("HACK_CLI_REFERENCE_ROOT").unwrap())
            .env_clear()
            .env("PATH", path)
            .args(["--no-env-file", "-e", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        serde_json::to_writer(bun.stdin.take().unwrap(), &report).unwrap();
        let out = bun.wait_with_output().unwrap();
        assert!(out.status.success());
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(failure.message("hack"), result["message"]);
        assert_eq!(failure.detail()["admission"], result["admission"]);
    }
}
