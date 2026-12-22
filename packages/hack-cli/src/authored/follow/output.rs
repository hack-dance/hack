//! The transport may be idle or its consumer may be paused. Output belongs to
//! the reader thread. The process entry point can still notice a closed pipe
//! or a signal and return without acquiring a blocked stdio lock.
use super::{Follow, lines::Line};
use crate::output::now;
use hack_runtime_core::CandidateError;
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{self, Write},
    os::{fd::AsFd, unix::fs::FileTypeExt},
    process::ExitCode,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

pub(super) struct Output {
    pub opts: Follow,
    destination: File,
    ended: Mutex<bool>,
    diagnostic: File,
    signal: Arc<AtomicUsize>,
    pipe: bool,
}

impl Output {
    pub fn new(opts: Follow, signal: Arc<AtomicUsize>) -> io::Result<Self> {
        Self::with_streams(
            opts,
            signal,
            File::from(io::stdout().as_fd().try_clone_to_owned()?),
            File::from(io::stderr().as_fd().try_clone_to_owned()?),
        )
    }

    fn with_streams(
        opts: Follow,
        signal: Arc<AtomicUsize>,
        out: File,
        diagnostic: File,
    ) -> io::Result<Self> {
        let kind = out.metadata()?.file_type();
        Ok(Self {
            opts,
            destination: out,
            ended: Mutex::new(false),
            diagnostic,
            signal,
            pipe: kind.is_fifo() || kind.is_socket(),
        })
    }

    pub fn closed(&self) -> bool {
        self.pipe && crate::output::stream::closed(&self.destination)
    }

    fn write(&self, data: &[u8], final_event: bool, ending: bool) -> io::Result<()> {
        let mut ended = self.ended.lock().map_err(|_| io::ErrorKind::BrokenPipe)?;
        if !final_event && self.signal.load(Ordering::Relaxed) != 0 {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if *ended {
            return Ok(());
        }
        *ended = ending;
        (&self.destination).write_all(data)
    }

    fn event(&self, mut event: Value, final_event: bool) -> io::Result<()> {
        if !self.opts.json {
            return Ok(());
        }
        event["backend"] = "native".into();
        if let Some(branch) = self.opts.branch.as_deref().filter(|v| !v.is_empty())
            && event["type"] != "notice"
        {
            event["branch"] = branch.into();
        }
        if event.get("ts").is_none() {
            event["ts"] = now().into();
        }
        let mut bytes = serde_json::to_vec(&event)?;
        bytes.push(b'\n');
        self.write(&bytes, final_event, event["type"] == "end")
    }

    pub fn start(&self) -> io::Result<()> {
        let mut head = json!({"schema":"hack.logs.v1","type":"start","services":[self.opts.service],"follow":true});
        if let Some(since) = &self.opts.since_text {
            head["since"] = since.as_str().into();
        }
        self.event(head, false)
    }

    pub fn line(&self, stream: &str, line: Line) -> io::Result<()> {
        if self.opts.json {
            let entry = line.entry(&self.opts.service, stream);
            let stamp = entry["timestamp"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(now);
            return self.event(json!({"type":"log","ts":stamp,"entry":entry}), false);
        }
        let mut text = String::new();
        if self.opts.timestamps
            && let Some(stamp) = line.timestamp
        {
            text.push_str(&stamp);
            text.push(' ');
        }
        text.push_str(&line.text);
        text.push('\n');
        self.write(text.as_bytes(), false, false)
    }

    pub fn restarted(&self) -> io::Result<()> {
        let message = format!(
            "Service {} restarted; following the new container.",
            self.opts.service
        );
        if self.opts.json {
            self.event(
                json!({"type":"notice","reason":"native_log_restarted","message":message}),
                false,
            )
        } else {
            writeln!(&self.diagnostic, "{message}")
        }
    }

    pub fn stopped(&self) -> io::Result<ExitCode> {
        writeln!(&self.diagnostic, "Service {} stopped.", self.opts.service)?;
        self.event(
            json!({"type":"end","reason":"native_log_service_stopped"}),
            false,
        )?;
        Ok(ExitCode::SUCCESS)
    }

    pub fn failure(&self, error: &CandidateError) -> io::Result<ExitCode> {
        let code = error.code;
        let mut message = if code == "native_log_stopped_idle" {
            "Native logs ended after the stopped service was idle for five seconds without stream EOF (native_log_stopped_idle); the final tail may be incomplete.".to_string()
        } else {
            format!("Native logs failed ({code}); no cleanup was inferred.")
        };
        let mut event = json!({"type":"end","reason":code});
        if let Some(phase) = error.log_phase {
            let phase = serde_json::to_value(phase)?;
            message.push_str(&format!(" Phase: {}.", phase.as_str().unwrap_or_default()));
            event["phase"] = phase;
        }
        // The provider distinguishes literal messages from interpolated
        // diagnostics. Runtime paths and stream bytes must stay private.
        if error.message_fixed && error.log_phase.is_some() {
            message.push_str(&format!(" Runtime: {}", error.message));
            event["message"] = error.message.as_str().into();
        }
        self.event(event, false)?;
        writeln!(&self.diagnostic, "{message}")?;
        Ok(ExitCode::FAILURE)
    }

    pub fn interrupt(self: &Arc<Self>, signal: usize) -> ExitCode {
        let code = 128 + signal as u8;
        // At most one end record. A write behind a paused pager or a stuck
        // reader must not prevent process exit.
        if self.opts.json {
            let target = Arc::clone(self);
            let (done, wait) = mpsc::sync_channel(1);
            let _ = thread::Builder::new()
                .name("log-end".into())
                .spawn(move || {
                    let _ =
                        target.event(json!({"type":"end","reason":format!("exit:{code}")}), true);
                    let _ = done.send(());
                });
            let _ = wait.recv_timeout(Duration::from_millis(100));
        }
        ExitCode::from(code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{PipeReader, Read, pipe};

    fn with_pipes() -> (Arc<Output>, PipeReader, PipeReader) {
        let (stdout, writer) = pipe().unwrap();
        let (stderr, diagnostic) = pipe().unwrap();
        let opts = Follow {
            service: "web".into(),
            branch: Some("feature".into()),
            tail: 2,
            since: None,
            since_text: None,
            timestamps: false,
            json: true,
        };
        let output = Output::with_streams(
            opts,
            Default::default(),
            std::os::fd::OwnedFd::from(writer).into(),
            std::os::fd::OwnedFd::from(diagnostic).into(),
        )
        .unwrap();
        (Arc::new(output), stdout, stderr)
    }

    fn drain(mut reader: PipeReader) -> String {
        let mut text = String::new();
        reader.read_to_string(&mut text).unwrap();
        text
    }

    #[test]
    fn structured_failure_is_terminal_and_private_detail_never_reaches_either_stream() {
        let (out, stdout, stderr) = with_pipes();
        out.start().unwrap();
        out.line(
            "stderr",
            Line {
                text: "a \"quoted\" message\nwith another line".into(),
                timestamp: None,
                truncated: false,
                partial: true,
            },
        )
        .unwrap();
        out.restarted().unwrap();
        let error = CandidateError::new(
            "native_log_selection_changed",
            format!("diagnostic {}", "private-sentinel"),
        );
        assert_eq!(out.failure(&error).unwrap(), ExitCode::FAILURE);
        // Shutdown can race a final reply. Do not emit two end records.
        out.signal.store(libc::SIGTERM as usize, Ordering::Relaxed);
        assert_eq!(out.interrupt(libc::SIGTERM as usize), ExitCode::from(143));
        drop(out);
        let data = drain(stdout);
        let errors = drain(stderr);
        assert!(!data.contains("private-sentinel") && !errors.contains("private-sentinel"));
        assert!(errors.contains("native_log_selection_changed"));
        let events: Vec<Value> = data
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        assert_eq!(events.len(), 4);
        assert!(events.iter().all(|event| event["backend"] == "native"));
        assert_eq!(events[0]["schema"], "hack.logs.v1");
        assert_eq!(events[0]["services"], json!(["web"]));
        assert_eq!(events[1]["type"], "log");
        assert_eq!(events[1]["branch"], "feature");
        assert_eq!(events[2]["reason"], "native_log_restarted");
        assert!(events[2].get("branch").is_none());
        assert_eq!(events[3]["type"], "end");
        assert_eq!(events[3]["reason"], "native_log_selection_changed");
    }

    #[test]
    fn an_idle_consumer_can_disconnect_without_waiting_for_a_log_line() {
        let (out, stdout, _) = with_pipes();
        assert!(!out.closed());
        drop(stdout);
        assert_consumer_closed(&out);
    }

    fn assert_consumer_closed(out: &Output) {
        // A concurrent test may be between fork and exec with an inherited
        // CLOEXEC reader. Bound the wait without ever sending a probe.
        let end = std::time::Instant::now() + Duration::from_secs(1);
        while !out.closed() {
            assert!(std::time::Instant::now() < end, "missing reader EOF");
            thread::yield_now();
        }
    }

    #[test]
    fn a_paused_socket_is_live_until_the_reader_closes() {
        use std::os::{fd::OwnedFd, unix::net::UnixStream};
        let (mut out, _, _) = with_pipes();
        let (reader, mut writer) = UnixStream::pair().unwrap();
        writer.set_nonblocking(true).unwrap();
        loop {
            match writer.write(&[1; 8192]) {
                Ok(0) => panic!("socket made no progress"),
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => panic!("{error}"),
            }
        }
        Arc::get_mut(&mut out).unwrap().destination = OwnedFd::from(writer).into();
        assert!(!out.closed());
        drop(reader);
        assert_consumer_closed(&out);
    }

    #[test]
    fn interrupt_takes_priority_over_late_messages_and_preserves_the_signal() {
        let (out, stdout, stderr) = with_pipes();
        out.signal.store(libc::SIGHUP as usize, Ordering::Relaxed);
        assert_eq!(out.interrupt(libc::SIGHUP as usize), ExitCode::from(129));
        assert_eq!(
            out.restarted().unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
        drop(out);
        let event = serde_json::from_str::<Value>(&drain(stdout)).unwrap();
        assert_eq!(event["type"], "end");
        assert_eq!(event["reason"], "exit:129");
        assert!(drain(stderr).is_empty());
    }
}
