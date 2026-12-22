//! Play the generated terminal clips without a subprocess. Both input
//! paths restore cursor visibility and the screen on termination.
mod clip;
mod view;
use super::{ScreenMode, event_within};
use crate::{cli::Invocation, output, process::QuitSignals, settings};
use clip::{CUT, Clip, MASH};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{DefaultTerminal, backend::CrosstermBackend};
use std::{
    io::{self, IsTerminal},
    process::ExitCode,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

fn interrupt(signal: &AtomicUsize) -> Option<ExitCode> {
    match signal.load(Ordering::Relaxed) {
        0 => None,
        n if n == libc::SIGINT as usize => Some(ExitCode::SUCCESS),
        n => Some(ExitCode::from(128 + n as u8)),
    }
}

fn play(clips: &[Clip], repeat: bool, raw: bool, signal: &AtomicUsize) -> io::Result<ExitCode> {
    let mut term = DefaultTerminal::new(CrosstermBackend::new(io::stdout()))?;
    let mut tick = 0u32;
    let seed = getrandom::u32().unwrap_or_default();
    loop {
        for clip in clips {
            for frame in &clip.frames {
                let deadline = Instant::now() + Duration::from_millis(50);
                let mut dirty = true;
                loop {
                    if let Some(code) = interrupt(signal) {
                        return Ok(code);
                    }
                    if dirty {
                        term.draw(|f| view::draw(f, frame, tick, seed))?;
                        dirty = false;
                    }
                    let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                        break;
                    };
                    if !raw {
                        std::thread::sleep(remaining);
                        continue;
                    }
                    match event_within(remaining) {
                        Ok(Some(Event::Key(key)))
                            if key.kind == KeyEventKind::Press
                                && key.modifiers.contains(KeyModifiers::CONTROL)
                                && matches!(key.code, KeyCode::Char('c' | 'C')) =>
                        {
                            return Ok(ExitCode::SUCCESS);
                        }
                        Ok(Some(Event::Resize(..))) => dirty = true,
                        Ok(_) => (),
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
                        Err(e) => return Err(e),
                    }
                }
                tick = tick.wrapping_add(1);
            }
        }
        if !repeat {
            return Ok(ExitCode::SUCCESS);
        }
    }
}

pub(crate) fn run(cmd: &Invocation) -> io::Result<ExitCode> {
    let raw = settings::trim(cmd.value("variant").unwrap_or("random")).to_lowercase();
    let entries: &[&[u8]] = match raw.as_str() {
        "cut" => &[CUT],
        "mash" => &[MASH],
        "cycle" => &[CUT, MASH],
        "" | "random" => {
            if getrandom::u32().unwrap_or_default() & 1 == 0 {
                &[CUT]
            } else {
                &[MASH]
            }
        }
        _ => return output::usage(false, "the planet", &format!("Invalid --variant: {raw}")),
    };
    if !io::stdout().is_terminal() {
        output::diagnostic("This command must be run in an interactive TTY.");
        return Ok(ExitCode::FAILURE);
    }
    let signals = QuitSignals::listen()?;
    let clips = entries
        .iter()
        .map(|bytes| Clip::decode(bytes))
        .collect::<io::Result<Vec<_>>>()?;
    if let Some(code) = interrupt(&signals.status) {
        return Ok(code);
    }
    let raw = io::stdin().is_terminal();
    let mut mode = ScreenMode::with_input(raw)?;
    let result = play(&clips, cmd.flag("loop"), raw, &signals.status);
    mode.restore()?;
    result
}
