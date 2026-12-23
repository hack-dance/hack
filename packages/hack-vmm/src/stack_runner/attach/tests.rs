use super::super::{StackServiceState, process_start_token, write_atomic_json_file};
use super::*;
use hack_vm_protocol::{CAP_CONTAINER_ATTACH, MAX_FRAME, read_frame, write_frame};
use std::{fs, io::Read, thread};

const BOOT: &str = "00000000-0000-4000-8000-000000000101";
const INC: &str = "00000000-0000-4000-8000-000000000102";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Reply {
    Legacy,
    WrongBoot,
    WrongIncarnation,
    WrongService,
    WrongPid,
    Refused,
    Accepted,
}

fn accept(mut peer: UnixStream, reply: Reply) {
    peer.set_read_timeout(Some(HANDSHAKE)).unwrap();
    let hello = read_frame::<Request>(&peer).unwrap();
    let Request::Hello { capabilities, .. } = hello.message else {
        panic!("missing hello")
    };
    assert_ne!(capabilities & CAP_CONTAINER_ATTACH, 0);
    let boot = if reply == Reply::WrongBoot { INC } else { BOOT };
    let incarnation = if reply == Reply::WrongIncarnation {
        BOOT
    } else {
        INC
    };
    write_frame(
        &peer,
        0,
        true,
        &Response::Welcome {
            version: 2,
            capabilities: if reply == Reply::Legacy {
                capabilities & !CAP_CONTAINER_ATTACH
            } else {
                capabilities
            },
            max_frame: MAX_FRAME as u32,
            max_jobs: 16,
            output_retention: 65536,
            boot: boot.into(),
            incarnation: incarnation.into(),
        },
    )
    .unwrap();
    assert_eq!(
        read_frame::<Request>(&peer).unwrap().message,
        Request::Facts {}
    );
    write_frame(
        &peer,
        1,
        true,
        &Response::Facts {
            arch: "aarch64".into(),
            kernel: "6".into(),
            agent_version: "1".into(),
            unix_ms: 0,
            boot: boot.into(),
            incarnation: incarnation.into(),
        },
    )
    .unwrap();
    if !matches!(
        reply,
        Reply::Legacy | Reply::WrongBoot | Reply::WrongIncarnation
    ) {
        assert_eq!(
            read_frame::<Request>(&peer).unwrap().message,
            Request::ContainerAttach {
                id: "web".into(),
                pid: 17,
                one_off: true
            }
        );
        let answer = if reply == Reply::Refused {
            Response::Conflict {}
        } else {
            Response::ContainerAttached {
                id: if reply == Reply::WrongService {
                    "db"
                } else {
                    "web"
                }
                .into(),
                pid: if reply == Reply::WrongPid { 18 } else { 17 },
                generation: 9,
            }
        };
        write_frame(&peer, 2, true, &answer).unwrap();
    }
    let mut byte = [0];
    assert_eq!(
        peer.read(&mut byte).unwrap(),
        0,
        "extra bytes after {reply:?}"
    );
}

#[test]
fn negotiation_sends_only_metadata_and_requires_exact_identity_and_capability() {
    for reply in [
        Reply::Legacy,
        Reply::WrongBoot,
        Reply::WrongIncarnation,
        Reply::WrongService,
        Reply::WrongPid,
        Reply::Refused,
        Reply::Accepted,
    ] {
        let (stream, peer) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || accept(peer, reply));
        let admission = negotiate(&stream, BOOT, INC, "web", 17, true);
        drop(stream);
        server.join().unwrap();
        assert_eq!(
            admission.ok(),
            (reply == Reply::Accepted).then_some(9),
            "{reply:?}"
        );
    }
}

fn launch() -> Launch {
    Launch {
        argv: vec!["echo".into(), "two words".into()],
        env: vec!["LABEL=one two".into()],
        workdir: "/tmp".into(),
        terminal: Some((81, 24)),
    }
}
fn ready(dir: &Path) -> (Ready, UnixStream) {
    let pid = std::process::id();
    let state = StackState {
        schema_version: 1,
        name: "example".into(),
        worker_pid: pid,
        worker_start_token: process_start_token(pid).unwrap(),
        proxy_pid: None,
        proxy_start_token: None,
        boot_uuid: BOOT.into(),
        incarnation_uuid: INC.into(),
        started_unix_ms: 1,
        agent_sock: dir.join("agent.sock"),
        control_sock: dir.join("control.sock"),
        libkrun_path: dir.join("libkrun"),
        service_order: vec!["web".into()],
        services: vec![StackServiceState {
            id: "web".into(),
            pid: 17,
            erofs_mount_us: 0,
            overlay_mount_us: 0,
            start_us: 0,
            health_checked: false,
            completed_init: false,
            stop_signal: None,
        }],
        forwards: vec![],
        provisional: false,
        admitted_manifest_sha256: None,
        host_boot_id: crate::machine::host_boot_id().unwrap(),
    };
    write_atomic_json_file(&dir.join("stack-state.json"), &state, 0o600).unwrap();
    let (stream, peer) = UnixStream::pair().unwrap();
    stream.set_nonblocking(true).unwrap();
    peer.set_read_timeout(Some(HANDSHAKE)).unwrap();
    (
        Ready {
            path: dir.to_owned(),
            pid: 17,
            state,
            generation: 9,
            stream,
        },
        peer,
    )
}

#[test]
fn stale_state_late_change_and_cancellation_send_nothing_and_disconnect() {
    let dir = test_dir("att-refuse");
    for mode in 0..4 {
        let (ready, mut peer) = ready(&dir);
        if mode == 0 {
            let mut replacement = ready.state.clone();
            replacement.services[0].pid += 1;
            write_atomic_json_file(&dir.join("stack-state.json"), &replacement, 0o600).unwrap();
        }
        let polls = std::cell::Cell::new(0);
        let result = ready.submit(
            launch(),
            || mode != 1,
            || {
                polls.set(polls.get() + 1);
                mode == 2 || mode == 3 && polls.get() == 2
            },
        );
        assert!(result.is_err());
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
        if mode == 3 {
            assert_eq!(polls.get(), 2)
        }
    }
    fs::remove_dir_all(dir).unwrap();
}
#[test]
fn submission_preserves_argument_boundaries_and_does_not_retry_after_disconnect() {
    let dir = test_dir("att-send");
    let (ready, mut peer) = ready(&dir);
    let mut conn = ready.submit(launch(), || true, || false).unwrap();
    let frame = read_frame::<AttachInput>(&peer).unwrap();
    let cmd = launch();
    assert_eq!(
        frame.message,
        AttachInput::Launch {
            generation: 9,
            argv: cmd.argv,
            env: cmd.env,
            workdir: cmd.workdir,
            cols: 81,
            rows: 24
        }
    );
    peer.shutdown(std::net::Shutdown::Write).unwrap();
    assert!(conn.receive().is_err());
    drop(conn);
    assert_eq!(peer.read(&mut [0]).unwrap(), 0);
    fs::remove_dir_all(dir).unwrap();
}

fn test_dir(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "hack-{name}-{}-{}",
        std::process::id(),
        super::super::now_unix_ms()
    ));
    fs::create_dir(&path).unwrap();
    path
}
