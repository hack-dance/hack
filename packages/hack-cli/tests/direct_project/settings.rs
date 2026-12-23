//! Compare inspection and refusal paths before setup can prompt or create a VM.
use super::*;

#[test]
#[ignore = "requires installed Apple Silicon Rust and TypeScript bundles and a private root"]
fn installed_runtime_settings() {
    assert_eq!((env::consts::OS, env::consts::ARCH), ("macos", "aarch64"));
    let project = Project::create();
    let reference = project.reference().expect("installed TypeScript reference");
    for (key, value, invalid) in [
        ("HACK_NATIVE_VMM", "smolvm", true),
        ("HACK_NATIVE_POST_START_RECLAIM", "0", true),
        ("HACK_NATIVE_POST_START_RECLAIM", "1", false),
    ] {
        for action in [
            "native setup",
            "native recover",
            "exec-sessions",
            "native disk-usage",
            "native prepare-share",
            "native temp-aliases",
        ] {
            let args: Vec<_> = action.split_ascii_whitespace().chain(["--json"]).collect();
            let run = |binary: &std::path::Path, instance: &str| {
                let home = project.root.join(format!("n-{instance}"));
                assert!(!home.exists());
                let mut cmd = project.command_at(binary, &args);
                if action != "native prepare-share" {
                    cmd.current_dir(&project.root);
                }
                let result = cmd
                    .env_remove("HACK_NATIVE_SHARED_SOURCE")
                    .env("HACK_NATIVE_HOME", &home)
                    .env("HACK_RUNTIME_BACKEND", "native")
                    .env("HACK_NO_INTERACTIVE", "1")
                    .env(key, value)
                    .stdin(Stdio::null())
                    .output()
                    .unwrap();
                assert!(!home.exists(), "{action} {key} changed the selected home");
                let data: Value = serde_json::from_slice(&result.stdout)
                    .unwrap_or_else(|_| panic!("{action} {key} {instance} returned no JSON"));
                if invalid {
                    assert_eq!(result.status.code(), Some(1));
                    assert_eq!(data["error"]["code"], "E_CONFIG_INVALID", "{action} {key}");
                    assert!(result.stderr.is_empty());
                }
                (result.status.code(), data, result.stderr.is_empty())
            };
            let ts = run(&reference, "reference");
            let rust = run(&project.hack, "rust");
            assert!(
                rust == ts,
                "{action} {key}={value} changed the inspection result"
            );
        }
    }
}
