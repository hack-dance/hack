//! Check every started service, including short-lived siblings. Legacy
//! Compose stacks have no health checks and need a short observation window.
use super::{Problem, Runner};
use crate::compose::global::observe;
use serde_json::Value;
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub(super) enum Service {
    Proxy,
    Logging,
}
impl Service {
    pub(super) fn dir(self) -> &'static str {
        match self {
            Self::Proxy => "caddy",
            Self::Logging => "logging",
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Proxy => "The global proxy (Caddy and CoreDNS)",
            Self::Logging => "The logging stack (Grafana, Loki, Alloy)",
        }
    }
    fn timeout(self) -> Duration {
        Duration::from_secs(match self {
            Self::Proxy => 30,
            Self::Logging => 120,
        })
    }
    fn legacy(self) -> Duration {
        Duration::from_secs(match self {
            Self::Proxy => 2,
            Self::Logging => 10,
        })
    }
}

struct Container<'a> {
    name: &'a str,
    state: &'a str,
    health: &'a str,
    exit: Option<i64>,
}
impl Container<'_> {
    fn from(row: &Value) -> Option<Container<'_>> {
        let name = row.get("Name")?.as_str()?;
        let state = row.get("State")?.as_str()?;
        let health = match &row["Health"] {
            Value::Null => "",
            v => v.as_str()?,
        };
        if !name.as_bytes().first()?.is_ascii_alphanumeric()
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c))
            || state.is_empty()
            || !state.bytes().all(|c| c.is_ascii_alphabetic())
        {
            return None;
        }
        Some(Container {
            name,
            state,
            health,
            exit: row["ExitCode"].as_i64(),
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Reason {
    Stopped,
    Unhealthy,
    Timeout,
}

fn problem(service: Service, reason: Reason, affected: &[&Container<'_>]) -> Problem {
    let plural = affected.len() > 1;
    let subject = if plural {
        "these containers are"
    } else {
        "this container is"
    };
    let mut names = Vec::new();
    let mut help = Vec::new();
    for item in affected {
        let name = item.name;
        if reason == Reason::Stopped {
            let code = if let ("exited", Some(code)) = (item.state, item.exit) {
                format!(", exit code {code}")
            } else {
                String::new()
            };
            names.push(format!("{name} ({}{code})", item.state));
            help.push(format!("See why: docker logs --tail 50 {name}"));
        } else {
            names.push(name.to_owned());
            help.push(format!("See why: docker inspect --format '{{{{json .State.Health}}}}' {name}; docker logs --tail 50 {name}"));
        }
    }
    let detail = match reason {
        Reason::Stopped => format!("{subject} not running"),
        Reason::Unhealthy => format!("{subject} unhealthy"),
        Reason::Timeout => format!(
            "{} not ready within {} s",
            if plural {
                "these containers were"
            } else {
                "this container was"
            },
            service.timeout().as_secs()
        ),
    };
    Problem::new(
        if reason == Reason::Stopped {
            "E_GLOBAL_STOPPED"
        } else {
            "E_GLOBAL_NOT_READY"
        },
        format!(
            "{} started, but {detail}: {}.\n{}",
            service.name(),
            names.join(", "),
            help.join("\n")
        ),
    )
}

fn assess(service: Service, raw: &[u8], elapsed: Duration) -> Result<bool, Problem> {
    let unreadable = || {
        Problem::new(
            "E_GLOBAL_NOT_READY",
            format!(
                "{} started, but Docker did not return a complete container status.",
                service.name()
            ),
        )
    };
    let rows = observe::strict_rows(raw)
        .filter(|v| !v.is_empty())
        .ok_or_else(unreadable)?;
    let all = rows
        .iter()
        .map(Container::from)
        .collect::<Option<Vec<_>>>()
        .ok_or_else(unreadable)?;
    for reason in [Reason::Stopped, Reason::Unhealthy, Reason::Timeout] {
        let affected = all
            .iter()
            .filter(|c| match reason {
                Reason::Stopped => c.state != "running",
                Reason::Unhealthy => c.health == "unhealthy",
                Reason::Timeout => !matches!(c.health, "" | "healthy"),
            })
            .collect::<Vec<_>>();
        if !affected.is_empty() {
            if reason == Reason::Timeout && elapsed < service.timeout() {
                return Ok(false);
            }
            return Err(problem(service, reason, &affected));
        }
    }
    Ok(elapsed >= service.legacy() || all.iter().any(|c| !c.health.is_empty()))
}

impl Runner<'_> {
    pub(super) fn wait(&self, service: Service) -> Result<(), Problem> {
        let since = Instant::now();
        loop {
            self.check()?;
            let raw = self
                .read(
                    self.stack
                        .compose(service.dir())
                        .args(["ps", "--all", "--format", "json"]),
                )
                .unwrap_or_default();
            if assess(service, &raw, since.elapsed())? {
                return Ok(());
            }
            self.pause(Duration::from_millis(250))?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const RUNNING: &str = r#"{"Name":"a-1","State":"running"}"#;
    const STARTING: &str = r#"{"Name":"b-1","State":"running","Health":"starting"}"#;
    const HEALTHY: &str = r#"{"Name":"b-1","State":"running","Health":"healthy"}"#;
    const BAD: &str = r#"{"Name":"b-1","State":"running","Health":"unhealthy"}"#;
    const EXITED: &str = r#"{"Name":"a-1","State":"exited","ExitCode":8}"#;
    #[test]
    fn readiness_is_bounded_and_every_sibling_must_run() {
        let check = |text: &str, seconds: u64| {
            assess(
                Service::Proxy,
                text.as_bytes(),
                Duration::from_secs(seconds),
            )
        };
        assert!(matches!(check(RUNNING, 1), Ok(false)));
        assert!(matches!(check(RUNNING, 2), Ok(true)));
        assert!(matches!(
            check(&format!("{RUNNING}\n{STARTING}"), 29),
            Ok(false)
        ));
        assert!(matches!(
            check(&format!("[{RUNNING},{HEALTHY}]"), 0),
            Ok(true)
        ));
        assert!(
            check(&format!("{BAD}\n{EXITED}"), 0)
                .unwrap_err()
                .message
                .contains("exit code 8")
        );
        assert!(
            check(BAD, 0)
                .unwrap_err()
                .message
                .contains("unhealthy: b-1")
        );
        assert!(check(STARTING, 30).unwrap_err().message.contains("30 s"));
        assert!(matches!(
            assess(
                Service::Logging,
                STARTING.as_bytes(),
                Duration::from_secs(119)
            ),
            Ok(false)
        ));
        for invalid in [
            "",
            "[]",
            "null",
            &format!("{RUNNING}\n{{"),
            r#"{"Name":"bad;cmd","State":"running"}"#,
        ] {
            assert!(check(invalid, 45).is_err())
        }
    }
}
