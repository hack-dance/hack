//! These exercise real pipes, PTYs, child exit and disconnect. The guest
//! namespace, cgroup and filesystem path needs the installed VM tests.
use super::*;
use hack_vm_protocol::{read_frame, write_frame};
use std::{
    net::Shutdown,
    os::{fd::AsFd, unix::net::UnixStream},
};

fn fixture(
    tty: bool,
    script: &'static CStr,
    drive: impl FnOnce(UnixStream) + Send + 'static,
) -> io::Result<i32> {
    // Keep the fixture's service live unless a test supplies an expiring pidfd.
    fixture_with_service(
        tty,
        script,
        pidfd_open_cloexec(std::process::id() as libc::pid_t)?,
        drive,
    )
}

fn fixture_with_service(
    tty: bool,
    script: &'static CStr,
    service: OwnedFd,
    drive: impl FnOnce(UnixStream) + Send + 'static,
) -> io::Result<i32> {
    let (host, guest) = UnixStream::pair().unwrap();
    host.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
    host.set_write_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    let link = Link::new(guest.as_fd(), tty.then_some((90, 35)), service)?;
    let (stdout_r, stdout_w) = create_cloexec_pipe()?;
    let (stderr_r, stderr_w) = create_cloexec_pipe()?;
    let (err_r, err_w) = create_cloexec_pipe()?;
    let child = unsafe { libc::fork() };
    assert!(child >= 0);
    if child == 0 {
        // SAFETY: private child table, only signal-safe operations until exec.
        unsafe {
            if !tty {
                libc::setpgid(0, 0);
            }
            link.child(
                stdout_w.as_raw_fd(),
                stderr_w.as_raw_fd(),
                err_w.as_raw_fd(),
            );
            libc::execl(
                c"/bin/sh".as_ptr(),
                c"sh".as_ptr(),
                c"-c".as_ptr(),
                script.as_ptr(),
                std::ptr::null::<libc::c_char>(),
            );
            libc::_exit(120);
        }
    }
    drop((stdout_w, stderr_w, err_w));
    let client = thread::spawn(move || drive(host));
    let result = collect(
        child,
        ChildPipes {
            stdout_r,
            stderr_r,
            err_r,
        },
        ChildCollectOptions {
            cgroup_dir: None,
            cancel: None,
            cancel_peer_fd: None,
            exec_start: Instant::now(),
            timeout_ms: 1,
            max_output_bytes: 1,
        },
        Some(link),
    );
    if let Ok(ref out) = result {
        write_frame(
            &guest,
            0,
            true,
            &AttachOutput::Exit {
                exit_code: out.exit_code,
            },
        )
        .unwrap();
    }
    drop(guest);
    client.join().unwrap();
    // The collector owns the sole wait. No zombie remains on either path.
    assert_eq!(
        unsafe { libc::waitpid(child, std::ptr::null_mut(), libc::WNOHANG) },
        -1
    );
    assert_eq!(
        io::Error::last_os_error().raw_os_error(),
        Some(libc::ECHILD)
    );
    result.map(|out| out.exit_code)
}

fn replies(host: &UnixStream, exit: i32) -> (Vec<u8>, Vec<u8>) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    loop {
        let frame = read_frame::<AttachOutput>(host).unwrap();
        assert_eq!(frame.channel, 0);
        assert!(frame.end);
        match frame.message {
            AttachOutput::Data {
                stream: Stream::Stdout,
                bytes,
            } => out.extend(bytes),
            AttachOutput::Data {
                stream: Stream::Stderr,
                bytes,
            } => err.extend(bytes),
            AttachOutput::Exit { exit_code } => {
                assert_eq!(exit_code, exit);
                return (out, err);
            }
            AttachOutput::Failed {} => panic!("guest refused command"),
        }
    }
}

#[test]
fn pipes_relay_binary_stdin_eof_and_separate_large_outputs() {
    let status = fixture(
        false,
        c"cat; head -c 100000 /dev/zero >&2; exit 41",
        |host| {
            let payload = vec![0, 1, 255, 3, 10];
            write_frame(
                &host,
                0,
                true,
                &AttachInput::Data {
                    bytes: payload.clone(),
                },
            )
            .unwrap();
            write_frame(&host, 0, true, &AttachInput::Eof {}).unwrap();
            let (out, err) = replies(&host, 41);
            assert_eq!(out, payload);
            assert_eq!(err, vec![0; 100000]);
        },
    );
    assert_eq!(status.unwrap(), 41)
}

#[test]
fn controlling_terminal_accepts_resize_before_input() {
    let status=fixture(true,c"test -t 0 && test -t 1 && test -t 2 || exit 90; read line; stty size; echo received-$line >&2; exit 23",|host|{
        write_frame(&host,0,true,&AttachInput::Resize{cols:115,rows:46}).unwrap();
        write_frame(&host,0,true,&AttachInput::Data{bytes:b"go\n".to_vec()}).unwrap();
        let (out,err)=replies(&host,23);
        assert!(err.is_empty());
        let text=String::from_utf8(out).unwrap();
        assert!(text.contains("46 115"));
        assert!(text.contains("received-go"));
    });
    assert_eq!(status.unwrap(), 23)
}

#[test]
fn disconnect_and_cancel_reap_even_under_backpressure() {
    for cancel in [false, true] {
        let started = Instant::now();
        let result = fixture(false, c"exec cat /dev/zero", move |host| {
            let _ = read_frame::<AttachOutput>(&host).unwrap();
            if cancel {
                write_frame(&host, 0, true, &AttachInput::Cancel {}).unwrap();
                thread::sleep(Duration::from_millis(80));
            } else {
                host.shutdown(Shutdown::Both).unwrap()
            }
        });
        assert!(result.is_err());
        assert!(started.elapsed() < Duration::from_secs(3));
    }
}

#[test]
fn stopping_the_original_service_ends_a_job_even_when_its_peer_is_still_live() {
    use std::process::{Command, Stdio};
    let mut service = Command::new("/bin/sh")
        .args(["-c", "read line || exit 0"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let pidfd = pidfd_open_cloexec(service.id() as libc::pid_t).unwrap();
    let result = fixture_with_service(false, c"echo hello; exec sleep 10", pidfd, move |host| {
        assert!(matches!(
            read_frame::<AttachOutput>(&host).unwrap().message,
            AttachOutput::Data { .. }
        ));
        drop(service.stdin.take());
        assert!(service.wait().unwrap().success());
        assert!(read_frame::<AttachOutput>(&host).is_err());
    });
    assert!(result.is_err());
}

#[test]
fn an_old_guard_cannot_drain_a_new_generation() {
    let state = Mutex::new(ContainerRegistryState::default());
    let changed = Condvar::new();
    state.lock().unwrap().slots.insert(
        "web".into(),
        ContainerSlot::Stopping {
            active_execs: 1,
            generation: 2,
        },
    );
    for generation in [1, 2] {
        drop(ExecAdmissionGuard {
            state: &state,
            changed: &changed,
            id: "web".into(),
            generation,
        });
        let lock = state.lock().unwrap();
        let Some(ContainerSlot::Stopping { active_execs, .. }) = lock.slots.get("web") else {
            panic!("missing service")
        };
        assert_eq!(*active_execs, usize::from(generation == 1));
    }
}
