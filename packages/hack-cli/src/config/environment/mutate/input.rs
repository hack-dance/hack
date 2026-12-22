//! A piped value is consumed once. Keep parser errors independent of data,
//! including invalid UTF-8, a slow producer, and a terminal on stdin.
use std::{
    io::{self, IsTerminal},
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

const LIMIT: usize = 64 * 1024;
const READ: &str = "--value-stdin could not read stdin. Nothing was stored.";
const TIMEOUT: &str = "--value-stdin did not reach end of input before the read deadline (HACK_ENV_VALUE_STDIN_TIMEOUT_MS, default 30s). Close the pipe after writing the value, or redirect stdin from a file. Nothing was stored.";
const BAD_LIMIT: &str =
    "HACK_ENV_VALUE_STDIN_TIMEOUT_MS must be an integer from 1000 to 600000 milliseconds.";

fn budget() -> Result<Duration, &'static str> {
    let Some(raw) = std::env::var_os("HACK_ENV_VALUE_STDIN_TIMEOUT_MS") else {
        return Ok(Duration::from_secs(30));
    };
    let v = raw
        .to_str()
        .filter(|v| v.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|n| (1000..=600000).contains(n))
        .ok_or(BAD_LIMIT)?;
    Ok(Duration::from_millis(v))
}

pub(super) fn read(signal: &AtomicUsize) -> Result<String, &'static str> {
    let end = Instant::now() + budget()?;
    let input = io::stdin();
    if input.is_terminal() {
        return Err(
            "--value-stdin needs piped input, but stdin is an interactive terminal. Pipe the value from a secret manager or file, or omit --value-stdin to use the hidden prompt. Nothing was stored.",
        );
    }
    let _guard = input.lock();
    use super::super::input::{Error, bytes};
    let data = bytes(&_guard, LIMIT, Some(end), signal).map_err(|err| match err {
        Error::Read => READ,
        Error::Timeout => TIMEOUT,
        Error::TooLarge => "--value-stdin input exceeds the 65536-byte limit. Nothing was stored.",
    })?;
    let decoded = std::str::from_utf8(&data)
        .map_err(|_| "--value-stdin input is not valid UTF-8. Nothing was stored.")?;
    let text = decoded.strip_prefix('\u{feff}').unwrap_or(decoded);
    let text = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text);
    if text.contains('\0') {
        return Err(
            "--value-stdin input contains a NUL byte, which env values cannot carry. Nothing was stored.",
        );
    }
    if text.is_empty() {
        return Err("--value-stdin received an empty value. Nothing was stored.");
    }
    Ok(text.to_owned())
}
