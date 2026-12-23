//! Keep Compose's untrusted output out of public errors. Only quote a
//! recognized Docker connection diagnostic, after redaction and clipping.
use super::{ExitCode, docker::Response, io, output};
use crate::settings;
use std::env;

const OMITTED: &str = "Its output is omitted because Compose can expand project values into it; run `docker compose ps` in the project (or `hack ps` without --json) to see it.";
const UNAVAILABLE: &str = "E_DOCKER_UNAVAILABLE";
const PERMISSION: &str = "E_PERMISSION";
const CONNECTION: &[&str] = &[
    "cannot connect to the docker daemon",
    "failed to connect to the docker api",
    "error during connect",
];

pub(super) struct Error(&'static str, String);

impl Error {
    pub(super) fn invalid() -> Self {
        Self("E_COMPOSE_OUTPUT_INVALID","docker compose ps exited 0 but its output is not JSON (output omitted). Hack needs Docker Compose v2; check `docker compose version`.".into())
    }
    pub(super) fn from_io(e: io::Error) -> Self {
        match e.kind(){
            io::ErrorKind::TimedOut=>Self::timeout(),
            io::ErrorKind::NotFound|io::ErrorKind::PermissionDenied=>Self(UNAVAILABLE,"Could not run `docker compose ps`: the docker CLI is not installed or not on PATH. Install Docker (or fix PATH) and retry.".into()),
            _=>Self("E_COMPOSE_FAILED",format!("Could not read docker compose ps. {OMITTED}"))
        }
    }
    fn timeout() -> Self {
        Self(UNAVAILABLE,"docker compose ps did not finish within Hack's inspection time limit, so it was stopped. The Docker engine may be hung or heavily loaded; check `docker info` and retry.".into())
    }

    pub(super) fn parts(self) -> (&'static str, String) {
        (self.0, self.1)
    }

    pub(super) fn classify(response: &Response) -> Self {
        Self::with_values(response, &[])
    }

    pub(super) fn with_values(response: &Response, managed: &[&str]) -> Self {
        let lower = format!("{}\n{}", response.stderr, response.stdout).to_ascii_lowercase();
        let has = |markers: &[&str]| markers.iter().any(|s| lower.contains(s));
        if lower.contains("permission denied") {
            if !has(&[
                "docker.sock",
                "docker api",
                "docker daemon",
                "docker engine",
                "podman.sock",
            ]) {
                return Self(
                    PERMISSION,
                    format!(
                        "docker compose ps was denied access to a file or socket it needs. {OMITTED}"
                    ),
                );
            }
            let detail = said(
                &response.stderr,
                &["permission denied while trying to connect to the docker"],
                managed,
            );
            return Self(
                PERMISSION,
                format!(
                    "Permission denied connecting to the Docker engine: your user cannot open its socket. Add your user to the docker group and start a new login session, or select an engine you can use with `docker context use`, then retry.{detail}"
                ),
            );
        }
        if response.code == 124 {
            return Self::timeout();
        }
        if has(CONNECTION)
            || has(&[
                "is the docker daemon running",
                "connection refused",
                "no such host",
                "context deadline exceeded",
                "i/o timeout",
                "the system cannot find the file specified",
            ])
        {
            let detail = said(&response.stderr, CONNECTION, managed);
            return Self(
                UNAVAILABLE,
                format!(
                    "The Docker engine is not reachable. Start Docker, or check `docker context ls` and DOCKER_HOST point at a running engine, then retry.{detail}"
                ),
            );
        }
        Self(
            "E_COMPOSE_FAILED",
            format!(
                "docker compose ps failed (exit {}). {OMITTED}",
                response.code
            ),
        )
    }

    pub(super) fn show(self, json: bool) -> io::Result<ExitCode> {
        if json {
            return output::failure(true, self.0, &self.1);
        }
        let brief = match self.0 {
            UNAVAILABLE => "docker engine unavailable",
            PERMISSION => "access denied while reading compose status",
            _ => "docker compose did not return a formatted service list",
        };
        output::diagnostic(&format!("{}: {brief}", self.0));
        Ok(ExitCode::FAILURE)
    }
}

fn said(stderr: &str, openings: &[&str], managed: &[&str]) -> String {
    let Some(line) = stderr.lines().map(super::display::plain).find(|s| {
        let lower = settings::trim(s).to_ascii_lowercase();
        openings.iter().any(|prefix| lower.starts_with(prefix)) && !lower.contains("level=warn")
    }) else {
        return String::new();
    };
    let mut values = env::vars_os()
        .filter_map(|(name, value)| {
            let key = name.to_string_lossy().to_ascii_uppercase();
            (key.starts_with("HACK_ENV_")
                || ["SECRET", "TOKEN", "PASSW", "CREDENTIAL", "AUTH", "KEY"]
                    .iter()
                    .any(|k| key.contains(k)))
            .then(|| value.to_string_lossy().into_owned())
        })
        .collect::<Vec<_>>();
    values.extend(managed.iter().map(|s| s.to_string()));
    values.retain(|s| s.encode_utf16().take(4).count() == 4);
    values.sort_by_cached_key(|s| std::cmp::Reverse(s.encode_utf16().count()));
    // Do not serialize a fragment if terminal controls split an inherited
    // value. The generic classified error is sufficient in this case.
    if values.iter().any(|v| v.chars().any(char::is_control)) {
        return String::new();
    }
    let mut line = redact_authorities(settings::trim(&line));
    for value in values {
        line = line.replace(&value, "[REDACTED]");
    }
    if line.encode_utf16().take(241).count() > 240 {
        let mut units = 0;
        line = line
            .chars()
            .take_while(|ch| {
                units += ch.len_utf16();
                units <= 239
            })
            .collect();
        line.push('…');
    }
    format!(" Engine said: {line}")
}

fn redact_authorities(mut input: &str) -> String {
    let mut clean = String::new();
    while let Some((before, rest)) = input.split_once("://") {
        clean.push_str(before);
        clean.push_str("://");
        let end = rest
            .find(|c: char| c == '/' || c.is_whitespace())
            .unwrap_or(rest.len());
        if let Some(at) = rest[..end].rfind('@') {
            clean.push_str("[REDACTED]@");
            input = &rest[at + 1..];
        } else {
            input = rest;
        }
    }
    clean.push_str(input);
    clean
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn redact_userinfo_in_each_engine_url() {
        assert_eq!(
            redact_authorities("tcp://user:p@ss@host:42/a ssh://me@box"),
            "tcp://[REDACTED]@host:42/a ssh://[REDACTED]@box"
        );
    }
}
