use hack_runtime_core::{Candidate, provider};
use std::io::Read;
use std::path::PathBuf;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let mut random = [0_u8; 16];
        std::fs::File::open("/dev/urandom")
            .unwrap()
            .read_exact(&mut random)
            .unwrap();
        let token: String = random.iter().map(|b| format!("{b:02x}")).collect();
        let path = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("hack-lifecycle-{token}"));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn read_only_engine_observation_does_not_initialize_a_runtime() {
    let fixture = Fixture::new();
    let candidate = Candidate::discover(&fixture.0).unwrap();
    assert_eq!(
        provider::engine_info(&candidate).unwrap_err().code,
        "runtime_not_running"
    );
    assert!(!candidate.state_root.exists());
}

#[test]
fn status_down_and_recovery_of_an_uninitialized_candidate_create_no_state() {
    let fixture = Fixture::new();
    let candidate = Candidate::discover(&fixture.0).unwrap();
    for status in [
        provider::status(&candidate).unwrap(),
        provider::down(&candidate, provider::LiveRuns::Refuse).unwrap(),
        provider::recover(&candidate).unwrap(),
    ] {
        assert_eq!(status.phase, "uninitialized");
        assert_eq!(status.process_alive, Some(false));
        assert!(!status.persistent_disks_identified);
    }
    assert!(!candidate.state_root.exists());
}

#[test]
fn an_unverified_engine_archive_never_reaches_extraction_or_creates_state() {
    let fixture = Fixture::new();
    let candidate = Candidate::discover(&fixture.0).unwrap();
    let archive = fixture.0.join("untrusted.tgz");
    std::fs::write(&archive, b"not a trusted tar archive").unwrap();
    assert!(
        matches!(provider::prepare_engine(&candidate,&archive),Err(e) if e.code=="artifact_digest_mismatch")
    );
    assert!(!candidate.state_root.exists());
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn an_unverified_provider_archive_never_reaches_signature_checks_or_extraction() {
    let fixture = Fixture::new();
    let candidate = Candidate::discover(&fixture.0).unwrap();
    let archive = fixture.0.join("untrusted.tgz");
    std::fs::write(&archive, b"not a trusted tar archive").unwrap();
    assert!(
        matches!(provider::prepare(&candidate,&archive),Err(e) if e.code=="artifact_digest_mismatch")
    );
    assert!(!candidate.state_root.exists());
}

#[cfg(unix)]
#[test]
fn status_rejects_an_aliased_provider_directory_without_contacting_it() {
    let fixture = Fixture::new();
    let candidate = Candidate::discover(&fixture.0).unwrap();
    let foreign = fixture.0.join("foreign");
    std::fs::create_dir(&foreign).unwrap();
    std::fs::create_dir_all(candidate.state_root.join("run")).unwrap();
    std::os::unix::fs::symlink(&foreign, candidate.state_root.join("run/smolvm")).unwrap();
    assert_eq!(
        provider::status(&candidate).unwrap_err().code,
        "aliased_state"
    );
    assert_eq!(std::fs::read_dir(foreign).unwrap().count(), 0);
}

#[test]
fn invalid_or_unavailable_bridges_have_no_runtime_effects() {
    let fixture = Fixture::new();
    let candidate = Candidate::discover(&fixture.0).unwrap();
    assert_eq!(
        provider::up_with_bridge(
            &candidate,
            provider::Profile::Development,
            Some(provider::BridgeIntent { slots: 0 })
        )
        .unwrap_err()
        .code,
        "bridge_capacity"
    );
    assert!(!candidate.state_root.exists());
    for slots in [0, 33, u8::MAX] {
        assert_eq!(
            provider::up_with_minimum_bridges(
                &candidate,
                provider::Profile::Development,
                provider::BridgeIntent { slots },
                None,
                None,
                None,
                None,
            )
            .unwrap_err()
            .code,
            "bridge_capacity"
        );
        assert!(!candidate.state_root.exists());
    }
    assert_eq!(
        provider::up_with_minimum_bridges(
            &candidate,
            provider::Profile::Development,
            provider::BridgeIntent::new(32).unwrap(),
            Some(provider::DependencySocketIntent::new(1).unwrap()),
            None,
            None,
            None,
        )
        .unwrap_err()
        .code,
        "dependency_socket"
    );
    assert!(!candidate.state_root.exists());
    #[cfg(not(feature = "native-stream-relay"))]
    {
        assert_eq!(
            provider::up_with_bridge(
                &candidate,
                provider::Profile::Development,
                Some(provider::BridgeIntent::new(1).unwrap())
            )
            .unwrap_err()
            .code,
            "bridge_unavailable"
        );
        assert!(!candidate.state_root.exists());
    }
}

#[test]
fn invalid_dependency_capacity_does_not_initialize_runtime_state() {
    let fixture = Fixture::new();
    let candidate = Candidate::discover(&fixture.0).unwrap();
    for slots in [0, 33, u8::MAX] {
        let error = provider::up_with_sockets(
            &candidate,
            provider::Profile::Development,
            None,
            Some(provider::DependencySocketIntent { slots }),
        )
        .unwrap_err();
        assert_eq!(error.code, "dependency_socket");
        assert!(!candidate.state_root.exists());
    }
    let error = provider::up_with_sockets(
        &candidate,
        provider::Profile::Development,
        Some(provider::BridgeIntent::new(32).unwrap()),
        Some(provider::DependencySocketIntent::new(1).unwrap()),
    )
    .unwrap_err();
    assert_eq!(error.code, "dependency_socket");
    assert!(!candidate.state_root.exists());
}

#[test]
fn invalid_minimum_dependency_requests_refuse_before_runtime_effects() {
    let fixture = Fixture::new();
    let candidate = Candidate::discover(&fixture.0).unwrap();
    for slots in [0, 33, u8::MAX] {
        let failure = provider::up_with_socket_requests(
            &candidate,
            provider::Profile::Development,
            provider::SocketRequests {
                minimum_dependencies: Some(provider::DependencySocketIntent { slots }),
                ..Default::default()
            },
            None,
            None,
            None,
        )
        .unwrap_err();
        assert_eq!(failure.code, "dependency_socket");
        assert!(!candidate.state_root.exists());
    }
    let failure = provider::up_with_socket_requests(
        &candidate,
        provider::Profile::Development,
        provider::SocketRequests {
            minimum_bridges: Some(provider::BridgeIntent { slots: 32 }),
            minimum_dependencies: Some(provider::DependencySocketIntent { slots: 1 }),
            ..Default::default()
        },
        None,
        None,
        None,
    )
    .unwrap_err();
    assert_eq!(failure.code, "dependency_socket");
    assert!(!candidate.state_root.exists());
}

#[test]
fn runtime_up_vmm_backend_selector_cli_contract() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    let fixture = Fixture::new();
    let checkout = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();

    #[cfg(target_os = "macos")]
    let libkrun_name = "libkrun.dylib";
    #[cfg(not(target_os = "macos"))]
    let libkrun_name = "libkrun.so";

    let libkrun = fixture.0.join("lib").join(libkrun_name);
    std::fs::create_dir_all(libkrun.parent().unwrap()).unwrap();
    std::fs::write(&libkrun, b"stub-libkrun").unwrap();

    let vmm_stub = fixture.0.join("hack-vmm");
    std::fs::write(
        &vmm_stub,
        r#"#!/bin/sh
case "$1" in
  version)
    printf '{"name":"hack-vmm","version":"0.1.0","protocol_version":2}\n'
    ;;
  inspect-abi)
    printf '{"library_path":"%s","required_present":2,"required_total":2,"optional_present":0,"optional_total":0,"all_required_present":true,"symbols":[{"name":"krun_create_ctx","required":true,"present":true},{"name":"krun_start_enter","required":true,"present":true}]}\n' "$3"
    ;;
  *)
    exit 64
    ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&vmm_stub, std::fs::Permissions::from_mode(0o755)).unwrap();

    let bin = env!("CARGO_BIN_EXE_hack-runtime-candidate");
    let run = |extra_env: &[(&str, &str)]| {
        let mut cmd = Command::new(bin);
        // Set HACK_NATIVE_HOT_RELOAD to a known sentinel so the default SmolVM
        // branch exits deterministically before touching any runtime state.
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HACK_NATIVE_HOT_RELOAD", "sentinel-stop-before-smolvm-io")
            .args([
                "--candidate-root",
                checkout.to_str().unwrap(),
                "runtime",
                "up",
                "--json",
            ]);
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let output = cmd.output().unwrap();
        assert!(!output.status.success());
        let stderr = String::from_utf8(output.stderr).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap_or_else(|e| {
            panic!("expected JSON error on stderr, got {stderr:?}: {e}");
        });
        parsed["code"].as_str().unwrap().to_owned()
    };

    // 1. Explicit `hack-vmm` is now a live Phase 2 backend (no Stage 1 preflight refusal)
    //    and proceeds past backend selection to the hot-reload setting check.
    let hack_vmm_code = run(&[
        ("HACK_NATIVE_VMM", "hack-vmm"),
        ("HACK_VMM_BINARY", vmm_stub.to_str().unwrap()),
        ("HACK_VMM_LIBKRUN", libkrun.to_str().unwrap()),
    ]);
    assert_eq!(hack_vmm_code, "hot_reload_setting");

    // 2. Invalid backend selector fails closed without silent fallback.
    let invalid_code = run(&[("HACK_NATIVE_VMM", "bogus")]);
    assert_eq!(invalid_code, "invalid_vmm_backend");

    // 3. Unset (defaulting to `hack-vmm`) and explicit legacy `smolvm` both pass
    //    backend selection and reach the hot-reload check right after.
    assert_eq!(run(&[]), "hot_reload_setting");
    assert_eq!(run(&[("HACK_NATIVE_VMM", "smolvm")]), "hot_reload_setting");
}
