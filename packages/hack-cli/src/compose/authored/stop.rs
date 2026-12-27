//! A stop is a single journaled action. A return code alone cannot retire
//! the saved owner. Require two empty inventories, with the same client,
//! daemon and private receipt, before completing or forgetting the stop.
mod bound;
use super::{
    Client, Engine, Error, Result, compose, hooks,
    inventory::{self, Purpose},
    routes,
};
use crate::{
    cli::Invocation,
    compose::lifecycle::events,
    output::{
        self,
        stream::{self, Writer},
    },
    process::{Kind, Task, interrupted_exit},
    project::Project,
    saved::compose::{Generation, HookPhase, Mutation, Snapshot, State},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io,
    process::{Command, ExitCode},
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

pub(super) fn timeout() -> Option<Duration> {
    budget("HACK_COMPOSE_STARTUP_TIMEOUT_MS", 90, 3_600_000)
}
pub(super) fn budget(name: &str, default_secs: u64, max_ms: u64) -> Option<Duration> {
    let Some(value) = std::env::var_os(name) else {
        return Some(Duration::from_secs(default_secs));
    };
    let text = value.to_str()?;
    if !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let ms = text.parse::<u64>().ok()?;
    (1000..=max_ms)
        .contains(&ms)
        .then(|| Duration::from_millis(ms))
}

pub(crate) fn down(
    cmd: &Invocation,
    project: &Project,
    snapshot: &Snapshot,
    signal: &AtomicUsize,
    current: impl Fn() -> bool,
) -> (io::Result<ExitCode>, Option<&'static str>) {
    let started = Instant::now();
    let outcome = (|| {
        let State::Generation(g) = &snapshot.state else {
            return Err(Error::State);
        };
        if cmd.flag("remove-data") && g.volumes.names().next().is_some() {
            return Err(Error::State);
        }
        if let Some(op) = &g.pending
            && !cmd.flag("recover")
            && !g.current
        {
            return Err(Error::Prior(op.clone()));
        }
        if !current() {
            return Err(Error::State);
        }
        let mut writer =
            Mutation::acquire(snapshot, cmd.value("branch"), signal).ok_or(Error::State)?;
        let client = Client {
            cwd: &g.root,
            globals: &BTreeMap::new(),
            signal,
        };
        let mut engine = Engine::bind(&client, g)?;
        if g.volumes
            .witness_engine
            .as_deref()
            .is_some_and(|id| !engine.matches_id(id))
        {
            return Err(Error::Changed);
        }
        let operation = Stop {
            project,
            cmd,
            g,
            signal,
            current: &current,
            budget: timeout().ok_or(Error::State)?,
        };
        let result = operation.perform(&mut writer, &mut engine);
        writer.release().ok_or(Error::State)?;
        result.map(|waits| operation.report(waits, started.elapsed()))
    })();
    if let Some(code) = interrupted_exit(signal) {
        return (Ok(code), Some("E_COMPOSE_FAILED"));
    }
    match outcome {
        Ok(result) => (result, None),
        Err(error) => (error.show(cmd, signal), Some(error.diagnostics().0)),
    }
}

struct Stop<'a> {
    project: &'a Project,
    cmd: &'a Invocation,
    g: &'a Generation,
    signal: &'a AtomicUsize,
    current: &'a dyn Fn() -> bool,
    budget: Duration,
}

type Waits = BTreeMap<String, u64>;

impl Stop<'_> {
    fn verify(&self, engine: &Engine) -> Option<()> {
        ((self.current)() && interrupted_exit(self.signal).is_none()).then_some(())?;
        engine.check().ok()
    }

    fn observation(&self, writer: &Mutation, engine: &Engine, deadline: Instant) -> Result<bool> {
        let result = self.inventory(writer, engine, deadline)?;
        if !writer.retains(&result.volumes) {
            // The daemon passed the original generation's ownership checks,
            // but this stop already saved a different storage identity.
            return Err(Error::EffectStorage);
        }
        Ok(result.empty())
    }

    fn inventory(
        &self,
        writer: &Mutation,
        engine: &Engine,
        deadline: Instant,
    ) -> Result<inventory::Observation> {
        writer.check().ok_or(Error::State)?;
        self.verify(engine).ok_or(Error::State)?;
        let purpose = if self.cmd.flag("recover") {
            Purpose::Recover
        } else {
            Purpose::Stop
        };
        let result = inventory::read(engine, purpose, deadline).map_err(Error::effect)?;
        writer.check().ok_or(Error::State)?;
        self.verify(engine).ok_or(Error::State)?;
        Ok(result)
    }

    fn perform(&self, writer: &mut Mutation, engine: &mut Engine) -> Result<Waits> {
        let recover = self.cmd.flag("recover");
        if self.g.pending.is_some() && !recover {
            return Err(Error::Uncertain);
        }
        let deadline = || {
            Instant::now()
                + self
                    .budget
                    .clamp(Duration::from_secs(15), Duration::from_secs(60))
        };
        let initial = self.inventory(writer, engine, deadline())?;
        if !writer.retains(&initial.volumes) {
            engine.confirm()?;
            writer
                .remember(self.g, &initial.volumes, || self.verify(engine))
                .ok_or(Error::State)?;
        }
        engine.confirm()?;
        let mut bound = self.hooks()?;
        let check = |bound: &Option<bound::Bound>| {
            if let Some(plan) = bound {
                plan.graph.check(self.signal)?;
            }
            Some(())
        };
        writer
            .begin_stop(engine.binding(), recover, || {
                check(&bound)?;
                self.verify(engine)
            })
            .ok_or(Error::State)?;
        self.observation(writer, engine, deadline())?;
        engine.confirm()?;

        // Reserve time for the child. A slow last inspection must not
        // start a stop which cannot finish within the selected allowance.
        if let Some(plan) = bound.as_mut() {
            self.phase(
                std::mem::take(&mut plan.before),
                HookPhase::DownBefore,
                &plan.graph,
                writer,
                engine,
            )?;
            self.observation(writer, engine, deadline())?;
        }
        let since = output::now();
        let end = Instant::now() + self.budget;
        let reserve = ((self.budget - Duration::from_secs(1)) / 5).min(Duration::from_secs(5));
        let guard = end - reserve;
        let mut child = compose(engine, self.cmd)?;
        self.observation(writer, engine, guard)?;
        engine.confirm_until(guard)?;
        writer.check().ok_or(Error::State)?;
        self.verify(engine).ok_or(Error::State)?;
        check(&bound).ok_or(Error::StartUncertain("effect-freshness", "private-stale"))?;
        if Instant::now() >= guard {
            return Err(Error::ProbeTimeout);
        }
        let success = child_once(&mut child, self.cmd.flag("json"), end, self.signal)
            .map_err(|_| Error::Incomplete)?;
        // The child has already run. Loss of the receipt prevents
        // finalization, and a changed resource makes the effect uncertain.
        let gone = self
            .observation(writer, engine, deadline())
            .map_err(|error| match error {
                Error::EffectOwnership => {
                    Error::StartUncertain("effect-execution", "resource-ownership")
                }
                Error::State | Error::EffectStorage => {
                    Error::StartUncertain("effect-finalization", "private-state")
                }
                other => other,
            })?;
        let allowance = Instant::now() + Duration::from_secs(5);
        engine.confirm_until(allowance)?;
        if !success || !gone {
            return Err(Error::Incomplete);
        }

        // Completion has a shared I/O allowance for daemon observations.
        // Time spent scanning the inventories is outside that allowance.
        let mut remaining = allowance.saturating_duration_since(Instant::now());
        for _ in 0..2 {
            if !self.observation(writer, engine, deadline())? {
                return Err(Error::Incomplete);
            }
            if remaining.is_zero() {
                return Err(Error::Timeout);
            }
            let until = Instant::now() + remaining;
            engine.confirm_until(until)?;
            remaining = until.saturating_duration_since(Instant::now());
        }
        let routes = |engine: &mut Engine, writer: &Mutation, proof| {
            let end = Instant::now() + self.budget;
            routes::retire(self.g, engine, proof, end, |e| {
                matches!(self.observation(writer, e, end), Ok(true))
            })
        };
        if let Some(plan) = bound.as_mut() {
            routes(engine, writer, routes::StopProof::Verify)?;
            self.phase(
                std::mem::take(&mut plan.after),
                HookPhase::DownAfter,
                &plan.graph,
                writer,
                engine,
            )?;
            if !self.observation(writer, engine, deadline())? {
                return Err(Error::Incomplete);
            }
            engine.confirm()?;
        }
        if self.g.hook.is_some() {
            return Err(Error::StopWithHook);
        }
        check(&bound).ok_or(Error::HookInputs)?;
        routes(
            engine,
            writer,
            if recover {
                routes::StopProof::Recover
            } else {
                routes::StopProof::Release
            },
        )?;
        writer
            .stopped(self.g, || {
                check(&bound)?;
                self.verify(engine)
            })
            .ok_or(Error::State)?;
        let waits = if self.unchanged() {
            BTreeMap::new()
        } else {
            self.events(engine, &since).unwrap_or_default()
        };
        if self.cmd.flag("remove-data") {
            // Only a generation without storage can reach this path. Nothing
            // ever passes --volumes to Docker or unlinks a generation.
            writer
                .forget_empty(|| self.verify(engine))
                .ok_or(Error::State)?;
        }
        Ok(waits)
    }

    fn unchanged(&self) -> bool {
        self.g.stopped && self.g.pending.is_none()
    }

    fn events(&self, engine: &Engine, since: &str) -> Option<Waits> {
        let until = output::now().max(since.to_string());
        let mut cmd = engine
            .command(&[
                "events",
                "--since",
                since,
                "--until",
                &until,
                "--filter",
                "type=container",
                "--filter",
                &format!("label=com.docker.compose.project={}", self.g.name),
                "--format",
                "{{json .}}",
            ])
            .ok()?;
        events::query(&mut cmd, self.signal, &[], None, since, &until)
    }

    fn report(&self, waits: Waits, elapsed: Duration) -> io::Result<ExitCode> {
        let remove = self.cmd.flag("remove-data");
        let skipped = !remove && self.g.down_hooks.is_some() && self.cmd.flag("recover");
        if self.cmd.flag("json") {
            let mut data =
                json!({"status":"stopped","composeProject":self.g.name,"dataRetained":!remove});
            if skipped {
                data["hostHooksSkipped"] = true.into();
            }
            if remove {
                data["removedVolumes"] = json!([]);
                data["absentVolumes"] = json!([]);
            }
            if !waits.is_empty() {
                data["killTimeouts"] = Value::Array(
                    waits
                        .into_iter()
                        .map(|(service, ms)| json!({"service":service,"waitMs":ms}))
                        .collect(),
                );
            }
            return stream::result(data, self.signal);
        }
        let elapsed = output::duration(elapsed.as_secs_f64());
        let mut message = if self.unchanged() {
            format!("✓ nothing changed  {elapsed}")
        } else {
            format!("✓ services  stopped · {elapsed}")
        };
        for (service, ms) in waits {
            let delay = output::duration(ms as f64 / 1000.);
            message.push_str(&format!("\n! kill timeout  {service} ({delay}) did not exit on its stop signal\nHandle SIGTERM / stop_signal (or use init: true / exec form) or set a shorter stop_grace_period / shutdown.grace."));
        }
        if remove {
            message.push_str("\n✓ data  no data volumes");
        }
        stream::line(io::stdout(), &message, self.signal)?;
        if skipped {
            output::diagnostic(
                "Saved native Compose resources stopped; authored down hooks were skipped by explicit recovery.",
            );
        }
        Ok(ExitCode::SUCCESS)
    }
}

pub(super) fn child_once(
    cmd: &mut Command,
    json: bool,
    deadline: Instant,
    signal: &AtomicUsize,
) -> io::Result<bool> {
    execute(cmd, json, Some(deadline), signal)
}
pub(super) fn execute(
    cmd: &mut Command,
    json: bool,
    deadline: Option<Instant>,
    signal: &AtomicUsize,
) -> io::Result<bool> {
    let expired = || deadline.is_some_and(|end| Instant::now() >= end);
    let out = Writer::stdout(signal)?;
    let err = Writer::open(io::stderr(), signal)?;
    out.check()?;
    if expired() {
        return Ok(false);
    }
    let mut task = Task::start(cmd, Kind::Follow)?;
    task.sweep_on_exit();
    loop {
        let seen = signal.load(Ordering::Relaxed);
        if seen != 0 || expired() {
            task.cancel_and_sweep(if seen == 0 {
                libc::SIGTERM
            } else {
                seen as i32
            });
            return Ok(false);
        }
        let status = task.poll_stream(|stderr, chunk| {
            if let Some(bytes) = chunk {
                let writer = if stderr || json { &err } else { &out };
                writer.write_until(bytes.to_vec(), deadline)?;
            }
            Ok(())
        })?;
        if let Some(exit) = status {
            return Ok(exit.success());
        }
    }
}
