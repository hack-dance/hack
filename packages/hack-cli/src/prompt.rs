//! Small native prompts shared by commands that already own their input.
//! Never echo a hidden field or turn a read or restore error into a retry.
use crate::{cli::Invocation, process, settings, terminal::Device};
use crossterm::{
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    terminal,
};
use std::{
    io::{self, IsTerminal, Write},
    sync::atomic::AtomicUsize,
    time::Duration,
};
use unicode_width::UnicodeWidthChar;
use zeroize::{Zeroize, Zeroizing};

pub fn available(cmd: &Invocation) -> Option<bool> {
    Some(
        io::stdin().is_terminal()
            && io::stdout().is_terminal()
            && !cmd.flag("no-interactive")
            && !settings::non_interactive()?,
    )
}

pub enum Error {
    Canceled,
    TooLong,
    Terminal,
}
impl From<io::Error> for Error {
    fn from(_: io::Error) -> Self {
        Self::Terminal
    }
}
type Result<T> = std::result::Result<T, Error>;

pub struct Prompt<'a> {
    signal: &'a AtomicUsize,
    device: Device,
    before: libc::termios,
    raw: bool,
}

impl Drop for Prompt<'_> {
    fn drop(&mut self) {
        if self.raw && terminal::disable_raw_mode().is_err() {
            let _ = self.device.restore(&self.before);
        }
    }
}

pub fn ask<T>(signal: &AtomicUsize, run: impl FnOnce(&Prompt<'_>) -> Result<T>) -> Result<T> {
    let device = Device::open()?.ok_or(Error::Terminal)?;
    if !device.ours() || !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(Error::Terminal);
    }
    let before = device.attributes()?;
    terminal::enable_raw_mode()?;
    let mut prompt = Prompt {
        signal,
        device,
        before,
        raw: true,
    };
    // Crossterm can use the controlling terminal. Confirm that stdin
    // itself is in raw mode before inviting any private input.
    let mut mode = std::mem::MaybeUninit::<libc::termios>::uninit();
    // SAFETY: stdin is open, and tcgetattr initializes mode on success.
    if unsafe { libc::tcgetattr(libc::STDIN_FILENO, mode.as_mut_ptr()) } != 0 {
        return Err(Error::Terminal);
    }
    // SAFETY: the call above succeeded.
    if unsafe { mode.assume_init() }.c_lflag & (libc::ECHO | libc::ICANON) != 0 {
        return Err(Error::Terminal);
    }
    let result = run(&prompt);
    terminal::disable_raw_mode()?;
    prompt.raw = false;
    io::stdout().write_all(b"\r\n")?;
    result
}

impl Prompt<'_> {
    fn key(&self) -> Result<KeyCode> {
        io::stdout().flush()?;
        loop {
            if process::interrupted_exit(self.signal).is_some() {
                return Err(Error::Canceled);
            }
            if !self.device.ours() {
                return Err(Error::Terminal);
            }
            if !event::poll(Duration::from_millis(40))? {
                continue;
            }
            let Event::Key(key) = event::read()? else {
                continue;
            };
            if key.kind == KeyEventKind::Release {
                continue;
            }
            if key.modifiers.contains(KeyModifiers::CONTROL) {
                match key.code {
                    KeyCode::Char('c' | 'd' | '\\') => return Err(Error::Canceled),
                    KeyCode::Char('u') => return Ok(KeyCode::Delete),
                    _ => continue,
                }
            }
            match key.code {
                KeyCode::Esc => return Err(Error::Canceled),
                KeyCode::Char(c) if c.is_control() => continue,
                code => return Ok(code),
            }
        }
    }

    /// Space toggles the focused item. A selection is required before
    /// advancing so returning an empty answer cannot clear a service list.
    pub fn multiple(&self, message: &str, items: &[(&str, bool)]) -> Result<Vec<usize>> {
        self.multiple_named(message, items, "service")
    }
    pub fn multiple_named(
        &self,
        message: &str,
        items: &[(&str, bool)],
        kind: &str,
    ) -> Result<Vec<usize>> {
        if items.is_empty()
            || items
                .iter()
                .any(|(label, _)| label.chars().any(char::is_control))
        {
            return Err(Error::Terminal);
        }
        let mut selected = items
            .iter()
            .map(|(_, checked)| *checked)
            .collect::<Vec<_>>();
        let mut focus = 0;
        let mut out = io::stdout().lock();
        write!(
            out,
            "{message}\r\n  ↑/↓ to move, Space to toggle, Enter to continue\r\n"
        )?;
        loop {
            let count = selected.iter().filter(|v| **v).count();
            let mark = if selected[focus] { "x" } else { " " };
            write!(
                out,
                "\r\x1b[2K  [{mark}] {}  [{}/{} · {count} selected]",
                items[focus].0,
                focus + 1,
                items.len()
            )?;
            match self.key()? {
                KeyCode::Left | KeyCode::Up | KeyCode::BackTab | KeyCode::Char('k') => {
                    focus = (focus + items.len() - 1) % items.len()
                }
                KeyCode::Right | KeyCode::Down | KeyCode::Tab | KeyCode::Char('j') => {
                    focus = (focus + 1) % items.len()
                }
                KeyCode::Home => focus = 0,
                KeyCode::End => focus = items.len() - 1,
                KeyCode::Char(' ') => selected[focus] = !selected[focus],
                KeyCode::Enter if count > 0 => {
                    write!(out, "\r\n")?;
                    return Ok(selected
                        .into_iter()
                        .enumerate()
                        .filter_map(|(i, yes)| yes.then_some(i))
                        .collect());
                }
                KeyCode::Enter => write!(out, "\r\nSelect at least one {kind}.\r\n")?,
                _ => {}
            }
        }
    }

    pub fn choose(&self, message: &str, options: &[&str], initial: usize) -> Result<usize> {
        if initial >= options.len() || options.iter().any(|s| s.chars().any(char::is_control)) {
            return Err(Error::Terminal);
        }
        let mut selected = initial;
        let mut out = io::stdout().lock();
        write!(out, "{message}  (↑/↓ then Enter)\r\n")?;
        loop {
            write!(
                out,
                "\r\x1b[2K  › {}  [{}/{}]",
                options[selected],
                selected + 1,
                options.len()
            )?;
            match self.key()? {
                KeyCode::Left | KeyCode::Up | KeyCode::BackTab | KeyCode::Char('k') => {
                    selected = (selected + options.len() - 1) % options.len()
                }
                KeyCode::Right | KeyCode::Down | KeyCode::Tab | KeyCode::Char('j' | ' ') => {
                    selected = (selected + 1) % options.len()
                }
                KeyCode::Home => selected = 0,
                KeyCode::End => selected = options.len() - 1,
                KeyCode::Enter => {
                    write!(out, "\r\n")?;
                    return Ok(selected);
                }
                _ => {}
            }
        }
    }

    pub fn confirm(&self, message: &str, mut yes: bool) -> Result<bool> {
        let mut out = io::stdout().lock();
        loop {
            write!(
                out,
                "\r\x1b[2K{message} {}",
                if yes { "[Y/n]" } else { "[y/N]" }
            )?;
            match self.key()? {
                KeyCode::Char('y' | 'Y') => return Ok(true),
                KeyCode::Char('n' | 'N') => return Ok(false),
                KeyCode::Enter => return Ok(yes),
                KeyCode::Left
                | KeyCode::Right
                | KeyCode::Up
                | KeyCode::Down
                | KeyCode::Tab
                | KeyCode::Char(' ') => yes = !yes,
                _ => {}
            }
        }
    }

    pub fn text(
        &self,
        message: &str,
        hidden: bool,
        validate: impl Fn(&str) -> Option<&'static str>,
    ) -> Result<String> {
        let mut out = io::stdout().lock();
        let mut value = Zeroizing::new(String::new());
        loop {
            write!(out, "{message} {}", if hidden { "(hidden) " } else { "" })?;
            loop {
                match self.key()? {
                    KeyCode::Enter => break,
                    KeyCode::Char(c) => {
                        if value.len() + c.len_utf8() > 65536 {
                            return Err(Error::TooLong);
                        }
                        value.push(c);
                        if !hidden {
                            write!(out, "{c}")?;
                        }
                    }
                    KeyCode::Backspace => {
                        if let Some(c) = value.pop()
                            && !hidden
                        {
                            for _ in 0..c.width().unwrap_or(0) {
                                out.write_all(b"\x08 \x08")?;
                            }
                        }
                    }
                    KeyCode::Delete => {
                        value.zeroize();
                        write!(
                            out,
                            "\r\x1b[2K{message} {}",
                            if hidden { "(hidden) " } else { "" }
                        )?;
                    }
                    _ => {}
                }
            }
            let Some(reason) = validate(&value) else {
                return Ok(std::mem::take(&mut *value));
            };
            write!(out, "\r\n{reason}\r\n")?;
            value.zeroize();
        }
    }
}
