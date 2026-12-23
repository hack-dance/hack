use crate::{cli::Invocation, log_pipe::clock::Bound, settings};
use serde_json::Value;
use std::process::Command;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub(super) struct Window {
    times: Vec<(&'static str, String, Bound)>,
}

impl Window {
    pub fn parse(cmd: &Invocation, follow: bool) -> Option<Result<Self, &'static str>> {
        let mut times = vec![];
        let now = OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000;
        for name in ["since", "until"] {
            if let Some(raw) = cmd.value(name).filter(|s| !s.is_empty()) {
                let bound = if settings::trim(raw).is_empty() {
                    // An all-space selector is passed to Docker as an empty
                    // value. Its original spelling stays in the start event.
                    Bound {
                        millis: now,
                        docker: String::new(),
                    }
                } else {
                    Bound::parse(raw, now)?
                };
                times.push((name, raw.into(), bound));
            }
        }
        if let [(_, _, start), (_, _, end)] = &times[..]
            && !start.docker.is_empty()
            && !end.docker.is_empty()
            && start.millis > end.millis
        {
            return Some(Err("--since must be before --until."));
        }
        if follow
            && times
                .iter()
                .any(|(key, _, v)| *key == "until" && !v.docker.is_empty())
        {
            return Some(Err("Cannot combine --until with --follow."));
        }
        Some(Ok(Self { times }))
    }

    // Docker filters its own stream. Lifecycle records have a separate
    // timestamp. Keep unparseable times, and include both endpoints.
    pub fn includes(&self, stamp: &str) -> bool {
        if self.times.is_empty() || stamp.get(17..19) == Some("60") {
            return true;
        }
        let Ok(at) = OffsetDateTime::parse(stamp, &Rfc3339) else {
            return true;
        };
        let millis = at.unix_timestamp_nanos().div_euclid(1_000_000);
        self.times.iter().all(|(key, _, bound)| {
            bound.docker.is_empty()
                || if *key == "since" {
                    millis >= bound.millis
                } else {
                    millis <= bound.millis
                }
        })
    }

    pub fn args(&self, cmd: &mut Command) {
        for (name, _, bound) in &self.times {
            cmd.arg(format!("--{name}")).arg(&bound.docker);
        }
    }

    pub fn event(&self, event: &mut Value) {
        for (name, original, _) in &self.times {
            event[*name] = original.as_str().into();
        }
    }
}
