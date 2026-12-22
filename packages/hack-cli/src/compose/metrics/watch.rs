use super::{Engine, Invocation, Snapshot, Sources, Value, settings, stream};
use crate::process::interrupted_exit;
use std::{
    io,
    process::ExitCode,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

fn limits(cmd: &Invocation) -> (u64, usize) {
    let data = settings::config_path()
        .and_then(|path| settings::read_regular(&path, 1024 * 1024).ok())
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .unwrap_or_default();
    let config = &data["controlPlane"]["usage"];
    let positive = |key: &str| config[key].as_u64().filter(|n| *n > 0);
    let interval = cmd
        .value("interval")
        .and_then(|n| n.parse::<f64>().ok())
        .or_else(|| positive("watchIntervalMs").map(|n| n as f64))
        .filter(|n| n.is_finite() && *n > 0.)
        .unwrap_or(2000.) as u64;
    (
        interval.max(250),
        positive("historySize").unwrap_or(24) as usize,
    )
}

fn append(history: &mut String, value: &Value, limit: usize) {
    let symbol = value.as_f64().map_or(' ', |n| {
        [' ', '.', '-', '=', '#'][(n.clamp(0., 100.) / 25.).round() as usize]
    });
    history.push(symbol);
    if history.len() > limit {
        history.drain(..history.len() - limit);
    }
}

pub(super) fn run(
    cmd: &Invocation,
    engine: &Engine<'_>,
    filter: Option<&str>,
    mut sources: Option<Sources>,
) -> io::Result<ExitCode> {
    let (interval, history) = limits(cmd);
    let signal = engine.signal;
    let mut cpu = String::new();
    let mut mem = String::new();
    let quit = || {
        interrupted_exit(signal).map(|code| {
            if signal.load(Ordering::Relaxed) == libc::SIGINT as usize {
                ExitCode::SUCCESS
            } else {
                code
            }
        })
    };
    loop {
        let sample = Snapshot::read(engine, cmd, filter, sources);
        if let Some(code) = quit() {
            return Ok(code);
        }
        append(&mut cpu, &sample.report.total["cpuPercent"], history);
        append(&mut mem, &sample.report.total["memPercent"], history);
        let status = stream::write(signal, |out| sample.frame(out, interval, &cpu, &mem))?;
        if status != ExitCode::SUCCESS {
            return Ok(quit().unwrap_or(status));
        }
        let start = Instant::now();
        let delay = Duration::from_millis(interval);
        loop {
            if let Some(code) = quit() {
                return Ok(code);
            }
            let Some(left) = delay.checked_sub(start.elapsed()) else {
                break;
            };
            std::thread::sleep(left.min(Duration::from_millis(25)));
        }
        sources = if cmd.flag("no-host") {
            None
        } else {
            Sources::open()
        };
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn trends_keep_the_most_recent_samples() {
        let mut trend = String::new();
        for value in [Some(0), Some(50), None, Some(75), Some(120)] {
            append(&mut trend, &value.into(), 4)
        }
        assert_eq!(trend, "- =#");
    }
}
