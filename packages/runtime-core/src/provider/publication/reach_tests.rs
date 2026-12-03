//! The service-reach handshake (HACK-2860): only the guest relay's acknowledgement,
//! sent after its connect to the service succeeded, counts as reached. No wait does.
use super::{Entry, ServiceReach, connect_bounded, observed_reach, reach_upstream};
use crate::CandidateError;
use std::{
    io::{Read, Write},
    os::unix::{fs::DirBuilderExt, net::UnixListener},
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

/// A short private directory: Unix socket paths are limited to about 100 bytes.
fn scratch() -> PathBuf {
    let path = PathBuf::from("/tmp").join(format!(
        "hkr-{}-{}",
        std::process::id(),
        crate::test_scratch::next_test_scratch()
    ));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&path)
        .unwrap();
    path
}

/// A stand-in for the guest relay that reads the reservation header, waits
/// `delay`, then either acknowledges or closes without a byte.
fn fake_relay(delay: Duration, acknowledge: bool) -> (PathBuf, thread::JoinHandle<Vec<u8>>) {
    let root = scratch();
    let path = root.join("upstream");
    let listener = UnixListener::bind(&path).unwrap();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut header = vec![0u8; 36];
        stream.read_exact(&mut header).unwrap();
        thread::sleep(delay);
        if acknowledge {
            stream.write_all(&[1]).unwrap();
        }
        drop(stream);
        let _ = std::fs::remove_dir_all(root);
        header
    });
    (path, handle)
}

#[test]
fn a_relay_that_closes_after_600_ms_without_acknowledging_is_not_reached() {
    let (path, relay) = fake_relay(Duration::from_millis(600), false);
    let started = Instant::now();
    assert_eq!(
        reach_upstream(&path, TOKEN, Duration::from_secs(6)),
        ServiceReach::Refused
    );
    // The verdict waited for the relay; silence never counted as reached.
    assert!(started.elapsed() >= Duration::from_millis(550));
    let mut expected = b"HKR1".to_vec();
    expected.extend_from_slice(TOKEN.as_bytes());
    assert_eq!(relay.join().unwrap(), expected);
}

#[test]
fn an_acknowledgement_is_reached_even_when_the_connection_closes_at_once() {
    let (path, relay) = fake_relay(Duration::ZERO, true);
    assert_eq!(
        reach_upstream(&path, TOKEN, Duration::from_secs(6)),
        ServiceReach::Reached
    );
    relay.join().unwrap();
}

#[test]
fn a_relay_that_stays_silent_past_the_wait_is_unconfirmed_not_reached() {
    let (path, relay) = fake_relay(Duration::from_millis(400), false);
    assert_eq!(
        reach_upstream(&path, TOKEN, Duration::from_millis(100)),
        ServiceReach::Unconfirmed
    );
    relay.join().unwrap();
}

#[test]
fn an_absent_bridge_socket_is_refused() {
    let root = scratch();
    assert_eq!(
        reach_upstream(&root.join("absent"), TOKEN, Duration::from_secs(1)),
        ServiceReach::Refused
    );
    std::fs::remove_dir_all(root).unwrap();
}

/// The real guarded relay (the guest's `stream-relay.c`, built for this host)
/// between the probe and a TCP target: its acknowledgement follows the target
/// connect, and a refused connect closes the flow without one.
#[cfg(feature = "native-stream-relay")]
mod real_relay {
    use super::*;
    use std::net::TcpListener;
    use std::process::{Child, Command, Stdio};

    struct Relay {
        child: Child,
        socket: PathBuf,
        root: PathBuf,
    }
    impl Drop for Relay {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn relay(target_port: u16) -> Relay {
        let root = scratch();
        let socket = root.join("bridge");
        let child = Command::new(concat!(env!("OUT_DIR"), "/stream-relay-host"))
            .arg(&socket)
            .args(["127.0.0.1", &target_port.to_string(), "10000"])
            .args(["--reservation", TOKEN])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !socket.exists() {
            assert!(Instant::now() < deadline, "relay did not bind");
            thread::sleep(Duration::from_millis(5));
        }
        Relay {
            child,
            socket,
            root,
        }
    }

    fn free_port() -> u16 {
        TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    #[test]
    fn a_service_not_listening_yet_is_refused_through_the_real_relay() {
        let relay = relay(free_port());
        assert_eq!(
            reach_upstream(&relay.socket, TOKEN, Duration::from_secs(6)),
            ServiceReach::Refused
        );
    }

    #[test]
    fn a_service_that_accepts_and_closes_at_once_is_reached_through_the_real_relay() {
        let service = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = service.local_addr().unwrap().port();
        let accepting = thread::spawn(move || drop(service.accept().unwrap()));
        let relay = relay(port);
        assert_eq!(
            reach_upstream(&relay.socket, TOKEN, Duration::from_secs(6)),
            ServiceReach::Reached
        );
        accepting.join().unwrap();
    }

    #[test]
    fn a_wrong_reservation_is_refused_through_the_real_relay() {
        let service = TcpListener::bind("127.0.0.1:0").unwrap();
        let relay = relay(service.local_addr().unwrap().port());
        assert_eq!(
            reach_upstream(
                &relay.socket,
                "ffffffffffffffffffffffffffffffff",
                Duration::from_secs(6)
            ),
            ServiceReach::Refused
        );
    }
}

#[test]
fn a_full_listen_backlog_does_not_hang_the_probe() {
    let root = scratch();
    let path = root.join("full");
    // Never accepted: fill the backlog so a blocking connect would wait forever.
    let listener = UnixListener::bind(&path).unwrap();
    let mut held = Vec::new();
    while let Ok(stream) = connect_bounded(&path, Instant::now() + Duration::from_millis(10)) {
        held.push(stream);
        assert!(held.len() < 100_000, "backlog never filled");
    }
    let started = Instant::now();
    let reach = reach_upstream(&path, TOKEN, Duration::from_millis(200));
    assert_ne!(reach, ServiceReach::Reached);
    assert!(started.elapsed() < Duration::from_secs(2));
    drop(held);
    drop(listener);
    std::fs::remove_dir_all(root).unwrap();
}

fn entry() -> Entry {
    serde_json::from_value(serde_json::json!({
        "owner": "a".repeat(32), "run": "b".repeat(32), "reservation": TOKEN,
        "slot": 0, "port": 8080, "token": "d".repeat(32),
        "process": {"pid": 4242, "start_micros": 1, "uid": 0, "executable": "/p"},
        "digest": "e".repeat(64), "directory": null
    }))
    .unwrap()
}

#[test]
fn a_publisher_that_dies_during_a_delayed_acknowledgement_is_not_reached() {
    let alive = std::cell::Cell::new(true);
    let observed = std::cell::Cell::new(0);
    let result = observed_reach(
        &entry(),
        |_| {
            observed.set(observed.get() + 1);
            if alive.get() {
                Ok(())
            } else {
                Err(CandidateError::new("publisher_intent", "gone"))
            }
        },
        || {
            // The relay acknowledges late; the host publisher exits meanwhile.
            alive.set(false);
            ServiceReach::Reached
        },
    );
    assert!(result.is_err());
    assert_eq!(observed.get(), 2);
}

#[test]
fn a_live_publisher_and_an_acknowledgement_are_reached() {
    let result = observed_reach(&entry(), |_| Ok(()), || ServiceReach::Reached);
    assert_eq!(result.unwrap(), ServiceReach::Reached);
}

#[test]
fn the_probe_connection_is_close_on_exec() {
    use std::os::fd::AsRawFd;
    let root = scratch();
    let path = root.join("cloexec");
    let _listener = UnixListener::bind(&path).unwrap();
    let stream = connect_bounded(&path, Instant::now() + Duration::from_secs(1)).unwrap();
    // SAFETY: F_GETFD on a descriptor the stream owns.
    let flags = unsafe { libc::fcntl(stream.as_raw_fd(), libc::F_GETFD) };
    assert_ne!(flags & libc::FD_CLOEXEC, 0);
    drop(stream);
    std::fs::remove_dir_all(root).unwrap();
}
