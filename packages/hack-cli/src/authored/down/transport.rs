//! One request on one connection, with a single deadline through EOF.
//! Losing the reply does not tell us whether the foreground owner stopped.
use serde::Deserialize;
use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpStream},
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    version: u8,
    kind: String,
    run: String,
    removed: bool,
}

pub(in crate::authored) struct Budget<'a> {
    pub end: Instant,
    pub signal: &'a AtomicUsize,
}

impl Budget<'_> {
    pub fn remaining(&self) -> Option<Duration> {
        if self.signal.load(Ordering::Relaxed) != 0 {
            return None;
        }
        self.end
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
    }

    pub fn connect(&self, port: u16) -> io::Result<TcpStream> {
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let timeout = self.remaining().ok_or(io::ErrorKind::TimedOut)?;
        TcpStream::connect_timeout(&address, timeout.min(Duration::from_secs(1)))
    }

    /// Both down and restart require a complete authenticated reply and
    /// independent proof that this generation's records were retired.
    pub fn stop_generation(
        &self,
        socket: TcpStream,
        selected: &crate::saved::Selection,
        endpoint: &crate::saved::Endpoint,
    ) -> Option<()> {
        selected.check()?;
        self.request(socket, endpoint.request(), selected.run.as_deref()?)?;
        selected.removed(endpoint)?;
        self.remaining()?;
        Some(())
    }
    fn request(&self, mut socket: TcpStream, data: &[u8], run: &str) -> Option<()> {
        let timeout = self.remaining()?.min(Duration::from_millis(100));
        socket.set_write_timeout(Some(timeout)).ok()?;
        // Configure the read timeout before dispatch. Darwin can reject
        // SO_RCVTIMEO with EINVAL once the peer closes, even when its
        // complete reply and EOF are already buffered for us.
        socket
            .set_read_timeout(Some(self.remaining()?.min(Duration::from_millis(50))))
            .ok()?;
        // Write once, then close our half. Never retry an uncertain write or
        // allow a read timeout to send this request to a different owner.
        self.remaining()?;
        socket.write_all(data).ok()?;
        // A fast owner can already have closed after receiving the line.
        // ENOTCONN says nothing about its buffered reply. Still require both
        // a complete acknowledgement and clean EOF below.
        if let Err(error) = socket.shutdown(Shutdown::Write)
            && error.kind() != io::ErrorKind::NotConnected
        {
            return None;
        }
        let mut buf = [0u8; 513];
        let mut used = 0;
        loop {
            self.remaining()?;
            match socket.read(&mut buf[used..]) {
                Ok(0) => break,
                Ok(n) if used + n <= 512 && buf[used..used + n].is_ascii() => used += n,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::TimedOut
                            | io::ErrorKind::WouldBlock
                            | io::ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                _ => return None,
            }
        }
        self.remaining()?;
        let result: Reply = serde_json::from_slice(&buf[..used]).ok()?;
        (result.version == 1
            && result.kind == "native-authored-stop-result"
            && result.run == run
            && result.removed)
            .then_some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::TcpListener, thread};

    const ACK: &str =
        r#"{"kind":"native-authored-stop-result","version":1,"run":"abc","removed":true}"#;

    fn exchange(reply: &[u8], cancel: bool, wait_for_eof: bool) -> bool {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let signal = AtomicUsize::new(0);
        let budget = Budget {
            end: Instant::now() + Duration::from_secs(3),
            signal: &signal,
        };
        thread::scope(|scope| {
            let client = budget.connect(port).unwrap();
            let server = scope.spawn(|| {
                let (mut connection, _) = listener.accept().unwrap();
                connection
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut request = Vec::new();
                if wait_for_eof {
                    connection.read_to_end(&mut request).unwrap();
                } else {
                    request.resize(5, 0);
                    connection.read_exact(&mut request).unwrap();
                }
                assert_eq!(request, b"once\n");
                if cancel {
                    signal.store(libc::SIGTERM as usize, Ordering::Relaxed);
                }
                let middle = reply.len() / 2;
                let _ = connection.write_all(&reply[..middle]);
                let _ = connection.write_all(&reply[middle..]);
            });
            let result = budget.request(client, b"once\n", "abc").is_some();
            server.join().unwrap();
            listener.set_nonblocking(true).unwrap();
            assert_eq!(
                listener.accept().unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
            result
        })
    }

    #[test]
    fn success_requires_a_complete_matching_result_and_eof_without_replay() {
        assert!(exchange(ACK.as_bytes(), false, true));
        assert!(exchange(ACK.as_bytes(), false, false));
        for invalid in [
            String::new(),
            ACK.replace("abc", "different"),
            ACK.replace("true", "false"),
            ACK.replace("1", "2"),
            ACK.replace('}', r#","unexpected":true}"#),
            format!("{ACK}{ACK}"),
            format!("{ACK}{}", " ".repeat(512)),
        ] {
            assert!(!exchange(invalid.as_bytes(), false, true));
        }
        assert!(!exchange(ACK.as_bytes(), true, true));
    }

    #[test]
    fn a_reader_that_holds_an_acknowledgement_open_cannot_extend_the_budget() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let signal = AtomicUsize::new(0);
        let budget = Budget {
            end: Instant::now() + Duration::from_secs(3),
            signal: &signal,
        };
        let client = budget
            .connect(listener.local_addr().unwrap().port())
            .unwrap();
        let (mut writer, _) = listener.accept().unwrap();
        writer.write_all(ACK.as_bytes()).unwrap();
        let budget = Budget {
            end: Instant::now() + Duration::from_millis(115),
            signal: &signal,
        };
        assert!(budget.request(client, b"command", "abc").is_none());
        assert!(budget.remaining().is_none());
    }
}
