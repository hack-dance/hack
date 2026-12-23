mod common;
use common::Fixture;
use serde_json::Value;
use std::{
    fs::{self, File, OpenOptions},
    io::{Seek, SeekFrom},
    os::unix::{
        fs::{OpenOptionsExt, PermissionsExt},
        io::AsRawFd,
        process::CommandExt,
    },
    path::Path,
    process::{Command, Output},
};

const FD: i32 = 97;

fn private(path: &Path) -> File {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .unwrap()
}

fn arm(cmd: &mut Command, file: &File, key: &str) {
    let source = file.as_raw_fd();
    cmd.env("HACK_NATIVE_CPU_REPORT_FD", key);
    // SAFETY: only the child's copy of the descriptor table changes.
    // This closure uses async-signal-safe syscalls before exec.
    unsafe {
        cmd.pre_exec(move || {
            if libc::dup2(source, FD) < 0 || libc::fcntl(FD, libc::F_SETFD, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

fn observe(cmd: &mut Command, file: &File, key: &str) -> Output {
    arm(cmd, file, key);
    cmd.output().unwrap()
}

fn check(f: &Fixture) -> Command {
    let mut cmd = f.cmd();
    cmd.args([
        "config",
        "validate",
        "--file",
        ".hack/hack.config.json",
        "--json",
    ]);
    cmd
}

#[test]
fn exit_code_cpu_and_reaped_status_without_arguments_or_output() {
    let f = Fixture::new();
    f.script("hack-cli-compat", "exit 76");
    f.script(
        "hack-config-compiler",
        r#"
test -z "${HACK_NATIVE_CPU_REPORT_FD+x}" || exit 73
test ! -e /dev/fd/97 || exit 74
printf 'should-stay-private'
i=0
while test "$i" -lt 2500; do i=$((i+1)); done
exit 7"#,
    );
    let path = f.path.join("report");
    let mut file = private(&path);
    file.seek(SeekFrom::Start(461)).unwrap();
    let ordinary = check(&f).output().unwrap();
    let result = observe(&mut check(&f), &file, "97");
    assert_eq!(ordinary.status.code(), Some(1), "{ordinary:?}");
    assert_eq!(result.status, ordinary.status);
    assert_eq!(result.stdout, ordinary.stdout);
    assert_eq!(result.stderr, ordinary.stderr);
    assert_eq!(file.stream_position().unwrap(), 461);
    let body = fs::read_to_string(path).unwrap();
    assert!(
        !body.contains("should-stay-private")
            && !body.contains("--protocol")
            && !body.contains(f.path.to_str().unwrap())
    );
    let report: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(report["version"], 1);
    assert_eq!(report["exitCode"], 1);
    assert_eq!(report["started"], 1, "{report}");
    assert_eq!(report["ended"], 1);
    assert_eq!(report["recordsComplete"], true, "{report}");
    assert!(report["selfUserMs"].is_number() && report["selfSystemMs"].is_number());
    let child = &report["records"][0];
    assert_eq!(child["category"], "compiler");
    assert_eq!(child["sequence"], 1);
    assert_eq!(child["exitCode"], 7);
    assert!(child["cpuTimeMs"].as_f64().unwrap() > 0.);
    assert!(child["maxRssBytes"].is_u64());
}

#[test]
fn invalid_or_changed_reports_never_override_the_command() {
    let f = Fixture::new();
    f.script("hack-cli-compat", "exit 76");
    for (kind, action) in [
        ("malformed", ":"),
        ("wide", ":"),
        ("readonly", ":"),
        ("linked", ":"),
        ("initial", ":"),
        ("unlinked", "rm report"),
        ("modified", "printf preserved > report"),
        ("remode", "chmod 644 report; chmod 600 report"),
        ("replace", "rm report; : >report"),
    ] {
        f.script("hack-config-compiler", &format!("{action}\nexit 7"));
        let path = f.path.join("report");
        let mut file = private(&path);
        match kind {
            "wide" => fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap(),
            "linked" => fs::hard_link(&path, f.path.join("other")).unwrap(),
            "initial" => fs::write(&path, b"preserved").unwrap(),
            "readonly" => file = File::open(&path).unwrap(),
            _ => {}
        }
        let key = if kind == "malformed" { "097" } else { "97" };
        let out = observe(&mut check(&f), &file, key);
        assert_eq!(out.status.code(), Some(1), "{kind}: {out:?}");
        assert_eq!(
            serde_json::from_slice::<Value>(&out.stdout).unwrap()["error"]["code"],
            "E_COMPILER_RESPONSE"
        );
        let len = if matches!(kind, "modified" | "initial") {
            9
        } else {
            0
        };
        assert_eq!(file.metadata().unwrap().len(), len, "{kind}");
        if kind == "unlinked" {
            assert!(!path.exists());
        } else {
            assert_eq!(path.metadata().unwrap().len(), len);
            fs::remove_file(path).unwrap();
        }
    }
}

#[test]
fn timing_environment_does_not_change_dispatch_and_only_a_transfer_inherits_the_report() {
    let f = Fixture::new();
    f.script(
        "hack-cli-compat",
        r#"
test "$*" = "x compatibility-probe"
test "$HACK_NATIVE_CPU_REPORT_FD" = 97
test -e /dev/fd/97
exit 23"#,
    );
    let path = f.path.join("report");
    let file = private(&path);
    let result = observe(f.cmd().args(["x", "compatibility-probe"]), &file, "97");
    assert_eq!(result.status.code(), Some(23), "{result:?}");
    assert_eq!(file.metadata().unwrap().len(), 0);
    let result = observe(
        f.cmd()
            .env("HACK_TIMINGS", "1")
            .env("HACK_TIMINGS_FILE", "not-written")
            .arg("--help"),
        &file,
        "97",
    );
    assert!(result.status.success(), "{result:?}");
    assert!(!f.path.join("not-written").exists());
    let report: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(report["recordsComplete"], true);
    assert_eq!(report["exitCode"], 0);
    assert_eq!(report["started"], 0);
}

#[test]
fn outer_wait_includes_a_real_waited_grandchild() {
    let f = Fixture::new();
    f.script("hack-cli-compat", "exit 76");
    f.script(
        "hack-config-compiler",
        r#"
# Keep the direct child's own work small. The grandchild burns CPU.
# A missing grandchild sample must not pass the residual test.
/bin/sh -c 'n=0;while test "$n" -lt 180000; do n=$((n+1));done'
exit 7"#,
    );
    let path = f.path.join("report");
    let file = private(&path);
    let mut cmd = check(&f);
    arm(&mut cmd, &file, "97");
    let child = cmd
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let usage = outer_usage(child);
    let ms = |t: libc::timeval| t.tv_sec as f64 * 1000.0 + t.tv_usec as f64 / 1000.0;
    let outer = ms(usage.ru_utime) + ms(usage.ru_stime);
    let report: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(report["recordsComplete"], true, "{report}");
    assert_eq!(report["started"], 1);
    let record = &report["records"][0];
    assert_eq!(record["exitCode"], 7);
    let child_ms = record["cpuTimeMs"].as_f64().unwrap();
    let own_ms = report["selfUserMs"].as_f64().unwrap() + report["selfSystemMs"].as_f64().unwrap();
    let residual = (own_ms + child_ms - outer).abs();
    eprintln!(
        "Independent CPU (ms) outer={outer:.2} own={own_ms:.2} child={child_ms:.2} residual={residual:.2}"
    );
    assert!(child_ms > 50.0, "{report}");
    assert!(residual <= 50.0_f64.max(outer * 0.05));
}

fn outer_usage(child: std::process::Child) -> libc::rusage {
    let pid = child.id() as i32;
    let mut status = 0;
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    loop {
        // SAFETY: this is the sole waiter for this exact child. The
        // kernel fills the status and rusage on a positive return.
        if unsafe { libc::wait4(pid, &mut status, 0, usage.as_mut_ptr()) } == pid {
            break;
        }
        assert_eq!(
            std::io::Error::last_os_error().kind(),
            std::io::ErrorKind::Interrupted
        );
    }
    assert!(libc::WIFEXITED(status));
    assert_eq!(libc::WEXITSTATUS(status), 1);
    unsafe { usage.assume_init() }
}

#[test]
fn a_file_size_limit_cannot_turn_success_into_sigxfsz() {
    let f = Fixture::new();
    f.script("hack-cli-compat", "exit 76");
    let file = private(&f.path.join("report"));
    let mut cmd = f.cmd();
    // SAFETY: only the child receives these zero file limits. Standard
    // streams are pipes and the report is the sole possible file write.
    unsafe {
        cmd.pre_exec(|| {
            let limit = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            if libc::setrlimit(libc::RLIMIT_FSIZE, &limit) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let result = observe(cmd.arg("--help"), &file, "97");
    assert!(result.status.success(), "{:?}", result.status);
    assert!(!result.stdout.is_empty());
    assert_eq!(file.metadata().unwrap().len(), 0);
}
