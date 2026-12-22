//! Watch completion dependencies without blocking either pipe of the
//! running Compose client. A failed or stale inspection grants no time.
use super::*;

pub(super) struct Progress {
    pub last: Instant,
    pub running: Vec<String>,
    next: Instant,
    inspection: Option<Task>,
}

impl Progress {
    pub(super) fn new(budget: Duration) -> Self {
        let now = Instant::now();
        Self {
            last: now,
            running: Vec::new(),
            next: now + period(budget),
            inspection: None,
        }
    }

    pub(super) fn expired(&mut self, plan: &Plan, elapsed: Duration) -> Result<bool, Error> {
        let timeout = plan.budgets.startup;
        if elapsed >= plan.budgets.ceiling {
            return Ok(true);
        }
        if !plan.completion.watch.is_empty() && Instant::now() >= self.next {
            if self.inspection.is_none() {
                plan.unchanged().ok_or_else(conflict)?;
                let mut cmd = plan.compose(&plan.paths, &["ps", "--all", "--format", "json"])?;
                self.inspection = Task::start(&mut cmd, Kind::Status).ok();
                self.running.clear();
                if self.inspection.is_none() {
                    self.next = Instant::now() + period(timeout);
                }
            }
            if let Some(task) = &mut self.inspection {
                let done = task.elapsed() >= Duration::from_secs(5)
                    || !matches!(task.poll(|_, _| {}), Ok(None));
                if done {
                    let observed = task
                        .document()
                        .and_then(|s| std::str::from_utf8(s).ok())
                        .and_then(|s| ownership::rows(s).ok());
                    self.inspection = None;
                    self.next = Instant::now() + period(timeout);
                    if let Some(rows) = observed {
                        self.running = rows
                            .iter()
                            .filter_map(|row| {
                                if !row["State"].as_str()?.eq_ignore_ascii_case("running")
                                    || ownership::label(&row["Labels"], "com.docker.compose.oneoff")
                                        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
                                {
                                    return None;
                                }
                                let name = row["Service"].as_str()?;
                                plan.completion
                                    .watch
                                    .contains(name)
                                    .then(|| name.to_owned())
                            })
                            .collect();
                        self.running.sort_by(|a, b| output::locale_cmp(a, b));
                        self.running.dedup();
                        if !self.running.is_empty() {
                            self.last = Instant::now();
                        }
                    }
                }
            }
        }
        if self.last.elapsed() >= timeout {
            self.running.clear();
            return Ok(true);
        }
        Ok(false)
    }
}

fn period(timeout: Duration) -> Duration {
    Duration::from_secs(1).min(timeout / 2)
}
