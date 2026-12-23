//! A real loopback helper, the installed CLI shape, a private Hack home
//! and a scripted Docker client. No helper is left running after a failure.
use super::{helper::respond, *};
use std::{
    io::Write,
    net::{Ipv4Addr, TcpListener},
    path::{Path, PathBuf},
    thread::sleep,
    time::{Duration, Instant},
};

const HELPER: &str = "test-helper";
const SENTINEL: &str = "private-fixture-value";
const OP: &str = "state/shared-helpers/.instances/orchard.operation";

fn ephemeral() -> u16 {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}
fn claim(port: u16) -> PathBuf {
    PathBuf::from(format!(
        "state/shared-helpers/{HELPER}-{port}/{HELPER}.claim.json"
    ))
}
fn read(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}
fn config(port: u16) -> Value {
    json!({
        "name":HELPER,"port":port,"upstreamEnv":"ORIGIN",
        "command":[std::env::current_exe().unwrap(),"--exact","shared::loopback_helper","--nocapture"],
        "env":["PORT","ORIGIN"],"identityPath":"/ready","readyTimeoutMs":5000
    })
}
fn start(f: &Fixture, port: u16) -> Command {
    let mut c = cmd(f, "up");
    c.env("PORT", port.to_string())
        .env("ORIGIN", SENTINEL)
        .env("UNLISTED", "must not inherit");
    c
}

#[test]
fn loopback_helper() {
    let Ok(origin) = std::env::var("ORIGIN") else {
        return;
    };
    if origin != SENTINEL {
        return;
    }
    let port: u16 = std::env::var("PORT").unwrap().parse().unwrap();
    assert!(std::env::var_os("UNLISTED").is_none());
    let record = read(&claim(port));
    let pid = std::process::id();
    assert_eq!(record["phase"], "starting");
    assert_eq!(record["pid"], pid);
    assert_eq!(unsafe { libc::getsid(0) }, pid as i32);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut file = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open("launches")
        .unwrap();
    writeln!(file, "{pid}").unwrap();
    let until = Instant::now() + Duration::from_secs(60);
    while Path::new(".hack").is_dir() && Instant::now() < until {
        if let Ok((mut stream, _)) = listener.accept()
            && !Path::new("silent").exists()
        {
            respond(&mut stream, HELPER, &origin, pid);
        }
        sleep(Duration::from_millis(10));
    }
}

fn assert_success(out: Output) {
    let data = decode(&out);
    assert!(out.status.success(), "{data}");
    private(&out);
}
fn private(out: &Output) {
    for bytes in [&out.stdout, &out.stderr] {
        assert!(!String::from_utf8_lossy(bytes).contains(SENTINEL));
    }
}
fn wait_for(mut ready: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !ready() {
        assert!(Instant::now() < end, "timed out");
        sleep(Duration::from_millis(20));
    }
}

#[test]
fn ensure_reuses_a_ready_claim_and_down_finds_the_removed_definition() {
    let f = fixture();
    fs::create_dir(f.path.join("state")).unwrap();
    fs::write(
        f.path.join("state/hack.config.json"),
        r#"{"controlPlane":{"daemon":{"autoStart":false}}}"#,
    )
    .unwrap();
    let port = ephemeral();
    let path = f.path.join(claim(port));
    hooks(&f, json!({"sharedHelpers":[config(port)]}), json!([]));
    assert_success(start(&f, port).output().unwrap());
    let first = read(&path);
    assert_eq!(first["phase"], "ready");
    assert_eq!(first["ownership"], "owned");
    assert_eq!(first["holders"], json!(["orchard"]));
    assert!(!first.to_string().contains(SENTINEL));
    let operation = fs::read(f.path.join(OP)).unwrap();
    assert_success(start(&f, port).output().unwrap());
    assert_ne!(operation, fs::read(f.path.join(OP)).unwrap());
    assert_eq!(first, read(&path));
    assert_eq!(
        fs::read_to_string(f.path.join("launches"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    hooks(&f, json!({}), json!([]));
    assert_success(cmd(&f, "down").output().unwrap());
    assert!(!path.exists());
    assert!(!f.path.join(OP).exists());
    wait_for(|| std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err());
}

#[test]
fn failed_hook_rolls_back_only_this_operations_new_claims() {
    let f = fixture();
    let ledger = || {
        let instance = f.path.join("state/shared-helpers/.instances");
        let mut files = fs::read_dir(instance)
            .unwrap()
            .flatten()
            .filter(|f| f.file_name().to_str().unwrap().ends_with(".acquired.json"))
            .map(|f| fs::read(f.path()).unwrap())
            .collect::<Vec<_>>();
        assert!(files.len() <= 1);
        files.pop()
    };
    let port = ephemeral();
    let path = f.path.join(claim(port));
    let failure = json!({"sharedHelpers":[config(port)],"up":{"before":[{"name":"failing","command":"exit 17"}]}});
    hooks(&f, failure.clone(), json!([]));
    let out = start(&f, port).output().unwrap();
    private(&out);
    assert!(!out.status.success());
    assert!(f.path.join("launches").exists());
    assert!(!path.exists());
    assert!(ledger().is_none());
    assert!(actions(&f).is_empty());
    hooks(&f, json!({"sharedHelpers":[config(port)]}), json!([]));
    assert_success(start(&f, port).output().unwrap());
    let before = read(&path);
    let held = ledger().unwrap();
    hooks(&f, failure, json!([]));
    assert!(!start(&f, port).output().unwrap().status.success());
    assert_eq!(read(&path), before);
    assert_eq!(ledger().unwrap(), held);
    assert_success(cmd(&f, "down").output().unwrap());
    assert!(!path.exists());
}

#[test]
fn invalid_disabled_and_missing_values_never_invoke_the_helper() {
    let f = fixture();
    let port = ephemeral();
    let mut value = config(port);
    hooks(&f, json!({"sharedHelpers":[value,value]}), json!([]));
    for verb in ["up", "restart", "down"] {
        let out = cmd(&f, verb).output().unwrap();
        assert!(!out.status.success());
        assert!(decode(&out).to_string().contains("duplicates"));
    }
    assert!(!f.path.join("trace").exists());
    hooks(&f, json!({"sharedHelpers":[value]}), json!([]));
    let out = cmd(&f, "up").output().unwrap();
    assert!(!out.status.success());
    assert!(decode(&out).to_string().contains("lists env PORT"));
    assert!(actions(&f).is_empty());
    value["enabled"] = json!(false);
    hooks(&f, json!({"sharedHelpers":[value]}), json!([]));
    assert_success(cmd(&f, "up").output().unwrap());
    assert!(!f.path.join(claim(port)).exists());
    assert!(!f.path.join("launches").exists());
    assert_success(cmd(&f, "down").output().unwrap());
}

#[test]
fn adoption_never_grants_stop_authority_and_a_wrong_upstream_fails_closed() {
    let f = fixture();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let path = f.path.join(claim(port));
    hooks(&f, json!({"sharedHelpers":[config(port)]}), json!([]));
    let probe = |origin: &'static str| {
        let socket = listener.try_clone().unwrap();
        socket.set_nonblocking(true).unwrap();
        let server = std::thread::spawn(move || {
            let mut request = None;
            wait_for(|| {
                request = socket.accept().ok();
                request.is_some()
            });
            respond(&mut request.unwrap().0, HELPER, origin, std::process::id());
        });
        let out = start(&f, port).output().unwrap();
        server.join().unwrap();
        private(&out);
        out
    };
    let out = probe("different");
    assert!(!out.status.success());
    assert!(decode(&out).to_string().contains("wrong-upstream"));
    assert!(actions(&f).is_empty());
    assert_success(probe(SENTINEL));
    let record = read(&path);
    assert_eq!(record["ownership"], "adopted");
    assert!(record.get("pid").is_none());
    assert_success(cmd(&f, "down").output().unwrap());
    assert!(!path.exists());
    assert!(std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_ok());
    assert!(!f.path.join("launches").exists());
}

#[test]
fn interrupt_a_starting_helper_and_retry_without_replaying_the_attempt() {
    let f = fixture();
    let port = ephemeral();
    let path = f.path.join(claim(port));
    hooks(&f, json!({"sharedHelpers":[config(port)]}), json!([]));
    fs::write(f.path.join("silent"), "").unwrap();
    let child = start(&f, port)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    wait_for(|| f.path.join("launches").exists());
    assert_eq!(read(&path)["phase"], "starting");
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGINT) }, 0);
    let out = child.wait_with_output().unwrap();
    private(&out);
    assert_eq!(out.status.code(), Some(130));
    assert!(!path.exists());
    assert!(actions(&f).is_empty());
    assert_eq!(
        fs::read_to_string(f.path.join("launches"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    fs::remove_file(f.path.join("silent")).unwrap();
    assert_success(start(&f, port).output().unwrap());
    assert_success(cmd(&f, "down").output().unwrap());
    assert_eq!(
        fs::read_to_string(f.path.join("launches"))
            .unwrap()
            .lines()
            .count(),
        2
    );
}

#[test]
fn mismatched_claim_is_not_replaced_or_released() {
    let f = fixture();
    let port = ephemeral();
    let path = f.path.join(claim(port));
    hooks(&f, json!({"sharedHelpers":[config(port)]}), json!([]));
    std::os::unix::fs::DirBuilderExt::mode(&mut fs::DirBuilder::new(), 0o700)
        .recursive(true)
        .create(path.parent().unwrap())
        .unwrap();
    let mut record = json!({"version":1,"helper":HELPER,"port":port,"holders":["orchard"],"ownership":"adopted","pid":12});
    for variant in 0..3 {
        match variant {
            1 => {
                record.as_object_mut().unwrap().remove("pid");
                record["holders"] = json!(["orchard", "orchard"]);
            }
            2 => {
                record["holders"] = json!(["orchard"]);
                record["port"] = json!(0);
            }
            _ => {}
        }
        fs::write(&path, record.to_string()).unwrap();
        fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
        let out = start(&f, port).output().unwrap();
        assert!(!out.status.success());
        assert!(decode(&out).to_string().contains("claim-invalid"));
        assert_eq!(read(&path), record);
        assert!(actions(&f).is_empty());
    }
}

#[test]
fn partial_start_and_surviving_orphan_keep_the_helper_until_a_confirmed_down() {
    let f = fixture();
    let port = ephemeral();
    let path = f.path.join(claim(port));
    hooks(&f, json!({"sharedHelpers":[config(port)]}), json!([]));
    f.script("docker",&DOCKER.replace("touch \"$HOME/live\"","touch \"$HOME/live\";exit 42")
        .replace("ps) exit ;;",r#"ps) if test -e "$HOME/unlisted"; then exit 2; fi; if test -e "$HOME/orphan";then echo '{"name":"orchard-older-1","state":"running"}';fi;exit 0 ;;"#));
    let out = start(&f, port).output().unwrap();
    assert!(!out.status.success());
    assert!(f.path.join("live").exists());
    let record = read(&path);
    assert_eq!(record["holders"], json!(["orchard"]));
    for variant in ["orphan", "unlisted"] {
        fs::write(f.path.join(variant), "").unwrap();
        let out = cmd(&f, "down").output().unwrap();
        let data = decode(&out);
        assert!(!out.status.success(), "{data}");
        assert_eq!(data["error"]["code"], "E_LIFECYCLE_FAILED");
        assert!(data["error"]["detail"].to_string().contains(HELPER));
        assert_eq!(read(&path), record);
        fs::remove_file(f.path.join(variant)).unwrap();
    }
    assert_success(cmd(&f, "down").output().unwrap());
    assert!(!path.exists());
}
