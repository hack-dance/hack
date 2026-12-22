//! Host-clock records for lifecycle, observation and refusal paths.
//! There is no provider subprocess on this path. Record just the operations
//! the CLI performed, all under a single command span.
mod finite;
mod output;

pub(crate) use finite::Finite;
pub(super) use hack_runtime_core::timings::Record;
use hack_runtime_core::timings::{self, Clock, Outcome, Role, TimeSource};
pub(crate) use output::{Destination, Published, Timeline};
use std::sync::Arc;

fn id() -> Option<String> {
    let id = getrandom::u64().ok()?;
    (id != 0).then(|| format!("{id:016x}"))
}

pub(crate) struct Timings {
    clock: Arc<dyn TimeSource>,
    trace: String,
    root: String,
    unix: u64,
    mono: u64,
    records: Vec<Record>,
}
impl Timings {
    pub fn start() -> Option<Self> {
        let clock = timings::host_time();
        let (unix, mono) = clock.sample()?;
        Some(Self {
            clock,
            trace: format!("{}{}", id()?, id()?),
            root: id()?,
            unix: unix / 1000 * 1000,
            mono,
            records: vec![],
        })
    }

    /// Telemetry must neither suppress a mutation nor hide its result.
    pub(crate) fn observe<T>(
        &mut self,
        step: &'static str,
        operation: impl FnOnce() -> Option<T>,
    ) -> Option<T> {
        let at = self.clock.sample();
        let value = operation();
        if let Some((_, start)) = at {
            let outcome = if value.is_some() {
                Outcome::Ok
            } else {
                Outcome::Error
            };
            let _ = self.child(step, start, outcome);
        }
        value
    }

    pub fn measure<T>(
        &mut self,
        step: &'static str,
        operation: impl FnOnce() -> Option<T>,
    ) -> Option<T> {
        let (_, start) = self.clock.sample()?;
        let result = operation()?;
        self.child(step, start, Outcome::Ok)?;
        Some(result)
    }

    fn child(&mut self, step: &'static str, start: u64, outcome: Outcome) -> Option<()> {
        let span = id()?;
        if span == self.root || self.records.iter().any(|r| r.span == span) {
            return None;
        }
        self.record(span, step, start, outcome)
    }

    fn record(
        &mut self,
        span: String,
        step: &'static str,
        start: u64,
        outcome: Outcome,
    ) -> Option<()> {
        let record = Record {
            schema: timings::SCHEMA.into(),
            trace: self.trace.clone(),
            parent: (span != self.root).then(|| self.root.clone()),
            span,
            proc: Role::Cli,
            clock: Clock::Host,
            origin_unix_us: self.unix,
            origin_mono_us: self.mono,
            step: step.into(),
            start_us: start.checked_sub(self.mono)?,
            dur_us: self.clock.sample()?.1.checked_sub(start)?,
            outcome,
            cached: None,
            code: None,
            attrs: Default::default(),
        };
        record.valid().then_some(())?;
        self.records.push(record);
        Some(())
    }

    pub fn complete(mut self, failed: bool) -> Option<Vec<Record>> {
        let outcome = if failed { Outcome::Error } else { Outcome::Ok };
        self.record(self.root.clone(), "command.total", self.mono, outcome)?;
        Some(self.records)
    }
}
