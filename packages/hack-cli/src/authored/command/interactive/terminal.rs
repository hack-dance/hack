//! The native child owns raw input. Retain an independent snapshot in the
//! frontend so an abrupt child exit, including SIGKILL, cannot leave raw mode.
use crate::terminal::Device;
use std::io::{self, IsTerminal};

pub(super) struct Terminal {
    tty: Device,
    before: libc::termios,
    restored: bool,
}

impl Terminal {
    pub fn open() -> Option<Self> {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return None;
        }
        let tty = Device::open().ok()??;
        let before = tty.attributes().ok()?;
        let terminal = Self {
            tty,
            before,
            restored: true,
        };
        terminal.foreground().then_some(terminal)
    }

    pub fn foreground(&self) -> bool {
        self.tty.ours()
    }

    pub fn armed(&mut self) {
        self.restored = false;
    }

    pub fn restore(&mut self) -> bool {
        if self.restored {
            return true;
        }
        self.restored = self.tty.restore(&self.before).is_ok();
        self.restored
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.restore();
    }
}
