//! Read diagnostics from the selected CLI and transport. Bound the tail of
//! each pipe while reading it. No shell, interpolation or terminal input.
use crate::{
    compose,
    host::Program,
    process::{Kind, Task, interrupted_exit},
};
use std::{
    collections::VecDeque, env, io, os::unix::process::ExitStatusExt, path::Path, process::Command,
    sync::atomic::AtomicUsize, time::Duration,
};

const LIMIT: usize = 1_000_000;
const OMITTED: &str = "<<truncated: kept last 1000000 bytes>>\n\n";

#[derive(Default)]
struct Tail {
    data: VecDeque<u8>,
    clipped: bool,
}
impl Tail {
    fn push(&mut self, bytes: &[u8]) {
        if bytes.len() >= LIMIT {
            self.clipped |= !self.data.is_empty() || bytes.len() > LIMIT;
            self.data.clear();
            self.data.extend(&bytes[bytes.len() - LIMIT..]);
            return;
        }
        let drop = (self.data.len() + bytes.len()).saturating_sub(LIMIT);
        self.clipped |= drop != 0;
        self.data.drain(..drop);
        self.data.extend(bytes);
    }
    fn text(&mut self) -> String {
        String::from_utf8_lossy(self.data.make_contiguous()).into_owned()
    }
}

#[derive(Default)]
pub(super) struct Reply {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    pub clipped: bool,
}
impl Reply {
    pub fn render(&self, cmd: &[String]) -> String {
        let text = format!(
            "$ {}\nexit_code={}\n\n## stdout\n{}\n\n## stderr\n{}\n",
            cmd.join(" "),
            self.code,
            self.stdout.trim_end(),
            self.stderr.trim_end()
        );
        if self.clipped || text.len() > LIMIT {
            let start = text.ceil_char_boundary(text.len().saturating_sub(LIMIT));
            format!("{OMITTED}{}", &text[start..])
        } else {
            text
        }
    }
    fn finish(&mut self, cmd: &str) {
        if cmd == "ps" {
            self.stdout = self
                .stdout
                .lines()
                .filter(|s| {
                    let lower = s.to_ascii_lowercase();
                    ["orbstack", "vz", "docker"]
                        .iter()
                        .any(|&tag| lower.contains(tag))
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
        if cmd == "/usr/bin/log" {
            let start = self.stdout.lines().count().saturating_sub(2500);
            self.stdout = self
                .stdout
                .lines()
                .skip(start)
                .collect::<Vec<_>>()
                .join("\n");
        }
        self.stdout = filter(&self.stdout);
        self.stderr = filter(&self.stderr);
    }
}

// Drop credential-shaped log lines before writing any bundle file. Avoid
// recording container environments and process arguments in the first place.
// Arbitrary application logs still require review before sharing.
fn assignment(line: &str) -> bool {
    const KEYS: [&str; 15] = [
        "password",
        "passwd",
        "token",
        "secret",
        "secret_key",
        "secretkey",
        "api_key",
        "apikey",
        "api-key",
        "cookie",
        "private_key",
        "access_key",
        "authorization",
        "credentials",
        "credential",
    ];
    // Match assignments and JSON fields without hiding diagnostics about
    // the presence of a "secret integrity" check or a secrets command.
    KEYS.iter().any(|&key| {
        line.match_indices(key).any(|(offset, _)| {
            let tail = line[offset + key.len()..].trim_start_matches([' ', '\t', '"', '\'']);
            tail.starts_with(['=', ':'])
        })
    })
}

fn filter(text: &str) -> String {
    // The byte cap may leave the beginning of a PEM block outside the tail.
    let mut pem = text
        .lines()
        .find(|s| s.contains("PRIVATE KEY-----"))
        .is_some_and(|s| s.contains("-----END "));
    let mut out = String::new();
    for line in text.split_inclusive('\n') {
        let lower = line.to_ascii_lowercase();
        let begin = lower.contains("-----begin ") && lower.contains("private key-----");
        let end = lower.contains("-----end ") && lower.contains("private key-----");
        if begin
            || pem
            || end
            || lower.contains("bearer ")
            || (lower.contains("://") && lower.contains('@'))
            || assignment(&lower)
        {
            out.push_str("[REDACTED]");
            if line.ends_with('\n') {
                out.push('\n')
            }
        } else {
            out.push_str(line)
        }
        pem = (pem || begin) && !end;
    }
    out
}

pub(super) struct Client<'a> {
    pub exe: &'a Path,
    pub cwd: &'a Path,
    pub signal: &'a AtomicUsize,
}
impl Client<'_> {
    pub fn request(&self, argv: &[String]) -> io::Result<Reply> {
        if interrupted_exit(self.signal).is_some() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let mut reply = match self.read(argv) {
            Ok(result) => result,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
            Err(e) => Reply {
                code: match e.kind() {
                    io::ErrorKind::TimedOut => 124,
                    io::ErrorKind::NotFound => 127,
                    _ => 1,
                },
                stderr: format!("Could not collect diagnostic ({})", e.kind()),
                ..Reply::default()
            },
        };
        reply.finish(&argv[0]);
        Ok(reply)
    }
    fn read(&self, argv: &[String]) -> io::Result<Reply> {
        let name = argv[0].as_str();
        let mut cmd = match name {
            "hack" => Command::new(self.exe),
            "docker" | "ps" | "/usr/bin/log" => Command::new(name),
            _ => return Err(io::ErrorKind::InvalidInput.into()),
        };
        cmd.current_dir(self.cwd).args(&argv[1..]).env_clear();
        for key in ["HOME", "PATH", "LANG", "LC_ALL", "TMPDIR", "USER"] {
            if let Some(value) = env::var_os(key) {
                cmd.env(key, value);
            }
        }
        if matches!(name, "docker" | "hack") {
            compose::transport_env(&mut cmd);
        }
        if name == "hack" {
            for key in [
                "HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK",
                "HACK_HOME",
                "HACK_NATIVE_HOME",
                "HACK_GLOBAL_CONFIG_PATH",
                "HACK_RUNTIME_BACKEND",
                "HACK_HOST_PROBES_DISABLE",
                "HACK_DAEMON_HOME",
                "HACK_DAEMON_SOCKET",
            ] {
                if let Some(value) = env::var_os(key) {
                    cmd.env(key, value);
                }
            }
            cmd.env("HACK_NO_INTERACTIVE", "1")
                .env("NO_COLOR", "1")
                .env("HACK_DAEMON_AUTOSTART_DISABLE", "1");
        }
        let mut isolated = Program::isolated(&cmd).ok_or(io::ErrorKind::NotFound)?;
        let mut job = Task::start(&mut isolated, Kind::Follow)?;
        let mut stdout = Tail::default();
        let mut stderr = Tail::default();
        let status = loop {
            if interrupted_exit(self.signal).is_some() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if job.elapsed() >= Duration::from_secs(30) {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if let Some(status) = job.poll_stream(|err, part| {
                if let Some(bytes) = part {
                    if err {
                        stderr.push(bytes)
                    } else {
                        stdout.push(bytes)
                    }
                }
                Ok(())
            })? {
                break status;
            }
        };
        Ok(Reply {
            code: status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)),
            stdout: stdout.text(),
            stderr: stderr.text(),
            clipped: stdout.clipped || stderr.clipped,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tail_is_byte_bounded_even_when_a_chunk_splits_a_character() {
        let mut part = Tail::default();
        part.push("☀".repeat(LIMIT / 3).as_bytes());
        part.push(b"latest");
        assert_eq!(part.data.len(), LIMIT);
        assert!(part.clipped);
        let reply = Reply {
            stdout: part.text(),
            clipped: part.clipped,
            ..Reply::default()
        };
        let text = reply.render(&["demo".into()]);
        assert!(text.starts_with(OMITTED));
        assert!(text.contains("latest"));
        assert!(text.len() <= LIMIT + OMITTED.len());
    }

    #[test]
    fn recovery_advice_survives_filtering_but_assignments_do_not() {
        let advice = "- secret integrity: see hack secrets retire-store";
        assert_eq!(filter(advice), advice);
        assert_eq!(filter("HACK_ENV_SECRET_KEY = sample"), "[REDACTED]");
        assert_eq!(filter(r#"{"accessToken":"sample"}"#), "[REDACTED]");
        assert_eq!(
            filter("sample\n-----END PRIVATE KEY-----"),
            "[REDACTED]\n[REDACTED]"
        );
    }

    #[test]
    fn sensitive_lines_and_private_key_blocks_do_not_reach_the_bundle() {
        let block = "before\nAuthorization: Basic sample\n-----BEGIN PRIVATE KEY-----\nsample\n-----END PRIVATE KEY-----\nDB_PASSWORD=sample\nhttps://user:sample@example.invalid\nafter\n";
        let text = filter(block);
        assert!(text.starts_with("before\n") && text.ends_with("after\n"));
        assert!(!text.contains("sample"));
    }
}
