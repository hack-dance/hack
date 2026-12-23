//! Control one tmux owner. Persisted PIDs can prevent retirement, but
//! are never signal targets. Rediscover each pane on the current server.
mod census;
mod endpoint;
mod start;
use self::census::{Census, number};
use super::*;
use crate::compose::mux::{self, Session};
#[cfg(direct_authored)]
pub(super) use start::ready;

fn retired(row: &Value, signal: &AtomicUsize) -> Option<bool> {
    if row["processes"].as_array()?.is_empty() {
        return Some(true);
    }
    Census::read(signal)?.retired(row)
}

fn owned(session: &Session, name: &str, token: &str, signal: &AtomicUsize) -> Option<()> {
    let current = mux::lookup(name, signal)??;
    (current.same(session) && current.token(signal)?.as_deref() == Some(token)).then_some(())
}

impl Lease<'_> {
    fn mutate(&self, action: impl FnOnce() -> Option<()>) -> Option<()> {
        self.check().ok()?;
        let lock = wait::acquire(
            self.folder,
            c"state.lock",
            self.signal,
            Duration::from_secs(10),
        )
        .ok()?;
        self.check_owner().ok()?;
        lock.owns()?;
        action()?;
        self.check_owner().ok()?;
        lock.owns()
    }

    fn interrupt(&self, row: &Value, session: &Session, name: &str, token: &str) -> Option<()> {
        let processes = row["processes"].as_array()?;
        if processes.is_empty() {
            return Some(());
        }
        let panes = session.panes(self.signal)?;
        let table = Census::read(self.signal)?;
        let mut targets = vec![];
        for process in processes {
            for pane in panes.iter().filter(|p| p.name == process["windowName"]) {
                if number(&process["panePid"])?.is_some_and(|id| id != pane.pid) {
                    return None;
                }
                if let Some(birth) = process["paneBirth"].as_str()
                    && table.live.get(&pane.pid)?.1 != birth
                {
                    return None;
                }
                targets.push(pane);
            }
        }
        for pane in targets {
            let action = format!("send-keys -t '%{}' C-c", pane.id);
            self.mutate(|| session.owned(name, token, Some(pane), &action, self.signal))?;
        }
        let until = Instant::now() + Duration::from_millis(750);
        while Instant::now() < until && !retired(row, self.signal)? {
            if interrupted_exit(self.signal).is_some() {
                return None;
            }
            std::thread::sleep(Duration::from_millis(80));
        }
        Some(())
    }

    pub(super) fn retire_mux(&self, row: &Value) -> Option<()> {
        let signal = self.signal;
        let name = row["sessionName"].as_str()?;
        let token = row["ownershipToken"].as_str()?;
        let session = mux::lookup(name, signal)?;
        if let Some(session) = session {
            owned(&session, name, token, signal)?;
            self.interrupt(row, &session, name, token)?;
            if let Some(current) = mux::lookup(name, signal)? {
                if !current.same(&session) {
                    return None;
                }
                let action = format!("kill-session -t '{}'", session.id);
                self.mutate(|| session.owned(name, token, None, &action, signal))?;
            }
            let until = Instant::now() + Duration::from_secs(5);
            while Instant::now() < until && !retired(row, signal)? {
                if interrupted_exit(signal).is_some() {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        (retired(row, signal)? && mux::lookup(name, signal)?.is_none()).then_some(())
    }
}

pub(super) fn matches(row: &Value, selection: &Selection) -> Option<bool> {
    let project = selection.log_project()?;
    matches_name(row, &project, selection.instance.branch.as_deref())
}

pub(super) fn matches_name(row: &Value, project: &str, branch: Option<&str>) -> Option<bool> {
    if project.starts_with("native-authored-")
        && row["sessionName"] == format!("{project}--lifecycle")
        && row["branch"] == json!(branch)
    {
        return Some(true);
    }
    let (base, suffix) = match branch {
        None => (project, String::new()),
        Some(branch) => (
            project.strip_suffix(&format!("--{branch}"))?,
            format!("-{branch}"),
        ),
    };
    let name = row["sessionName"].as_str()?;
    Some(
        name == format!("{project}--lifecycle")
            || (row["projectName"] == base
                && row["branch"].as_str() == branch
                && name == format!("{base}--lifecycle{suffix}")),
    )
}
