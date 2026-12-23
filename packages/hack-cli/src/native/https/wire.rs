//! One bounded JSON line per operation. An acquire keeps the stream open
//! until release. A timeout or an incomplete reply never authorizes a retry.
use hack_runtime_core::provider::shared_https::{FRAME_LIMIT, Lease, LeaseRequest};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    io::{self, Write},
    os::{fd::AsRawFd, unix::net::UnixStream},
    time::{Duration, Instant},
};

#[derive(Serialize, Deserialize)]
#[serde(
    deny_unknown_fields,
    tag = "operation",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub(super) enum Request {
    Acquire {
        version: u8,
        owner_generation: String,
        lease: LeaseRequest,
    },
    Release {
        version: u8,
        identity: Lease,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Acquired {
    pub version: u8,
    pub ok: bool,
    pub identity: Lease,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Released {
    pub version: u8,
    pub ok: bool,
    pub released: String,
}

pub(super) use crate::process::unix::connect;

pub(super) fn send(
    stream: &mut UnixStream,
    message: &impl Serialize,
    deadline: Instant,
) -> Option<()> {
    let mut buf = serde_json::to_vec(message).ok()?;
    buf.push(b'\n');
    if buf.len() > FRAME_LIMIT {
        return None;
    }
    let mut remaining = buf.as_slice();
    while !remaining.is_empty() {
        stream
            .set_write_timeout(Some(
                deadline
                    .checked_duration_since(Instant::now())?
                    .min(Duration::from_secs(1)),
            ))
            .ok()?;
        let count = stream.write(remaining).ok()?;
        if count == 0 {
            return None;
        }
        remaining = &remaining[count..];
    }
    Some(())
}

// Darwin rejects a new SO_RCVTIMEO on a closed peer even when the final
// packet is buffered. Wait for input or hangup against one absolute
// deadline, then drain without blocking or changing connection state.
pub(super) fn read(
    socket: &impl AsRawFd,
    buf: &mut [u8],
    deadline: Instant,
    active: impl Fn() -> bool,
) -> io::Result<usize> {
    let mut fd = libc::pollfd {
        fd: socket.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    while active() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let ms = remaining.as_millis().clamp(1, 50) as libc::c_int;
        // The socket outlives both calls. Only recv writes to the provided
        // slice and never beyond its current length.
        let ready = unsafe { libc::poll(&mut fd, 1, ms) };
        if ready == 0 {
            continue;
        }
        if ready > 0 {
            let n = unsafe {
                libc::recv(
                    fd.fd,
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                    libc::MSG_DONTWAIT,
                )
            };
            if n >= 0 {
                return Ok(n as usize);
            }
        }
        let err = io::Error::last_os_error();
        if !matches!(
            err.kind(),
            io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
        ) {
            return Err(err);
        }
    }
    Err(io::ErrorKind::TimedOut.into())
}

fn decode<T: DeserializeOwned>(buf: &[u8]) -> Option<T> {
    // The v1 request and both success replies contain only fixed ASCII
    // names, lowercase hex IDs, booleans and the integer 1. Reject noncanonical
    // spellings while accepting object keys in either client's order.
    let body = buf.strip_suffix(b"\n")?;
    if buf.len() > FRAME_LIMIT || body.iter().any(|b| !b.is_ascii_graphic() || *b == b'\\') {
        return None;
    }
    serde_json::from_slice(body).ok()
}

pub(super) fn receive<T: DeserializeOwned>(
    stream: &mut UnixStream,
    deadline: Instant,
    active: impl Fn() -> bool,
) -> Option<T> {
    let mut buf = [0u8; FRAME_LIMIT];
    let mut len = 0;
    while len < buf.len() {
        let n = read(stream, &mut buf[len..], deadline, &active).ok()?;
        if n == 0 {
            return None;
        }
        let end = len + n;
        if buf[len..end].contains(&b'\n') {
            return decode(&buf[..end]);
        }
        len = end;
    }
    None
}

/// An idle held lease has no queued replies. EOF, hangup or unsolicited
/// bytes mean this connection can no longer vouch for route ownership.
pub(super) fn quiet(stream: &UnixStream) -> bool {
    let mut fd = libc::pollfd {
        fd: stream.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    unsafe { libc::poll(&mut fd, 1, 0) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn line() -> String {
        format!(
            "{{\"version\":1,\"operation\":\"acquire\",\"ownerGeneration\":\"{}\",\"lease\":{{\"run\":\"{}\",\"attempt\":\"{}\",\"namespace\":\"{}\",\"planId\":\"{}\"}}}}\n",
            "a".repeat(32),
            "b".repeat(32),
            "c".repeat(32),
            "d".repeat(64),
            "e".repeat(64)
        )
    }
    #[test]
    fn only_one_canonical_typed_request_can_be_delivered() {
        let frame = line();
        assert!(matches!(
            decode(frame.as_bytes()),
            Some(Request::Acquire { version: 1, .. })
        ));
        for rejected in [
            frame.trim_end().into(),
            frame.clone() + &frame,
            frame.replace("1,", "1, "),
            frame.replace("1,", "1.0,"),
            frame.replace("1,", "1,\"version\":1,"),
            frame.replace("attempt", r"\u0061ttempt"),
            frame.replace("planId", "other"),
            frame.replace("1,", "1,\"x\":false,"),
            format!("{}\n", "x".repeat(FRAME_LIMIT)),
        ] {
            assert!(decode::<Request>(rejected.as_bytes()).is_none());
        }
    }
    #[test]
    fn a_final_release_acknowledgement_survives_close_before_read() {
        let (mut client, mut server) = UnixStream::pair().unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let ack = Released {
            version: 1,
            ok: true,
            released: "a".repeat(32),
        };
        send(&mut server, &ack, deadline).unwrap();
        drop(server);
        let reply: Released = receive(&mut client, deadline, || true).unwrap();
        assert_eq!(reply.released, ack.released);
    }

    #[test]
    fn cancellation_partial_frames_and_unsolicited_data_cannot_hold_a_lease() {
        let (mut client, mut server) = UnixStream::pair().unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        assert!(quiet(&server));
        client.write_all(line().trim_end().as_bytes()).unwrap();
        assert!(!quiet(&server));
        assert!(receive::<Request>(&mut server, deadline, || false).is_none());
        client.write_all(b"\n").unwrap();
        assert!(matches!(
            receive(&mut server, deadline, || true),
            Some(Request::Acquire { .. })
        ));
        assert!(quiet(&server));
        client.write_all(b"{").unwrap();
        drop(client);
        assert!(receive::<Request>(&mut server, deadline, || true).is_none());
        assert!(!quiet(&server));
    }
}
