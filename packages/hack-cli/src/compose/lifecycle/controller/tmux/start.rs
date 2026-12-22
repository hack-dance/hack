//! Reuse a session only when the current declaration and every recorded
//! window still agree. A new epoch hands cleanup to the adopting command.
use super::super::super::hooks::worker::{Job, PANE};
use super::*;
use endpoint::Endpoint;
use hack_lifecycle_supervisor::protocol::{self, Process};

fn checked(row: &Value, signal: &AtomicUsize) -> Option<Session> {
    let name = row["sessionName"].as_str()?;
    let session = mux::lookup(name, signal)??;
    owned(&session, name, row["ownershipToken"].as_str()?, signal)?;
    Some(session)
}

fn matches_processes(
    scope: &ProcessContext,
    row: &Value,
    session: &Session,
    require_group: bool,
) -> Option<bool> {
    let panes = session.panes(scope.signal)?;
    let table = Census::read(scope.signal)?;
    let processes = row["processes"].as_array()?;
    let expected = scope
        .up
        .iter()
        .filter(|s| s.persistent)
        .chain(scope.processes);
    let mut services = std::collections::HashSet::new();
    for item in processes {
        let window = item["windowName"].as_str()?;
        if !services.insert(item["name"].as_str()?) {
            return Some(false);
        }
        let pid = number(&item["panePid"])?;
        let Some(pane) = panes
            .iter()
            .find(|pane| pane.name == window && pid.is_none_or(|id| id == pane.pid))
        else {
            return Some(false);
        };
        let Some((_, birth)) = table.live.get(&pane.pid) else {
            return Some(false);
        };
        if require_group {
            let group = number(&item["processGroupId"])??;
            let (pgid, started) = table.live.get(&group)?;
            if pid != Some(pane.pid)
                || item["paneBirth"].as_str()? != birth
                || group != *pgid
                || item["processGroupBirth"].as_str()? != started
            {
                return Some(false);
            }
        }
        if item["paneBirth"].as_str().is_some_and(|seen| seen != birth) {
            return Some(false);
        }
    }
    for step in expected {
        if !services.remove(step.service.as_str()) && step.singleton.is_none() {
            return Some(false);
        }
    }
    Some(!processes.is_empty() && services.is_empty())
}

#[cfg(direct_authored)]
pub(in crate::compose::lifecycle::controller) fn ready(
    scope: &ProcessContext,
    row: &Value,
) -> Option<()> {
    let session = checked(row, scope.signal)?;
    matches_processes(scope, row, &session, true)?.then_some(())?;
    owned(
        &session,
        row["sessionName"].as_str()?,
        row["ownershipToken"].as_str()?,
        scope.signal,
    )
}

fn failed() -> Error {
    Error::Reported(
        "E_LIFECYCLE_FAILED",
        "Could not verify the tmux lifecycle session. Check hack host ps before retrying.".into(),
    )
}

impl Lease<'_> {
    fn decide_mux(&self, scope: &ProcessContext, hash: &str) -> Result<(), Error> {
        if self.owner.decided.get() {
            return Ok(());
        }
        let existing = self.owner.entry.borrow().clone();
        if let Some(mut row) = existing {
            let name = row["sessionName"].as_str().ok_or_else(failed)?;
            if row["backend"] == "tmux"
                && row["definitionHash"] == hash
                && let Some(session) = mux::lookup(name, self.signal).ok_or_else(failed)?
                && matches_processes(scope, &row, &session, false).ok_or_else(failed)?
            {
                self.check()?;
                owned(
                    &session,
                    name,
                    row["ownershipToken"].as_str().ok_or_else(failed)?,
                    self.signal,
                )
                .ok_or_else(failed)?;
                row["cleanupEpoch"] = json!(process::uuid().map_err(|_| conflict())?);
                self.save(Some(row))?;
                self.owner.decided.set(true);
                return Ok(());
            }
            self.stop()?;
        }
        self.owner.decided.set(true);
        Ok(())
    }
    fn create_mux(&self, scope: &ProcessContext, hash: &str, env: &Values) -> Result<(), Error> {
        let name = format!("{}--lifecycle", self.project);
        if mux::lookup(&name, self.signal)
            .ok_or_else(failed)?
            .is_some()
        {
            return Err(Error::Reported(
                "E_COMPOSE_FAILED",
                format!(
                    r#"Lifecycle session "{name}" already exists without matching Hack lifecycle state. Refusing to replace it without ownership proof."#
                ),
            ));
        }
        let token = process::uuid().map_err(|_| conflict())?;
        let entry = json!({"projectName":scope.base,"branch":scope.branch,
            "composeProject":self.project,"sessionName":name,"backend":"tmux","ownershipToken":token,
            "cleanupEpoch":process::uuid().map_err(|_|conflict())?,"definitionHash":hash,"processes":[]});
        self.check()?;
        self.save(Some(entry.clone()))?;
        self.owner.created.set(true);
        self.mutate(|| mux::create(&name, &scope.checkout.root, env, &token, self.signal))
            .ok_or_else(failed)?;
        checked(&entry, self.signal).ok_or_else(failed)?;
        Ok(())
    }

    pub(in crate::compose::lifecycle::controller) fn start_mux(
        &self,
        scope: &ProcessContext,
        hash: &str,
        step: &CommandSpec,
        env: &Values,
        process: Process,
    ) -> Result<(), Error> {
        self.decide_mux(scope, hash)?;
        if self.recorded(&step.service) {
            let entry = self.owner.entry.borrow();
            checked(entry.as_ref().ok_or_else(conflict)?, self.signal).ok_or_else(failed)?;
            return self.check();
        }
        if self.external(scope, step)? {
            return Ok(());
        }
        if !self.owner.active() {
            self.create_mux(scope, hash, env)?;
        }
        let mut row = self.owner.entry.borrow().clone().ok_or_else(conflict)?;
        let session = checked(&row, self.signal).ok_or_else(failed)?;
        let name = row["sessionName"].as_str().ok_or_else(failed)?.to_owned();
        let token = row["ownershipToken"]
            .as_str()
            .ok_or_else(failed)?
            .to_owned();
        let service = process.display_name.as_deref().ok_or_else(conflict)?;
        let records = row["processes"].as_array_mut().ok_or_else(conflict)?;
        let window = crate::project::slug(&service.to_lowercase())
            .unwrap_or_else(|| format!("proc-{}", records.len() + 1));
        if records.iter().any(|r| r["windowName"] == window) {
            return Err(Error::compose(
                "Two lifecycle commands select the same tmux window.",
            ));
        }
        let endpoint = Endpoint::bind().ok_or_else(failed)?;
        let exe = std::env::current_exe().map_err(|_| failed())?;
        let target = format!("{}:", session.id);
        let cwd = process.cwd.to_str().ok_or_else(failed)?.replace('#', "##");
        let action = mux::command(&[
            "new-window",
            "-d",
            "-t",
            &target,
            "-n",
            &window,
            "-c",
            &cwd,
            "--",
            exe.to_str().ok_or_else(failed)?,
            PANE,
            endpoint.path.to_str().ok_or_else(failed)?,
        ]);
        self.mutate(|| session.owned(&name, &token, None, &action, self.signal))
            .ok_or_else(failed)?;
        let panes = session.panes(self.signal).ok_or_else(failed)?;
        let mut selected = panes.iter().filter(|p| p.name == window);
        let pane = selected.next().ok_or_else(failed)?;
        if selected.next().is_some() {
            return Err(failed());
        }
        let mut stream = endpoint.accept(pane.pid, self.signal).ok_or_else(failed)?;
        drop(endpoint);
        let group: u32 = protocol::read(&mut stream).map_err(|_| failed())?;
        let census = Census::read(self.signal).ok_or_else(failed)?;
        let (_, birth) = census.live.get(&pane.pid).ok_or_else(failed)?;
        let (pgid, group_birth) = census.live.get(&group).ok_or_else(failed)?;
        if *pgid != group || group <= 1 {
            return Err(failed());
        }
        let log = self
            .dir
            .join(".internal/lifecycle")
            .join(format!("{}.log", self.project.to_ascii_lowercase()));
        records.push(
            json!({"name":service,"windowName":window,"logPath":log,"panePid":pane.pid,
            "paneBirth":birth,"processGroupId":group,"processGroupBirth":group_birth}),
        );
        self.check()?;
        owned(&session, &name, &token, self.signal).ok_or_else(failed)?;
        self.save(Some(row))?;
        let job = Job {
            process,
            dir: self.dir.to_owned(),
            project: self.project.into(),
            window,
            session: name.clone(),
        };
        self.mutate(|| {
            owned(&session, &name, &token, self.signal)?;
            if !session.panes(self.signal)?.contains(pane) {
                return None;
            }
            self.check_owner().ok()?;
            if interrupted_exit(self.signal).is_some() {
                return None;
            }
            protocol::write(&mut stream, &job).ok()?;
            protocol::read::<bool>(&mut stream).ok()?.then_some(())
        })
        .ok_or_else(failed)?;
        self.check_owner()
    }
}
