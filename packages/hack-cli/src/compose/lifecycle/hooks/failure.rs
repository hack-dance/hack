//! Keep the last ten stderr lines for the machine report. An explicit
//! hint takes precedence over the final three nonempty lines.
use super::*;
use std::collections::VecDeque;

#[derive(Default)]
pub(in crate::compose) struct Tail(VecDeque<String>);

fn clean(text: &str) -> String {
    let mut line = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.next_if_eq(&'[').is_some() {
            for ch in chars.by_ref() {
                if ('@'..='~').contains(&ch) {
                    break;
                }
            }
        } else if c == '\t' || !c.is_ascii_control() {
            line.push(c)
        }
    }
    line.chars().take(500).collect()
}

impl Tail {
    pub fn push(&mut self, text: &str) {
        let line = clean(text);
        if line.trim().is_empty() {
            return;
        }
        if self.0.len() == 10 {
            self.0.pop_front();
        }
        self.0.push_back(line)
    }
    pub(in crate::compose) fn explicit(&self) -> Option<String> {
        for line in self.0.iter().rev() {
            if let Some((prefix, text)) = line.split_once(':')
                && prefix.trim().eq_ignore_ascii_case("hack_hint")
                && !text.trim().is_empty()
            {
                return Some(text.trim().to_owned());
            }
        }
        None
    }
    fn hint(&self) -> Option<String> {
        if let Some(hint) = self.explicit() {
            return Some(hint);
        }
        let mut latest: Vec<_> = self
            .0
            .iter()
            .rev()
            .take(3)
            .map(|line| line.trim())
            .collect();
        latest.reverse();
        (!latest.is_empty()).then(|| latest.join(" | ").chars().take(500).collect())
    }

    pub(super) fn error(
        self,
        cmd: &Invocation,
        phase: Phase,
        hook: &str,
        label: &str,
        exit: i32,
    ) -> Error {
        let restart = cmd.path == "restart";
        let human = exit == 80;
        let title = phase.title(restart);
        let mut detail = json!({"exitCode":exit,"hook":hook,"phase":phase.timing()});
        if restart {
            detail["phase"] = json!(phase.direction());
            detail["hookPhase"] = json!(phase.timing());
        }
        let hint = self.hint();
        if let Some(body) = &hint {
            detail["hint"] = json!(body);
        }
        if !self.0.is_empty() {
            detail["stderrTail"] = json!(self.0);
        }
        let (code, message) = if human {
            detail["humanActionRequired"] = json!(true);
            detail["retryable"] = json!(false);
            let extra = hint.map(|s| format!(" {s}")).unwrap_or_default();
            (
                "E_LIFECYCLE_HUMAN_REQUIRED",
                format!(
                    "{title} ({hook}) requires human action (exit {exit}); do not retry automatically.{extra}"
                ),
            )
        } else {
            let failed = match (restart, phase.direction()) {
                (true, "up") => "Restart lifecycle hook",
                (true, _) => "Restart down phase",
                _ => title.as_str(),
            };
            (
                "E_LIFECYCLE_FAILED",
                format!("{failed} failed (exit {exit})"),
            )
        };
        let diagnostic = if human {
            message.clone()
        } else {
            let mut text = format!("{title} failed (exit {exit}): {label}");
            if !self.0.is_empty() {
                text.push_str("\nLast stderr:");
            }
            for line in self.0 {
                text.push('\n');
                text.push_str(&line)
            }
            text
        };
        let message = if cmd.flag("json") {
            output::diagnostic(&format!("ERROR: {diagnostic}"));
            message
        } else {
            diagnostic
        };
        Error::Lifecycle {
            code,
            message,
            exit,
            detail,
        }
    }
}
