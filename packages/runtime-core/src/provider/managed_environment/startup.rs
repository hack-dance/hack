//! The native graph launcher accepts one bounded JSON document followed by
//! EOF. This is different from the length-prefixed terminal protocol.
use super::*;
use std::{os::unix::net::UnixStream, sync::atomic::AtomicUsize};

/// Own the private document until the selected child is ready to read it.
/// Sending consumes the input even on cancellation or a partial write.
pub struct StartupInput {
    bytes: Zeroizing<Vec<u8>>,
    deadline: Instant,
}
impl StartupInput {
    pub fn prepare(
        review: &str,
        run: &str,
        deadline: Instant,
        values: Values,
    ) -> Result<Option<Self>, CandidateError> {
        #[derive(Serialize)]
        struct Payload<'a> {
            version: u8,
            kind: &'static str,
            review: &'a str,
            run: &'a str,
            lifetime_seconds: u64,
            services: BTreeMap<&'a str, &'a BTreeMap<String, String>>,
        }
        let values: BTreeMap<_, _> = values
            .into_iter()
            .map(|(name, values)| (name, ServiceValues(values)))
            .collect();
        let services: BTreeMap<_, _> = values
            .iter()
            .filter(|(_, v)| !v.0.is_empty())
            .map(|(name, v)| (name.as_str(), &v.0))
            .collect();
        if services.is_empty() {
            return Ok(None);
        }
        if !cfg!(feature = "environment-launcher") {
            return Err(refused());
        }
        let started = Instant::now();
        let bytes = bounded_document(&Payload {
            version: 2,
            kind: "native-graph-environment",
            review,
            run,
            lifetime_seconds: deadline.saturating_duration_since(started).as_secs(),
            services,
        })?;
        let checked = parse_native(&bytes, review, run, started)?;
        Ok(Some(Self {
            bytes,
            deadline: checked.deadline().min(deadline),
        }))
    }

    pub fn send(self, mut writer: UnixStream, cancel: &AtomicUsize) -> Result<(), CandidateError> {
        let by = self.deadline.min(Instant::now() + TERMINAL_INPUT_TIMEOUT);
        crate::service::frame::write_document_by(&mut writer, &self.bytes, by, cancel)
            .map_err(|_| refused())?;
        writer
            .shutdown(std::net::Shutdown::Write)
            .map_err(|_| refused())
    }
}

#[cfg(all(test, feature = "environment-launcher"))]
mod tests {
    use super::*;
    use std::{io::Read, thread};
    fn data() -> Values {
        BTreeMap::from([
            (
                "web".into(),
                BTreeMap::from([("SOURCE".into(), "v".repeat(12000))]),
            ),
            ("empty".into(), BTreeMap::new()),
        ])
    }
    #[test]
    fn receives_eof_without_a_length_prefix_and_ignores_empty_workloads() {
        let review = "a".repeat(64);
        let run = "b".repeat(32);
        let input = StartupInput::prepare(
            &review,
            &run,
            Instant::now() + Duration::from_secs(27),
            data(),
        )
        .unwrap()
        .unwrap();
        let (writer, reader) = UnixStream::pair().unwrap();
        let send = thread::spawn(move || input.send(writer, &AtomicUsize::new(0)));
        let got = receive_native(reader.into(), &review, &run).unwrap();
        send.join().unwrap().unwrap();
        assert_eq!(got.values().len(), 1);
        assert_eq!(got.values()["web"]["SOURCE"].len(), 12000);
    }
    #[test]
    fn expired_or_cancelled_launch_cannot_partially_deliver() {
        let review = "a".repeat(64);
        let run = "b".repeat(32);
        assert!(StartupInput::prepare(&review, &run, Instant::now(), data()).is_err());
        let by = Instant::now() + Duration::from_secs(10);
        assert!(
            StartupInput::prepare(&review, &run, by, Values::new())
                .unwrap()
                .is_none()
        );
        let input = StartupInput::prepare(&review, &run, by, data())
            .unwrap()
            .unwrap();
        let (writer, mut reader) = UnixStream::pair().unwrap();
        assert!(input.send(writer, &AtomicUsize::new(1)).is_err());
        assert_eq!(reader.read(&mut [0; 1]).unwrap(), 0);
    }
}
