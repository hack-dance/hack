use super::*;
use crate::cli::CLI;
use serde_json::Value;
use std::{
    cell::{Cell, RefCell},
    ffi::OsString,
    fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::PathBuf,
};
fn parse(args: &[&str]) -> Invocation {
    CLI.parse(&args.iter().map(OsString::from).collect::<Vec<_>>())
        .unwrap()
}

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let home = Path::new("/tmp")
            .canonicalize()
            .unwrap()
            .join(crate::process::uuid().unwrap());
        fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
        for sub in ["bin", "Library", ".hack"] {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(home.join(sub))
                .unwrap()
        }
        let program = home.join("bin/hack");
        fs::write(&program, b"").unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        Self(home)
    }
    fn program(&self) -> Program {
        let mut p = Program::new(self.0.clone(), self.0.join("bin/hack")).unwrap();
        p.search = self.0.join("bin").to_str().unwrap().to_owned();
        p
    }
    fn plan(&self) -> Plan {
        Plan {
            path: self.0.join("Library/LaunchAgents/dance.hack.hackd.plist"),
            allowed: true,
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn describe(target: &str, program: &Program) -> String {
    let exe = program.exe.display();
    format!(
        "{target} = {{\nstate = waiting\nprogram = {exe}\narguments = {{\n{exe}\ndaemon\nstart\n--foreground\n}}\ninherited environment = {{\nPATH => /elsewhere\n}}\nenvironment = {{\nPATH => {}\nHOME => {}\n}}\nresource coalition = {{\npid = 250\n}}\n}}\n",
        program.search,
        program.home.display()
    )
}

#[test]
fn nested_fields_never_substitute_for_the_loaded_program_or_environment() {
    let f = Fixture::new();
    let target = "gui/501/dance.hack.hackd";
    let program = Program::new(f.0.clone(), f.0.join("bin/hack")).unwrap();
    let text = describe(target, &program);
    let parse = |s: &str| Job::read(s, target, &f.plan().path, &program);
    assert_eq!(parse(&text), Some(Job::Idle));
    assert_eq!(
        parse(&text.replace("state = waiting", "state = running\npid = 133")),
        Some(Job::Running(133))
    );
    for changed in [
        text.replace("start\n", "stop\n"),
        text.replace("program = ", "program = /another\nprogram = "),
        text.replace("PATH => ", "PATH => custom\nPATH => "),
        text.replace("environment = {", "other = {"),
        text.replace("state = waiting", "state = running"),
        text.replace("daemon\n", "extra = {\n}\ndaemon\n"),
        format!("{text}extra"),
    ] {
        assert_eq!(parse(&changed), None)
    }
}

#[test]
fn launch_failure_is_terminal_and_uninstall_preserves_other_settings() {
    let f = Fixture::new();
    let home = f.0.join(".hack");
    let config = home.join("hack.config.json");
    fs::write(
        &config,
        r#"{"marker":true,"controlPlane":{"daemon":{"launchd":{"runAtLoad":true}}}}"#,
    )
    .unwrap();
    let paths = Paths::resolve(&home).unwrap();
    let plan = f.plan();
    let signal = AtomicUsize::new(0);
    let calls = RefCell::new(Vec::new());
    let installed = Cell::new(false);
    let ctl = |args: &[&str]| {
        calls.borrow_mut().push(args[0].to_owned());
        match args[0] {
            "print" if installed.get() => (0, describe(args[1], &f.program()), String::new()),
            "print" => (113, String::new(), String::new()),
            "bootstrap" => {
                assert_eq!(Path::new(args[2]), plan.path);
                installed.set(true);
                (0, String::new(), String::new())
            }
            "kickstart" => (71, String::new(), String::new()),
            "bootout" => {
                installed.set(false);
                (0, String::new(), String::new())
            }
            _ => panic!("unexpected action"),
        }
    };
    let m = Manager::new(&plan, &paths, f.program(), &ctl, &signal);
    let mut trace = Trace::default();
    let result = m
        .run(
            &parse(&["daemon", "install", "--no-run-at-load", "--no-gui-only"]),
            &mut trace,
        )
        .unwrap();
    assert!(result.unwrap_err().contains("exit code 71"));
    let doc = fs::read_to_string(&plan.path).unwrap();
    assert!(!doc.contains("Aqua") && !doc.contains("<true/>"));
    assert_eq!(
        calls.borrow().iter().filter(|s| *s == "bootstrap").count(),
        1
    );
    assert_eq!(
        calls.borrow().iter().filter(|s| *s == "kickstart").count(),
        1
    );
    assert!(
        m.run(&parse(&["daemon", "uninstall"]), &mut trace)
            .unwrap()
            .is_ok()
    );
    assert!(!plan.path.exists());
    let doc: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    assert_eq!(doc["marker"], true);
    assert_eq!(doc["controlPlane"]["daemon"]["launchd"]["installed"], false);
    assert_eq!(doc["controlPlane"]["daemon"]["launchd"]["runAtLoad"], true);
}

struct Listener {
    done: std::sync::mpsc::Sender<()>,
    handle: Option<thread::JoinHandle<()>>,
    files: [PathBuf; 2],
}
impl Listener {
    fn start(paths: &Paths) -> Self {
        use std::{
            io::{BufRead, BufReader, Write},
            os::unix::net::UnixListener,
            sync::mpsc,
        };
        let files = [paths.root.join("hackd.pid"), paths.socket.clone()];
        let listener = UnixListener::bind(&files[1]).unwrap();
        listener.set_nonblocking(true).unwrap();
        fs::write(&files[0], std::process::id().to_string()).unwrap();
        for name in &files {
            fs::set_permissions(name, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let (done, stop) = mpsc::channel();
        let handle = Some(thread::spawn(move || {
            let body = serde_json::json!({"version":crate::cli::VERSION}).to_string();
            while stop.try_recv() == Err(mpsc::TryRecvError::Empty) {
                match listener.accept() {
                    Ok((mut conn, _)) => {
                        conn.set_nonblocking(false).unwrap();
                        conn.set_read_timeout(Some(Duration::from_millis(500)))
                            .unwrap();
                        let mut lines = BufReader::new(&conn).lines();
                        assert_eq!(lines.next().unwrap().unwrap(), "GET /v1/status HTTP/1.1");
                        for line in lines {
                            if line.unwrap().is_empty() {
                                break;
                            }
                        }
                        write!(conn,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2))
                    }
                    Err(e) => panic!("{e}"),
                }
            }
        }));
        Self {
            done,
            handle,
            files,
        }
    }
}
impl Drop for Listener {
    fn drop(&mut self) {
        let _ = self.done.send(());
        self.handle.take().unwrap().join().unwrap();
        for file in &self.files {
            fs::remove_file(file).unwrap();
        }
    }
}

#[test]
fn launch_agent_lifecycle_verifies_the_actual_listener_and_rejects_owner_drift() {
    let f = Fixture::new();
    let home = f.0.join(".hack");
    fs::remove_dir(&home).unwrap();
    let paths = Paths::resolve(&home).unwrap();
    assert!(paths.socket.starts_with(&home));
    let plan = f.plan();
    let signal = AtomicUsize::new(0);
    let calls = RefCell::new(Vec::new());
    let installed = Cell::new(false);
    let server = RefCell::new(None);
    let drift = Cell::new(false);
    let ctl = |args: &[&str]| {
        if args[0] != "print" {
            calls.borrow_mut().push(args[0].to_owned());
        }
        match args {
            ["print", target] if installed.get() => {
                let mut out = describe(target, &f.program());
                if server.borrow().is_some() {
                    let pid = std::process::id() + u32::from(drift.get());
                    out = out.replace("state = waiting", &format!("state = running\npid = {pid}"));
                }
                return (0, out, String::new());
            }
            ["print", _] => return (113, String::new(), String::new()),
            ["bootstrap", _, path] => {
                assert_eq!(Path::new(path), plan.path);
                installed.set(true);
            }
            ["kickstart", _] => {
                assert!(installed.get());
                assert!(server.replace(Some(Listener::start(&paths))).is_none());
            }
            ["kill", "SIGTERM", _] => {
                assert!(server.take().is_some());
            }
            ["bootout", _] => {
                drop(server.take());
                installed.set(false);
            }
            _ => panic!("unexpected action"),
        }
        (0, String::new(), String::new())
    };
    let m = Manager::new(&plan, &paths, f.program(), &ctl, &signal);
    let run = |action: &str| m.run(&parse(&["daemon", action]), &mut Trace::default());
    assert!(run("install").unwrap().unwrap().ends_with("installed"));
    let config = home.join("hack.config.json");
    let doc: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    assert_eq!(doc["controlPlane"]["daemon"]["launchd"]["installed"], true);
    assert!(
        run("install")
            .unwrap()
            .unwrap()
            .contains("already installed")
    );
    drift.set(true);
    assert!(run("restart").is_none());
    assert!(run("uninstall").is_none());
    assert_eq!(calls.borrow().as_slice(), ["bootstrap", "kickstart"]);
    drift.set(false);
    assert!(run("restart").unwrap().is_ok());
    assert!(run("uninstall").unwrap().is_ok());
    assert!(!plan.path.exists());
    assert!(!paths.socket.exists());
    assert_eq!(
        calls.borrow().as_slice(),
        ["bootstrap", "kickstart", "kill", "kickstart", "bootout"]
    );
}
