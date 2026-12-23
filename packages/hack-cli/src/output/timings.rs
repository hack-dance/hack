//! Numeric phase timings for direct project listings. Count the streamed
//! document, including its final newline, without buffering a second copy.
use super::{Envelope, stream, write_json};
use indexmap::IndexMap;
use std::{
    cell::RefCell,
    io::{self, Write},
    process::ExitCode,
    sync::atomic::AtomicUsize,
    time::Instant,
};

pub(crate) struct Timings {
    pub(crate) inspected: std::cell::Cell<(usize, usize)>,
    start: Option<Instant>,
    phases: RefCell<IndexMap<&'static str, f64>>,
}
impl Timings {
    pub(crate) fn phases(&self) -> serde_json::Value {
        serde_json::json!(self.phases)
    }
    pub fn new(enabled: bool) -> Self {
        Self {
            inspected: Default::default(),
            start: enabled.then(Instant::now),
            phases: Default::default(),
        }
    }

    pub fn measure<T>(&self, name: &'static str, action: impl FnOnce() -> T) -> T {
        if self.start.is_none() {
            return action();
        }
        let start = Instant::now();
        let result = action();
        *self.phases.borrow_mut().entry(name).or_default() +=
            start.elapsed().as_secs_f64() * 1000.0;
        result
    }

    pub fn send(
        &self,
        data: impl serde::Serialize,
        envelope: bool,
        signal: &AtomicUsize,
    ) -> io::Result<ExitCode> {
        self.send_profile(data, envelope, None, signal)
    }

    pub fn send_cached(
        &self,
        data: serde_json::Value,
        profile: serde_json::Value,
        signal: &AtomicUsize,
    ) -> io::Result<ExitCode> {
        self.send_profile(data, false, Some(profile), signal)
    }

    fn send_profile(
        &self,
        data: impl serde::Serialize,
        envelope: bool,
        daemon: Option<serde_json::Value>,
        signal: &AtomicUsize,
    ) -> io::Result<ExitCode> {
        let Some(start) = self.start else {
            return if envelope {
                stream::result(data, signal)
            } else {
                stream::json(data, signal)
            };
        };
        let mut bytes = 0;
        let status = self.measure("json_serialization_ms", || {
            stream::write(signal, |out| {
                let sink = Count {
                    bytes: &mut bytes,
                    out,
                };
                if envelope {
                    write_json(sink, Envelope { ok: true, data })
                } else {
                    write_json(sink, data)
                }
            })
        })?;
        if status != ExitCode::SUCCESS {
            return Ok(status);
        }
        let report = serde_json::json!({
            "source": if daemon.is_some(){"daemon"}else{"direct"},
            "elapsed_ms":start.elapsed().as_secs_f64()*1000.0,
            "phases_ms":self.phases,
            "response_bytes":bytes,
            "daemon":daemon
        });
        stream::line(io::stderr(), &report.to_string(), signal)
    }
}
struct Count<'a> {
    out: &'a mut dyn Write,
    bytes: &'a mut usize,
}
impl Write for Count<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let n = self.out.write(data)?;
        *self.bytes += n;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}
