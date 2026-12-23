//! Only the verified successor of a lost writer may advance its journal.
//! Bytes with unknown redaction state must never be announced to a reader.
use super::{
    Journal, files,
    format::{Event, FRAME, Offsets, millis},
    identity::{Child, Ownership},
    writer::{Writer, full},
};
use crate::{inputs, process::interrupted_exit};
use std::{
    io,
    os::unix::fs::FileExt,
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

pub(super) const CAPTURE: u64 = 8 * 1024 * 1024;
pub(super) const RANGES: usize = 65536;

pub(super) fn now() -> i64 {
    (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64
}

pub(super) use hack_lifecycle_supervisor::mask::utf8_boundary;

impl Journal {
    pub(super) fn needs_scrub(&self) -> bool {
        self.meta.capture == "full" && self.meta.redaction.values > 0
    }

    pub(super) fn truncate_unverified(
        &self,
        writer: &mut Writer<'_>,
        events: &[Event],
    ) -> io::Result<bool> {
        let offsets = Offsets::collect(events.iter());
        let cut = self.scrub(events, true)? || !inputs::absent(&self.path.join("output-cut"));
        if cut
            && !events.iter().any(|e| {
                e.kind == "command.output_truncated" && e.field("reason") == "redaction_unavailable"
            })
            && let Err(error) = writer.write(
                "command.output_truncated",
                [
                    ("reason".into(), "redaction_unavailable".into()),
                    ("capturedBytes".into(), offsets.captured_bytes.into()),
                    ("limitBytes".into(), CAPTURE.into()),
                ]
                .into(),
            )
            && !full(&error)
        {
            return Err(error);
        }
        Ok(cut || offsets.truncated)
    }

    fn tail(&self, writer: &mut Writer<'_>, events: &[Event], finished: bool) -> io::Result<bool> {
        let offsets = Offsets::collect(events.iter());
        if offsets.truncated || self.meta.capture != "full" {
            return Ok(offsets.truncated);
        }
        let mut count = events.iter().filter(|e| e.range().is_some()).count();
        let mut used = offsets.captured_bytes;
        let mut bytes = vec![0; FRAME];
        for (stream, mut pos) in [
            ("stdout", offsets.stdout_bytes),
            ("stderr", offsets.stderr_bytes),
        ] {
            let Ok(file) = files::open(&self.dir, stream, libc::O_RDONLY) else {
                continue;
            };
            let end = file.metadata()?.len();
            while pos < end {
                let size = (end - pos)
                    .min(FRAME as u64)
                    .min(CAPTURE.saturating_sub(used)) as usize;
                file.read_exact_at(&mut bytes[..size], pos)?;
                let len = if finished && pos + size as u64 == end {
                    size
                } else {
                    utf8_boundary(&bytes[..size])
                };
                if count >= RANGES || len == 0 && end - pos > CAPTURE.saturating_sub(used) {
                    writer.write(
                        "command.output_truncated",
                        [
                            ("capturedBytes".into(), used.into()),
                            ("limitBytes".into(), CAPTURE.into()),
                        ]
                        .into(),
                    )?;
                    return Ok(true);
                }
                if len == 0 {
                    break;
                }
                writer.write(
                    "command.output",
                    [
                        ("stream".into(), stream.into()),
                        ("offset".into(), pos.into()),
                        ("length".into(), len.into()),
                        ("unsupervised".into(), true.into()),
                    ]
                    .into(),
                )?;
                count += 1;
                pos += len as u64;
                used += len as u64;
            }
        }
        Ok(false)
    }

    pub(super) fn elapsed(&self) -> i64 {
        now()
            .saturating_sub(millis(&self.meta.accepted_at).unwrap_or_else(now))
            .max(0)
    }

    pub(super) fn recovery_lock(&self, signal: &AtomicUsize) -> io::Result<std::fs::File> {
        let start = Instant::now();
        loop {
            if interrupted_exit(signal).is_some() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            match self.locked() {
                Err(error)
                    if error.kind() == io::ErrorKind::WouldBlock
                        && start.elapsed() < Duration::from_secs(10) =>
                {
                    std::thread::sleep(Duration::from_millis(50))
                }
                result => return result,
            }
        }
    }

    pub(super) fn refresh(&self, signal: &AtomicUsize) -> io::Result<(Vec<Event>, Ownership)> {
        self.recover(signal, false)
    }
    pub(super) fn for_admission(&self, signal: &AtomicUsize) -> io::Result<Vec<Event>> {
        self.recover(signal, true).map(|r| r.0)
    }
    fn recover(&self, signal: &AtomicUsize, enforce: bool) -> io::Result<(Vec<Event>, Ownership)> {
        let events = self.events()?;
        let status = self.ownership(&events, now(), signal)?;
        if !matches!(status, Ownership::OwnerLost { .. }) {
            return Ok((events, status));
        }
        let _lock = self.recovery_lock(signal)?;
        let events = self.events()?;
        let status = self.ownership(&events, now(), signal)?;
        let Ownership::OwnerLost { reason, child } = status else {
            return Ok((events, status));
        };
        let events = self.reconcile()?;
        if events.iter().any(Event::ended) {
            if self.needs_scrub() {
                self.scrub(&events, false)?;
            }
            return Ok((events, Ownership::Ended));
        }
        let mut writer = Writer::new(self, &events)?;
        // Only a new admission may enforce a lost supervisor's timeout.
        // Passive reads and retention sweeps must never signal a process.
        let overdue = enforce && child == Child::Alive && self.elapsed() >= self.meta.timeout_ms;
        let gone = child == Child::Gone || overdue && self.stop_overdue(signal)?;
        let outcome = if overdue { "timed_out" } else { "unknown" };
        let reason = if overdue { "orphan_timeout" } else { reason };
        let truncated = if self.needs_scrub() {
            self.truncate_unverified(&mut writer, &events)?
        } else {
            match self.tail(&mut writer, &events, gone) {
                Err(error) if full(&error) => true,
                other => other?,
            }
        };
        if !gone {
            return Ok((self.events()?, status));
        }
        let launched =
            self.child().flatten().is_some() || !inputs::absent(&self.path.join("spawning.json"));
        writer.write(
            "command.ended",
            [
                ("outcome".into(), outcome.into()),
                ("reason".into(), reason.into()),
                ("exitCode".into(), serde_json::Value::Null),
                ("signal".into(), serde_json::Value::Null),
                ("durationMs".into(), self.elapsed().into()),
                ("truncated".into(), truncated.into()),
                (
                    "suppressed".into(),
                    (self.meta.capture == "metadata").into(),
                ),
                (
                    "containerProcess".into(),
                    if launched {
                        "not_confirmed"
                    } else {
                        "not_applicable"
                    }
                    .into(),
                ),
            ]
            .into(),
        )?;
        Ok((self.events()?, Ownership::Ended))
    }
}
