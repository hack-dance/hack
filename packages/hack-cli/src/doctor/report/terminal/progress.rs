//! Animate only a colored terminal. A pipe gets the completed line. JSON
//! gets neither. An unfinished indicator always restores the cursor.
use super::*;
use std::{
    sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    thread::{self, JoinHandle},
    time::Duration,
};

#[derive(Default)]
pub(in crate::doctor) struct Progress {
    worker: Option<(Sender<()>, JoinHandle<()>)>,
}

impl Progress {
    pub(in crate::doctor) fn start(message: &'static str, json: bool) -> Self {
        let stdout = io::stdout();
        let plain = settings::var("NO_COLOR").is_none_or(|v| !v.is_empty());
        if json || plain || !stdout.is_terminal() {
            return Self::default();
        }
        let (stop, stopped) = channel();
        let style = Style::read(&stdout);
        let worker = thread::Builder::new()
            .name("doctor-progress".into())
            .spawn(move || animate(message, &style, &stopped));
        Self {
            worker: worker.ok().map(|thread| (stop, thread)),
        }
    }

    /// Returns whether an indicator was on screen.
    fn stop(&mut self) -> bool {
        let Some((stop, thread)) = self.worker.take() else {
            return false;
        };
        drop(stop);
        let _ = thread.join();
        true
    }

    pub(super) fn finish(mut self, message: &str) -> io::Result<()> {
        if self.stop() {
            let mark = Style::read(&io::stdout()).done();
            return output::text(&format!("{mark}  {message}"));
        }
        output::text(message)
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        if self.stop() {
            let style = Style::read(&io::stdout());
            let mark = style.accent(style.symbol("■", "x"), 31, 39);
            let _ = output::text(&format!("{mark}  Canceled"));
        }
    }
}

/// A closed terminal ends the animation. The report surfaces that error.
fn animate(message: &str, style: &Style, stopped: &Receiver<()>) {
    let frames = if style.ascii {
        ["•", "o", "O", "0"]
    } else {
        ["◒", "◐", "◓", "◑"]
    };
    let show = |text: &str| {
        let mut out = io::stdout().lock();
        out.write_all(text.as_bytes()).and_then(|()| out.flush())
    };
    let bar = style.accent(style.symbol("│", "|"), 90, 39);
    let mut drawn = show(&format!("\x1b[?25l{bar}\n"));
    for tick in 0usize.. {
        let wait = stopped.recv_timeout(Duration::from_millis(80));
        if drawn.is_err() || wait != Err(RecvTimeoutError::Timeout) {
            break;
        }
        let frame = style.accent(frames[tick % 4], 35, 39);
        let dots = ".".repeat((tick % 33 / 8).min(3));
        drawn = show(&format!("\r\x1b[J{frame}  {message}{dots}"));
    }
    let _ = show("\r\x1b[J\x1b[?25h");
}
