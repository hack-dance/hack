use hack_runtime_core::Candidate;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);

#[test]
fn json_image_fetch_still_refuses_unpinned_input_before_network_or_output() {
    let fixture = Fixture::new();
    let archive = fixture.0.join("must-not-exist.tar");
    let output = invoke(
        &fixture,
        &[
            "runtime",
            "fetch-image",
            "--reference",
            "example/image:latest",
            "--archive",
            archive.to_str().unwrap(),
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(2));
    let failure: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(failure["code"], "registry_image");
    assert!(!archive.exists());
}

#[test]
fn image_admission_normalizes_shorthand_without_candidate_state_or_network() {
    let fixture = Fixture::new();
    let admit = |reference: &str| {
        invoke(
            &fixture,
            &["runtime", "admit-image", "--reference", reference, "--json"],
        )
    };
    let output = admit("alpine:3.21");
    assert_eq!(output.status.code(), Some(0));
    let admitted: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(admitted["reference"], "docker.io/library/alpine:3.21");
    assert_eq!(admitted["kind"], "docker_hub");
    let output = admit("ghcr.io/private-canary/app:1");
    assert_eq!(output.status.code(), Some(0));
    let admitted: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(admitted["kind"], "registry");
    for reference in ["Private-Canary", "localhost:5000/private-canary:1"] {
        let output = admit(reference);
        assert_eq!(output.status.code(), Some(2));
        let failure: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(failure["code"], "registry_image");
        assert!(!String::from_utf8_lossy(&output.stderr).contains("anary"));
    }
    // A local registry is admitted only by an explicit opt-in flag; malformed policy
    // flags refuse with their own code.
    let with_policy = |flags: &[&str]| {
        let mut args = vec![
            "runtime",
            "admit-image",
            "--reference",
            "localhost:5000/private-canary:1",
            "--json",
        ];
        args.extend_from_slice(flags);
        invoke(&fixture, &args)
    };
    let output = with_policy(&["--allow-local-registry", "http://localhost:5000"]);
    assert_eq!(output.status.code(), Some(0));
    let admitted: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(admitted["kind"], "registry");
    let output = with_policy(&["--image-budget-mib", "huge"]);
    assert_eq!(output.status.code(), Some(2));
    let failure: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(failure["code"], "image_policy");
    // Admission never creates candidate or home state.
    for directory in [fixture.0.clone(), fixture.directory("fake-home")] {
        let mut names: Vec<_> = std::fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        let expected: &[&str] = if directory == fixture.0 {
            &["empty-path", "fake-home"]
        } else {
            &[]
        };
        assert_eq!(names, expected);
    }
}

#[test]
fn image_admission_batch_normalizes_and_enforces_bounds() {
    use std::io::Write;
    use std::process::Stdio;

    let fixture = Fixture::new();
    let invoke_batch = |stdin_bytes: &[u8], flags: &[&str]| -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_hack-runtime-candidate"))
            .arg("--candidate-root")
            .arg(checkout())
            .args(["runtime", "admit-images", "--json"])
            .args(flags)
            .current_dir(&fixture.0)
            .env_clear()
            .env("HOME", fixture.directory("fake-home"))
            .env("DOCKER_HOST", "unix:///must-not-be-contacted/docker.sock")
            .env("HACK_HOME", "/must-not-be-used")
            .env("HACK_DAEMON_URL", "http://127.0.0.1:1")
            .env("PATH", fixture.directory("empty-path"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(stdin_bytes).unwrap();
        child.wait_with_output().unwrap()
    };

    let output = invoke_batch(br#"["alpine:3.21","ghcr.io/private-canary/app:1"]"#, &[]);
    assert_eq!(output.status.code(), Some(0));
    let admitted: Value = serde_json::from_slice(&output.stdout).unwrap();
    let items = admitted.as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["reference"], "docker.io/library/alpine:3.21");
    assert_eq!(items[0]["kind"], "docker_hub");
    assert_eq!(items[1]["kind"], "registry");

    let refused = invoke_batch(br#"["alpine:3.21","localhost:5000/private-canary:1"]"#, &[]);
    assert_eq!(refused.status.code(), Some(2));
    let failure: Value = serde_json::from_slice(&refused.stderr).unwrap();
    assert_eq!(failure["code"], "registry_image");
    assert!(!String::from_utf8_lossy(&refused.stderr).contains("anary"));

    let allowed = invoke_batch(
        br#"["localhost:5000/private-canary:1"]"#,
        &["--allow-local-registry", "http://localhost:5000"],
    );
    assert_eq!(allowed.status.code(), Some(0));
    let items: Value = serde_json::from_slice(&allowed.stdout).unwrap();
    assert_eq!(items[0]["kind"], "registry");

    let too_many: Vec<String> = (0..65).map(|i| format!("alpine:{i}")).collect();
    let over = invoke_batch(&serde_json::to_vec(&too_many).unwrap(), &[]);
    assert_eq!(over.status.code(), Some(2));
    let failure: Value = serde_json::from_slice(&over.stderr).unwrap();
    assert_eq!(failure["code"], "invalid_arguments");
}

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "hack-core-test-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }

    fn directory(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::create_dir_all(&path).unwrap();
        path
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

fn checkout() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn invoke(fixture: &Fixture, arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hack-runtime-candidate"))
        .arg("--candidate-root")
        .arg(checkout())
        .args(arguments)
        .current_dir(&fixture.0)
        .env_clear()
        .env("HOME", fixture.directory("fake-home"))
        .env("DOCKER_HOST", "unix:///must-not-be-contacted/docker.sock")
        .env("HACK_HOME", "/must-not-be-used")
        .env("HACK_DAEMON_URL", "http://127.0.0.1:1")
        .env("PATH", fixture.directory("empty-path"))
        .output()
        .unwrap()
}

#[cfg(target_os = "macos")]
#[test]
fn runtime_inspect_host_listener_reports_exact_live_identity() {
    use std::net::{TcpListener, TcpStream};
    use std::os::fd::AsRawFd;

    let fixture = Fixture::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let enabled: libc::c_int = 1;
    // SAFETY: the live listener owns fd; enabled points to a valid integer.
    assert_eq!(
        unsafe {
            libc::setsockopt(
                listener.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_REUSEPORT,
                (&enabled as *const libc::c_int).cast(),
                std::mem::size_of_val(&enabled) as libc::socklen_t,
            )
        },
        0
    );
    let pid = std::process::id().to_string();
    let port = listener.local_addr().unwrap().port().to_string();
    let executable = std::env::current_exe().unwrap().canonicalize().unwrap();
    let executable = executable.to_str().unwrap();
    let args = [
        "runtime",
        "inspect-host-listener",
        "--pid",
        &pid,
        "--port",
        &port,
        "--executable",
        executable,
        "--json",
    ];
    let first = invoke(&fixture, &args);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let observed: Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(observed["pid"], std::process::id());
    assert_eq!(observed["port"], listener.local_addr().unwrap().port());
    assert_eq!(observed["executable"], executable);
    assert_eq!(observed["uid"], unsafe { libc::geteuid() });
    assert!(observed["start_micros"].as_u64().unwrap() > 0);
    let fingerprint = observed["fingerprint"].as_str().unwrap();
    assert_eq!(fingerprint.len(), 64);
    assert!(
        fingerprint
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    );
    let second = invoke(&fixture, &args);
    assert!(second.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&second.stdout).unwrap(),
        observed
    );
    let no_peer = invoke(
        &fixture,
        &[
            "runtime",
            "inspect-host-listener",
            "--pid",
            &pid,
            "--port",
            &port,
            "--executable",
            executable,
            "--peer-port",
            "1",
            "--json",
        ],
    );
    assert_eq!(no_peer.status.code(), Some(2));
    let client = TcpStream::connect(("127.0.0.1", listener.local_addr().unwrap().port())).unwrap();
    let (_server, _) = listener.accept().unwrap();
    let peer_port = client.local_addr().unwrap().port().to_string();
    let peer = invoke(
        &fixture,
        &[
            "runtime",
            "inspect-host-listener",
            "--pid",
            &pid,
            "--port",
            &port,
            "--executable",
            executable,
            "--peer-port",
            &peer_port,
            "--json",
        ],
    );
    assert!(
        peer.status.success(),
        "{}",
        String::from_utf8_lossy(&peer.stderr)
    );
    let accepted: Value = serde_json::from_slice(&peer.stdout).unwrap();
    assert_eq!(accepted["accepted"], true);
    assert_eq!(accepted["fingerprint"], observed["fingerprint"]);
    assert_eq!(
        accepted.as_object().unwrap().len(),
        observed.as_object().unwrap().len() + 1
    );
    drop(listener);
    let absent = invoke(&fixture, &args);
    assert!(!absent.status.success());
}

#[test]
fn runtime_inspect_host_listener_rejects_malformed_pid_and_port() {
    let fixture = Fixture::new();
    for (pid, port, peer_port) in [
        ("not-a-pid", "443", None),
        ("2", "65536", None),
        ("2", "443", Some("65536")),
    ] {
        let mut args = vec![
            "runtime",
            "inspect-host-listener",
            "--pid",
            pid,
            "--port",
            port,
            "--executable",
            "/bin/sh",
        ];
        if let Some(peer_port) = peer_port {
            args.extend(["--peer-port", peer_port]);
        }
        args.push("--json");
        let output = invoke(&fixture, &args);
        assert_eq!(output.status.code(), Some(2));
        let failure: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(failure["code"], "invalid_arguments");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn graph_serve_rejects_changed_plan_before_dependency_or_runtime_access() {
    use hack_runtime_core::project::{self, PlanOptions};

    let fixture = Fixture::new();
    let candidate = Candidate::discover(&checkout()).unwrap();
    let project = fixture.directory("application");
    std::fs::write(
        project.join("compose.yaml"),
        format!(
            "services:\n  web:\n    image: example.invalid/app@sha256:{}\n    network_mode: none\n    read_only: true\n    command: [sleep, '30']\n",
            "a".repeat(64)
        ),
    )
    .unwrap();
    let options = || PlanOptions {
        branch: None,
        project: &project,
        compose_file: Path::new("compose.yaml"),
        profiles: &[],
    };
    let reviewed = project::plan(&candidate, options()).unwrap();
    project::inputs::compile(
        &candidate,
        options(),
        &reviewed.plan_id,
        &std::collections::BTreeMap::new(),
    )
    .unwrap();
    std::fs::write(project.join("new-input.txt"), "changed after review\n").unwrap();
    let missing_dependencies = fixture.0.join("absent-dependencies.json");
    let output = Command::new(env!("CARGO_BIN_EXE_hack-runtime-candidate"))
        .arg("--candidate-root")
        .arg(&candidate.checkout)
        .args(["graph", "serve", "--project"])
        .arg(&project)
        .args([
            "--file",
            "compose.yaml",
            "--expect-plan",
            &reviewed.plan_id,
            "--run-id",
            "0123456789abcdef0123456789abcdef",
            "--ready",
            "web=started",
            "--dependencies",
        ])
        .arg(&missing_dependencies)
        .args(["--expect-dependencies", &"0".repeat(64), "--json"])
        .current_dir(&fixture.0)
        .env_clear()
        .env("HOME", fixture.directory("fake-home"))
        .env("PATH", fixture.directory("empty-path"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["code"], "execution_plan_changed");
    assert!(output.stdout.is_empty());
    assert_eq!(std::fs::read_dir(&project).unwrap().count(), 2);
    assert!(!missing_dependencies.exists());
    assert_eq!(
        std::fs::read_dir(fixture.0.join("fake-home"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn plan_is_read_only_and_does_not_consume_credentials_or_global_runtime() {
    let fixture = Fixture::new();
    let project = fixture.directory("real project Ω");
    let source = project.join(".env");
    std::fs::write(&source, "SYNTHETIC_SECRET=must-not-appear-in-plan\n").unwrap();
    let output = invoke(
        &fixture,
        &["plan", "--project", project.to_str().unwrap(), "--json"],
    );
    assert!(output.status.success(), "{:?}", output);
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(!text.contains("must-not-appear-in-plan"));
    let plan: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(plan["runtime_execution_supported"], false);
    assert_eq!(plan["project_configuration_loaded"], false);
    assert_eq!(plan["effects"], serde_json::json!([]));
    assert_eq!(plan["source"], project.to_str().unwrap());
    assert_eq!(std::fs::read_dir(&project).unwrap().count(), 1);
    assert_eq!(
        std::fs::read_dir(fixture.0.join("fake-home"))
            .unwrap()
            .count(),
        0
    );
    assert_eq!(
        std::fs::read_to_string(source).unwrap(),
        "SYNTHETIC_SECRET=must-not-appear-in-plan\n"
    );
    for path in plan["planned_paths"].as_object().unwrap().values() {
        assert!(Path::new(path.as_str().unwrap()).starts_with(checkout().join(".hack-local")));
    }
}

#[test]
fn separate_checkouts_and_projects_have_separate_planned_state() {
    let fixture = Fixture::new();
    let left = Candidate::discover(&fixture.directory("candidate-a")).unwrap();
    let right = Candidate::discover(&fixture.directory("candidate-b")).unwrap();
    let project_a = fixture.directory("project-a");
    let project_b = fixture.directory("project-b");
    let first = left.plan(&project_a).unwrap();
    assert_eq!(first.namespace, left.plan(&project_a).unwrap().namespace);
    assert_ne!(first.namespace, left.plan(&project_b).unwrap().namespace);
    assert_ne!(
        first.planned_paths.workspace_state,
        right
            .plan(&project_a)
            .unwrap()
            .planned_paths
            .workspace_state
    );
    assert!(!left.state_root.exists());
    assert!(!right.state_root.exists());
}

#[test]
fn missing_and_overlapping_projects_are_rejected() {
    let fixture = Fixture::new();
    let candidate = Candidate::discover(&fixture.directory("candidate")).unwrap();
    assert_eq!(
        candidate.plan(&fixture.0.join("absent")).unwrap_err().code,
        "invalid_directory"
    );
    assert_eq!(
        candidate.plan(&candidate.checkout).unwrap_err().code,
        "overlapping_workspace"
    );
    assert_eq!(
        candidate.plan(&fixture.0).unwrap_err().code,
        "overlapping_workspace"
    );
    let inner = candidate.state_root.join("source");
    std::fs::create_dir_all(&inner).unwrap();
    assert_eq!(
        candidate.plan(&inner).unwrap_err().code,
        "overlapping_workspace"
    );
}

#[test]
fn mutation_commands_fail_instead_of_falling_back_to_v4() {
    let fixture = Fixture::new();
    for command in ["up", "down", "exec", "sync", "init", "install"] {
        let output = invoke(&fixture, &[command]);
        assert_eq!(output.status.code(), Some(2));
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["code"], "unsupported_command");
    }
}

#[test]
fn copied_binary_cannot_select_a_different_checkout_root() {
    let fixture = Fixture::new();
    let output = Command::new(env!("CARGO_BIN_EXE_hack-runtime-candidate"))
        .args([
            "--candidate-root",
            fixture.0.to_str().unwrap(),
            "info",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["code"], "checkout_mismatch");
}

#[cfg(unix)]
#[test]
fn aliased_candidate_state_is_rejected_without_following_it() {
    let fixture = Fixture::new();
    let root = fixture.directory("candidate");
    let foreign = fixture.directory("foreign-state");
    std::os::unix::fs::symlink(&foreign, root.join(".hack-local")).unwrap();
    assert_eq!(
        Candidate::discover(&root).unwrap_err().code,
        "aliased_state"
    );
    std::fs::remove_file(root.join(".hack-local")).unwrap();
    let candidate = Candidate::discover(&root).unwrap();
    std::fs::create_dir_all(candidate.state_root.join("run")).unwrap();
    std::os::unix::fs::symlink(&foreign, candidate.state_root.join("run/workspaces")).unwrap();
    assert_eq!(
        candidate
            .plan(&fixture.directory("source"))
            .unwrap_err()
            .code,
        "aliased_state"
    );
    assert_eq!(std::fs::read_dir(foreign).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn invalid_utf8_input_has_a_typed_error_instead_of_panicking() {
    use std::os::unix::ffi::OsStringExt;
    let output = Command::new(env!("CARGO_BIN_EXE_hack-runtime-candidate"))
        .arg("--candidate-root")
        .arg(checkout())
        .args(["plan", "--project"])
        .arg(std::ffi::OsString::from_vec(vec![0xff]))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["code"], "unsupported_path");
}

#[cfg(unix)]
#[test]
fn unbuilt_launcher_never_invokes_hack_on_path() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    let fake_checkout = fixture.directory("unbuilt-checkout");
    let launcher = fake_checkout.join("hack-local");
    std::fs::copy(checkout().join("hack-local"), &launcher).unwrap();
    let fake_bin = fixture.directory("bin");
    let fake_hack = fake_bin.join("hack");
    std::fs::write(
        &fake_hack,
        "#!/bin/sh\ntouch \"$HOME/global-hack-called\"\n",
    )
    .unwrap();
    std::fs::set_permissions(fake_hack, std::fs::Permissions::from_mode(0o755)).unwrap();
    let output = Command::new("/bin/sh")
        .arg(&launcher)
        .arg("up")
        .current_dir(&fixture.0)
        .env("HOME", &fixture.0)
        .env("PATH", format!("{}:/usr/bin:/bin", fake_bin.display()))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(69));
    assert!(!fixture.0.join("global-hack-called").exists());
}

#[test]
fn graph_cli_rejects_duplicate_and_cross_action_flags_before_runtime_access() {
    for args in [
        vec![
            "graph",
            "dependency-plan",
            "--dependencies",
            "/absent",
            "--run-id",
            "a",
        ],
        vec![
            "graph",
            "dependency-plan",
            "--dependencies",
            "/absent",
            "--dependencies",
            "/other",
        ],
        vec![
            "graph",
            "owner-status",
            "--run-id",
            "a",
            "--dependencies",
            "/absent",
        ],
        vec!["graph", "run", "--dependencies", "/absent"],
        vec!["graph", "serve", "--remove-data"],
        vec![
            "graph",
            "serve",
            "--expect-dependencies",
            "a",
            "--expect-dependencies",
            "b",
        ],
        vec!["graph", "inspect", "--run-id", "a", "--remove-data"],
        vec!["graph", "cleanup", "--run-id", "a", "--run-id", "b"],
        // Stopped-only removal is a cleanup refinement and requires --remove-data.
        vec!["graph", "cleanup", "--run-id", "a", "--retained-only"],
        vec![
            "graph",
            "cleanup",
            "--run-id",
            "a",
            "--remove-data",
            "--retained-only",
            "--retained-only",
        ],
        vec!["graph", "inspect", "--run-id", "a", "--retained-only"],
        vec![
            "graph",
            "run",
            "--ready",
            "web=healthy",
            "--ready",
            "web=started",
        ],
        vec!["graph", "restart", "--ready", "web=unknown"],
        vec![
            "graph",
            "reserve-bridge",
            "--run-id",
            "a",
            "--service",
            "web",
            "--slot",
            "0",
        ],
        vec![
            "graph",
            "reserve-bridge",
            "--run-id",
            "a",
            "--service",
            "web",
            "--slot",
            "256",
            "--expect-generation",
            "x",
        ],
        vec![
            "graph",
            "release-bridge",
            "--run-id",
            "a",
            "--service",
            "web",
        ],
        vec!["graph", "bridges", "--run-id", "a", "--slot", "0"],
        vec!["graph", "start-bridge", "--run-id", "a", "--slot", "0"],
        vec![
            "graph",
            "start-bridge",
            "--run-id",
            "a",
            "--slot",
            "256",
            "--expect-reservation",
            "x",
        ],
        vec!["graph", "start-bridge", "--run-id", "a", "--service", "web"],
        vec!["graph", "publish-bridge", "--run-id", "a", "--slot", "0"],
        vec![
            "graph",
            "publish-bridge",
            "--run-id",
            "a",
            "--slot",
            "0",
            "--expect-reservation",
            "x",
            "--port",
            "65536",
        ],
        vec![
            "graph",
            "publish-bridge",
            "--run-id",
            "a",
            "--slot",
            "0",
            "--expect-reservation",
            "x",
            "--port",
            "3000",
            "--json",
        ],
        vec![
            "graph",
            "publish-bridge",
            "--run-id",
            "a",
            "--slot",
            "0",
            "--expect-reservation",
            "x",
            "--unix",
            "--port",
            "3000",
        ],
        vec![
            "graph",
            "publish-bridge",
            "--run-id",
            "a",
            "--unix",
            "--unix",
        ],
        vec![
            "graph",
            "publish-bridge",
            "--run-id",
            "a",
            "--unix",
            "--json",
        ],
        vec!["graph", "unpublish-bridge", "--run-id", "a", "--unix"],
        vec![
            "graph",
            "publish-bridge",
            "--run-id",
            "a",
            "--unix",
            "--hostname",
            "https://bad.hack",
        ],
        vec![
            "graph",
            "publish-bridge",
            "--run-id",
            "a",
            "--port",
            "3000",
            "--hostname",
            "demo.hack",
        ],
        vec![
            "graph",
            "unpublish-bridge",
            "--run-id",
            "a",
            "--hostname",
            "demo.hack",
        ],
        vec!["graph", "unpublish-bridge", "--run-id", "a", "--slot", "0"],
    ] {
        let fixture = Fixture::new();
        let output = invoke(&fixture, &args);
        assert!(!output.status.success());
        let failure: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(failure["code"], "graph_arguments");
    }
}
