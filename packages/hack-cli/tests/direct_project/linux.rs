//! Live Linux Direct VM. The fixture never shares the host's Docker socket.
use super::Project;
use std::{
    fs,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

fn container(project: &Project) -> String {
    let report = project.observe();
    assert_eq!(report["data"]["status"], "observed");
    let app = &report["data"]["items"][0];
    assert_eq!(app["service"], "app");
    app["container"].as_str().unwrap().to_owned()
}

// Check only the worker in this fixture's private stack record.
fn worker(project: &Project) -> PathBuf {
    let stacks = project.root.join("n/.hack-local/run/hack-vmm/stacks");
    let mut records = fs::read_dir(stacks)
        .unwrap()
        .map(|entry| entry.unwrap().path().join("stack-state.json"))
        .filter(|file| file.is_file());
    let data = fs::read(records.next().expect("missing running stack")).unwrap();
    assert!(records.next().is_none());
    let state: serde_json::Value = serde_json::from_slice(&data).unwrap();
    let pid = state["worker_pid"].as_u64().unwrap();
    let exe = PathBuf::from(format!("/proc/{pid}/exe"));
    assert_eq!(
        fs::read_link(&exe).unwrap(),
        project.hack.with_file_name("hack-vmm")
    );
    exe
}

#[track_caller]
fn check_launch(project: &Project, args: &[&str], code: i32, expected: &str) {
    for action in ["exec", "run"] {
        let mut pipe = vec![action];
        if action == "exec" {
            pipe.push("--no-interactive");
        }
        pipe.extend_from_slice(args);
        let output = project.command(&pipe).output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(code),
            "{action} without a terminal"
        );
        assert!(output.stdout.is_empty());
        assert_eq!(output.stderr, format!("{expected}\n").as_bytes());

        let mut terminal = project.terminal(&[&[action][..], args].concat());
        terminal.expect_exit(code);
        assert_eq!(terminal.bytes, format!("{expected}\r\n").as_bytes());
    }
}

#[test]
#[ignore = "requires Linux KVM, a standalone Direct VM bundle and registry access"]
fn installed_kvm_launches() {
    let mut project = Project::configured("lab", |root| {
        fs::write(
            root.join(".hack/hack.config.json"),
            r#"{"name":"lab","runtime":{"engine":"native"},"controlPlane":{"daemon":{"autoStart":false}}}"#,
        )
        .unwrap();
        fs::write(
            root.join(".hack/docker-compose.yml"),
            r#"services:
  app:
    image: busybox:1.37
    command: ["sleep", "3600"]
"#,
        )
        .unwrap();
    });
    // Use the project's selection. An environment override would hide a
    // regression in the Linux development bundle's engine selection.
    project.standard = true;
    project.run(&["up", "--detach", "--json"]);
    let first = container(&project);
    let vm = worker(&project);
    let boot = project.run(&[
        "exec",
        "--no-interactive",
        "app",
        "--",
        "cat",
        "/proc/sys/kernel/random/boot_id",
    ]);
    assert_eq!(boot.len(), 37);
    assert!(boot != fs::read("/proc/sys/kernel/random/boot_id").unwrap());

    // No command or working-directory path may appear in these diagnostics.
    check_launch(
        &project,
        &["app", "--", "/absent-program"],
        127,
        "container execve failed: No such file or directory (os error 2)",
    );
    check_launch(
        &project,
        &["app", "--", "/etc/passwd"],
        126,
        "container execve failed: Permission denied (os error 13)",
    );
    check_launch(
        &project,
        &[
            "--workdir",
            "/absent-dir",
            "app",
            "--",
            "sh",
            "-c",
            "echo started >> /tmp/attempts",
        ],
        125,
        "container chdir(workdir) failed: No such file or directory (os error 2)",
    );
    // A real program exiting with a reserved code owns its own output.
    for code in [125, 126, 127] {
        check_launch(
            &project,
            &[
                "app",
                "--",
                "sh",
                "-c",
                &format!("echo mine >&2; exit {code}"),
            ],
            code,
            "mine",
        );
    }

    let mut exec = project.terminal(&[
        "exec",
        "app",
        "--",
        "sh",
        "-ec",
        // A local interrupt alone could return 130. Require a reply from the guest.
        "echo once >> /tmp/attempts; trap 'echo interrupted >> /tmp/attempts; exit 42' INT; echo listening; while :; do sleep 1; done",
    ]);
    exec.until(|p| p.sent("listening"));
    exec.send(b"\x03");
    exec.expect_exit(42);
    let attempts = project.run(&[
        "exec",
        "--no-interactive",
        "app",
        "--",
        "cat",
        "/tmp/attempts",
    ]);
    assert_eq!(attempts, b"once\ninterrupted\n");

    project.run(&["restart", "--json"]);
    assert_ne!(first, container(&project));
    assert_eq!(vm, worker(&project));
    project.run(&["down", "--json"]);
    project.quiet();
    let deadline = Instant::now() + Duration::from_secs(5);
    while vm.try_exists().unwrap() {
        assert!(
            Instant::now() < deadline,
            "KVM worker still running after down"
        );
        thread::sleep(Duration::from_millis(25));
    }
    assert!(!project.root.join("home/action").try_exists().unwrap());
}
