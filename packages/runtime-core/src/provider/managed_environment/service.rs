//! One service's private input for an authored foreground command.
//! The finite owner and terminal helper consume the same checked v1
//! payload. It is never a command argument, environment variable or log.
use super::*;
use std::{os::unix::net::UnixStream, sync::atomic::AtomicUsize};

/// The 35 second requester lease wait, the owner's 30 second budget and
/// 10 seconds of transport margin. Matches the authored command launcher.
const LIFETIME_SECONDS: u64 = 75;

/// Kept opaque to callers, including when preparation fails. The finite
/// client spends the original deadline while waiting for the lease.
pub struct ServiceInput {
    bytes: Zeroizing<Vec<u8>>,
    started: Instant,
}

impl ServiceInput {
    /// Consume one destination-keyed map. Drop the source even when a
    /// bound fails. A service with no values uses the empty wire instead.
    pub fn prepare(
        review: &str,
        run: &str,
        service: &str,
        values: BTreeMap<String, String>,
    ) -> Result<Self, CandidateError> {
        #[derive(Serialize)]
        struct Request<'a> {
            version: u8,
            plan: &'a str,
            run: &'a str,
            lifetime_seconds: u64,
            services: BTreeMap<&'a str, &'a BTreeMap<String, String>>,
        }
        let values = ServiceValues(values);
        if values.0.is_empty() || !cfg!(feature = "environment-launcher") {
            return Err(refused());
        }
        let started = Instant::now();
        let bytes = bounded_document(&Request {
            version: 1,
            plan: review,
            run,
            lifetime_seconds: LIFETIME_SECONDS,
            services: BTreeMap::from([(service, &values.0)]),
        })?;
        let input = Self { bytes, started };
        input.open(review, run, service)?;
        Ok(input)
    }

    /// Use the same private input validation as the runtime service.
    /// In particular no other service and no file member may cross it.
    pub(in crate::provider) fn open(
        &self,
        review: &str,
        run: &str,
        service: &str,
    ) -> Result<Managed, CandidateError> {
        let input = receive_service_exec_bytes(&self.bytes, review, run, self.started)?;
        if input.values().len() != 1 || input.values().get(service).is_none_or(BTreeMap::is_empty) {
            return Err(refused());
        }
        Ok(input)
    }

    /// The helper must already be reading fd 3. A valid message can be
    /// larger than a socket buffer. One bounded write owns both the length
    /// and the body. On error discard the connection without retrying.
    pub fn send_interactive(
        &self,
        socket: &mut UnixStream,
        review: &str,
        run: &str,
        service: &str,
        cancel: &AtomicUsize,
    ) -> Result<(), CandidateError> {
        let input = self.open(review, run, service)?;
        let by = input
            .deadline()
            .min(Instant::now() + TERMINAL_INPUT_TIMEOUT);
        crate::service::frame::write_cancellable_by(
            socket,
            &self.bytes,
            MAX_INPUT_BYTES,
            by,
            cancel,
        )
        .map_err(|_| refused())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_or_invalid_input_cannot_become_an_empty_delivery() {
        let plan = "a".repeat(64);
        let run = "b".repeat(32);
        let create = |values| ServiceInput::prepare(&plan, &run, "web", values);
        assert!(create(BTreeMap::new()).is_err());
        for (key, value) in [
            ("A", "\0".to_owned()),
            ("x=y", "value".into()),
            ("A", "\n".repeat(17_000)),
        ] {
            assert!(create(BTreeMap::from([(key.into(), value)])).is_err());
        }
        assert_eq!(
            create(BTreeMap::from([("A".into(), "value".into())])).is_ok(),
            cfg!(feature = "environment-launcher")
        );
    }

    #[cfg(feature = "environment-launcher")]
    fn small_socket() -> (UnixStream, UnixStream) {
        use std::os::fd::AsRawFd;
        let (writer, reader) = UnixStream::pair().unwrap();
        let size: libc::c_int = 4096;
        // SAFETY: both live sockets and the size value outlive each call.
        for (socket, option) in [(&writer, libc::SO_SNDBUF), (&reader, libc::SO_RCVBUF)] {
            let result = unsafe {
                libc::setsockopt(
                    socket.as_raw_fd(),
                    libc::SOL_SOCKET,
                    option,
                    std::ptr::from_ref(&size).cast(),
                    std::mem::size_of_val(&size) as _,
                )
            };
            assert_eq!(result, 0);
        }
        writer.set_nonblocking(true).unwrap();
        reader
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        (writer, reader)
    }

    #[test]
    #[cfg(feature = "environment-launcher")]
    fn cancelled_terminal_frame_never_resumes_when_the_reader_drains() {
        use std::{io::Read, sync::atomic::Ordering};
        let plan = "a".repeat(64);
        let run = "b".repeat(32);
        let values = BTreeMap::from([("A".into(), "x".repeat(32_700))]);
        let input = ServiceInput::prepare(&plan, &run, "web", values).unwrap();
        let (mut writer, mut reader) = small_socket();
        let cancel = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            let flag = &cancel;
            let send =
                scope.spawn(move || input.send_interactive(&mut writer, &plan, &run, "web", flag));
            let mut header = [0; 4];
            reader.read_exact(&mut header).unwrap();
            let length = u32::from_be_bytes(header) as usize;
            cancel.store(130, Ordering::Relaxed);
            // The writer must stop without waiting for the reader to make room.
            let until = Instant::now() + Duration::from_secs(1);
            while !send.is_finished() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            let prompt = send.is_finished();
            let mut received = Vec::new();
            reader.read_to_end(&mut received).unwrap();
            assert!(send.join().unwrap().is_err());
            assert!(prompt);
            assert!(received.len() < length);
        });
    }

    #[test]
    #[cfg(feature = "environment-launcher")]
    fn terminal_frame_larger_than_a_socket_buffer_is_delivered_once() {
        use std::io::Read;
        let plan = "a".repeat(64);
        let run = "b".repeat(32);
        let values = BTreeMap::from([("A".into(), "x".repeat(32_700))]);
        let input = ServiceInput::prepare(&plan, &run, "web", values).unwrap();
        let (mut writer, mut reader) = small_socket();
        let consumer = std::thread::spawn(move || {
            // A slow spawn can exceed the ordinary two-second RPC deadline.
            std::thread::sleep(Duration::from_millis(2150));
            let mut received = Vec::new();
            reader.read_to_end(&mut received).unwrap();
            received
        });
        input
            .send_interactive(&mut writer, &plan, &run, "web", &AtomicUsize::new(0))
            .unwrap();
        drop(writer);
        let received = consumer.join().unwrap();
        assert_eq!(received.len(), input.bytes.len() + 4);
        assert_eq!(received[..4], (input.bytes.len() as u32).to_be_bytes());
        assert!(received[4..] == *input.bytes);
        let (mut closed, peer) = UnixStream::pair().unwrap();
        drop(peer);
        assert!(
            input
                .send_interactive(&mut closed, &plan, &run, "web", &AtomicUsize::new(0))
                .is_err()
        );
    }

    #[test]
    #[cfg(feature = "environment-launcher")]
    fn finite_and_terminal_clients_accept_only_the_bound_service_and_lifetime() {
        use std::io::Read;
        let plan = "a".repeat(64);
        let run = "b".repeat(32);
        let values = BTreeMap::from([("A".into(), "value".into())]);
        let mut input = ServiceInput::prepare(&plan, &run, "web", values.clone()).unwrap();
        let (mut writer, mut reader) = UnixStream::pair().unwrap();
        for (review, id, name) in [
            ("other", &*run, "web"),
            (&*plan, "other", "web"),
            (&*plan, &*run, "peer"),
        ] {
            assert!(input.open(review, id, name).is_err());
            assert!(
                input
                    .send_interactive(&mut writer, review, id, name, &AtomicUsize::new(0))
                    .is_err()
            );
        }
        let managed = input.open(&plan, &run, "web").unwrap();
        assert_eq!(managed.deadline(), input.started + Duration::from_secs(75));
        let forwarded = managed.forward(&plan, &run).unwrap();
        assert!(receive_forwarded_for_one_off(&forwarded, &plan, &run, "peer").is_err());
        let one_off = receive_forwarded_for_one_off(&forwarded, &plan, &run, "web").unwrap();
        assert_eq!(one_off.values()["web"], values);
        assert_eq!(
            receive_forwarded(&forwarded, &plan, &run).unwrap().values(),
            one_off.values()
        );
        input
            .send_interactive(&mut writer, &plan, &run, "web", &AtomicUsize::new(0))
            .unwrap();
        input.started = Instant::now() - Duration::from_secs(76);
        assert!(input.open(&plan, &run, "web").is_err());
        assert!(
            input
                .send_interactive(&mut writer, &plan, &run, "web", &AtomicUsize::new(0))
                .is_err()
        );
        drop(writer);
        let mut frame = Vec::new();
        reader.read_to_end(&mut frame).unwrap();
        assert_eq!(frame[..4], (input.bytes.len() as u32).to_be_bytes());
        assert_eq!(frame[4..], *input.bytes);
    }
}
