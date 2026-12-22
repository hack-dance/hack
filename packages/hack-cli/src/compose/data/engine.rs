//! Bounded Docker metadata reads. Diagnostics never interpolate an
//! endpoint, a value from the environment or an engine error line.
use super::*;
use crate::process::Task;
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

pub(super) struct Reply {
    pub code: i32,
    pub out: String,
    pub err: String,
}
impl Reply {
    pub fn unreachable(&self) -> bool {
        static PATTERN: LazyLock<regex_automata::meta::Regex> = LazyLock::new(|| {
            regex_automata::meta::Regex::builder()
              .syntax(regex_automata::util::syntax::Config::new().unicode(false).utf8(false).case_insensitive(true))
              .build_many(&[
                r#"cannot connect to the docker daemon"#,
r#"is the docker daemon running"#,
r#"error during connect"#,
r#"failed to connect to the docker api"#,
r#"\bdial (unix|tcp|ssh)\b"#,
r#"\bconnect: (connection refused|no such file or directory|permission denied|network is unreachable|host is unreachable)"#,
r#"connection (refused|reset by peer)"#,
r#"no such host"#,
r#"permission denied[^\n]*docker[^\n]*\.sock"#,
r#"got permission denied while trying to connect"#,
r#"context "[^"\n]*" (does not exist|not found)"#,
r#"context not found"#,
r#"i/o timeout"#,
r#"context deadline exceeded"#,
r#"tls: (handshake|bad certificate|failed)"#,
r#"\bssh: "#
              ]).expect("fixed Docker diagnostic")
        });
        PATTERN.is_match(&self.err) || PATTERN.is_match(&self.out)
    }
    pub fn read_error(&self, command: &str) -> Failure {
        if self.unreachable() {
            return Failure::new("E_DOCKER_UNAVAILABLE",format!("{command} cannot reach the selected Docker engine. Check that the engine is running and that this project's Docker settings (DOCKER_HOST or DOCKER_CONTEXT, in its env or yours) select it, then retry.")).detail(json!({"reason":"engine_unreachable"}));
        }
        if self.code == 124 {
            return Failure::new("E_DOCKER_UNAVAILABLE",format!("{command} did not finish within Hack's time limit, so it was stopped. The Docker engine may be hung or heavily loaded; check `docker info` and retry.")).detail(json!({"reason":"timeout"}));
        }
        Failure::new(
            "E_UNEXPECTED",
            format!("{command} failed (exit {}).", self.code),
        )
    }
}
impl EngineClient<'_> {
    pub(super) fn call(&self, args: &[&str]) -> Answer<Reply> {
        let mut docker = self.docker().transport().ok_or_else(Failure::changed)?;
        self.capture(docker.args(args), self.scope.signal, self.timeout)
    }
    pub(super) fn capture(
        &self,
        command: &mut std::process::Command,
        signal: &AtomicUsize,
        timeout: Duration,
    ) -> Answer<Reply> {
        let result =
            Task::capture_bounded(command, &[], signal, timeout, 8 * 1024 * 1024, 16 * 1024);
        Self::reply(result)
    }
    pub(super) fn reply(result: io::Result<std::process::Output>) -> Answer<Reply> {
        match result {
            Ok(output) => Ok(Reply {
                code: output.status.code().unwrap_or(1),
                out: String::from_utf8_lossy(&output.stdout).into_owned(),
                err: String::from_utf8_lossy(&output.stderr).into_owned(),
            }),
            Err(e) if e.kind() == io::ErrorKind::TimedOut => Ok(Reply {
                code: 124,
                out: String::new(),
                err: String::new(),
            }),
            Err(_) => Err(Failure::new(
                "E_DOCKER_UNAVAILABLE",
                "Could not read the selected Docker engine. Check the Docker CLI and retry.",
            )),
        }
    }
    fn managed(&self, key: &str) -> Option<&str> {
        self.values
            .get(key)
            .map(String::as_str)
            .filter(|s| !s.is_empty() && std::env::var_os(key).is_none_or(|v| v != *s))
    }
    pub(super) fn source(&self, overlay: Option<&str>) -> record::Source {
        if self.managed("DOCKER_HOST").is_some() {
            record::Source::Host {
                overlay: overlay.map(str::to_owned),
            }
        } else if let Some(context) = self.managed("DOCKER_CONTEXT") {
            record::Source::Context {
                context: context.to_owned(),
            }
        } else {
            record::Source::Caller
        }
    }
    pub(super) fn endpoint(&self) -> Answer<String> {
        let get = |key: &str| {
            self.managed(key)
                .map(str::to_owned)
                .or_else(|| std::env::var_os(key).unwrap_or_default().into_string().ok())
                .ok_or_else(Failure::changed)
        };
        let host = get("DOCKER_HOST")?;
        let identity = if host.is_empty() {
            let mut context = get("DOCKER_CONTEXT")?;
            if context.is_empty() {
                let shown = self.call(&["context", "show"])?;
                if shown.code == 0 {
                    context = settings::trim(&shown.out).to_string();
                }
            }
            let name = if context.is_empty() {
                "default"
            } else {
                &context
            };
            let endpoints = self.call(&[
                "context",
                "inspect",
                "--format",
                "{{json .Endpoints}}",
                name,
            ])?;
            format!(
                "context\n{context}\n{}\n{}",
                endpoints.code,
                settings::trim(&endpoints.out)
            )
        } else {
            format!("host\n{host}")
        };
        Ok(format!(
            "{:x}",
            hack_runtime_core::Hex(Sha256::digest(identity.as_bytes()))
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn engine_errors_never_copy_the_endpoint() {
        for msg in [
            "dial unix /tmp/fixture",
            "permission denied for /tmp/fixture/docker.sock",
            "context \"fixture\" does not exist",
            "TLS: handshake error from fixture",
            "Cannot connect to the Docker daemon at fixture",
        ] {
            let r = Reply {
                code: 1,
                out: String::new(),
                err: msg.into(),
            };
            let failure = r.read_error("docker ps");
            assert_eq!(failure.code, "E_DOCKER_UNAVAILABLE");
            assert!(!failure.message.contains("fixture"));
        }
        let r = Reply {
            code: 82,
            out: String::new(),
            err: "fixture".into(),
        };
        assert_eq!(
            r.read_error("docker ps").message,
            "docker ps failed (exit 82)."
        );
    }
}
