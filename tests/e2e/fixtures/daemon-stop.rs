// Linux-only helper run by rust-cli-daemon.sh inside a private PID namespace.
// It owns only the listener the test requested.
use std::{
    env, fs,
    io::{Read, Write},
    os::unix::{net::UnixListener, process::CommandExt},
    path::PathBuf,
    process,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};
static TERM: AtomicBool = AtomicBool::new(false);
extern "C" fn notice(_: i32) {
    TERM.store(true, Ordering::Relaxed)
}
unsafe extern "C" {
    fn signal(number: i32, handler: extern "C" fn(i32)) -> usize;
}
fn main() {
    let dir = PathBuf::from(env::var_os("HACK_HOME").unwrap()).join("daemon");
    let action = env::var("PEER").unwrap();
    let path = dir.join("hackd.sock");
    let socket = UnixListener::bind(&path).unwrap();
    assert_ne!(unsafe { signal(15, notice) }, usize::MAX);
    fs::write(dir.join("hackd.pid"), process::id().to_string()).unwrap();
    socket.set_nonblocking(true).unwrap();
    while !TERM.load(Ordering::Relaxed) {
        if action == "old"
            && let Ok((mut stream, _)) = socket.accept()
        {
            stream
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            let mut request = [0; 4096];
            if stream.read(&mut request).unwrap_or(0) != 0 {
                let body = r#"{"version":"0.0.0"}"#;
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
    fs::write(dir.join("received"), "term").unwrap();
    match action.as_str() {
        "change" => {
            fs::write(dir.join("new"), "9007199254740991\n").unwrap();
            fs::rename(dir.join("new"), dir.join("hackd.pid")).unwrap();
        }
        "exec" => {
            drop(socket);
            panic!("{}", process::Command::new("/bin/sleep").arg("15").exec());
        }
        "hold" => (),
        "old" => return,
        _ => unreachable!(),
    }
    thread::sleep(Duration::from_secs(15));
}
