//! Whole-project restart. Select the replacement before stopping anything.
//! The prior live owner receives at most one request. The new generation
//! needs its own admission after authenticated removal and retirement.
use super::*;
use crate::{
    authored::down::transport::Budget,
    saved::{EmptyStore, RestartNotice},
};

impl Preparation<'_> {
    pub(in crate::authored::up) fn restart(
        &self,
        exe: &Path,
        selected: &mut Selection,
        check: impl Fn() -> Option<()>,
        timings: &mut Timings,
    ) -> Option<report::Answer> {
        let Self {
            up,
            project,
            candidate,
            doc,
            start,
            signal,
        } = *self;
        let detached = up.cmd.flag("json") || selected.detached;
        let branch = up.cmd.value("branch");
        let home = &candidate.checkout;
        let Some(run) = selected.run.clone() else {
            let empty = EmptyStore::select(&project.root, &project.dir, home)?;
            return self.launch(
                exe,
                || {
                    check()?;
                    empty.check()?;
                    selected.check()
                },
                timings,
            );
        };
        let endpoint = selected.live_stop()?;
        let name = doc["name"].as_str()?;
        let start_budget = budget(doc)?;
        let timeout =
            startup_budget(std::env::var_os("HACK_COMPOSE_STARTUP_TIMEOUT_MS").as_deref()).ok()?;
        let stop = Budget {
            end: Instant::now() + timeout,
            signal,
        };
        let attempt = timings.measure("cli.owner.prepare", || {
            let preflight = match up
                .requested
                .start(project, branch, candidate, stop.end, signal)?
            {
                Ok(preflight) => preflight,
                Err(issue) => {
                    check()?;
                    selected.check()?;
                    return Some(Err(issue));
                }
            };
            running(candidate, stop.end, signal, Some(&run))?;
            check()?;
            selected.check()?;
            let policy = pool::Dependencies::read(project, &preflight, up.cmd)?;
            Some(Ok((preflight, policy)))
        })?;
        let (before, policy) = match attempt {
            Ok(pair) => pair,
            Err(issue) => return Some(report::unavailable(up.cmd, issue)),
        };
        let socket = stop.connect(endpoint.port()).ok()?;
        let _notice = RestartNotice::publish(home, &project.root, branch, stop.remaining()?);
        let outcome = (|| {
            check()?;
            selected.check()?;
            before.check(candidate, signal)?;
            if pool::Dependencies::read(project, &before, up.cmd)? != policy {
                return None;
            }
            stop.stop_generation(socket, selected, &endpoint)?;
            // A later editor or another starter must not select different
            // inputs between the two halves. Never reuse the old owner.
            check()?;
            before.check(candidate, signal)?;
            let deadline = Instant::now() + start_budget;
            let replacement = up
                .requested
                .for_run(
                    project,
                    branch,
                    candidate,
                    deadline,
                    signal,
                    before.run().into(),
                )?
                .preflight(signal)?;
            if replacement.review() != before.review()
                || replacement.route_identity() != before.route_identity()
                || replacement.storage_identity() != before.storage_identity()
                || pool::Dependencies::read(project, &replacement, up.cmd)? != policy
            {
                return None;
            }
            before.check_artifacts(candidate, signal)?;
            let saved = Selection::read(project, home, branch, candidate)?;
            if saved.run.is_some() {
                return None;
            }
            running(candidate, deadline, signal, None)?;
            let ctx = Context {
                detached,
                project,
                branch,
                candidate,
                draft: replacement,
                policy,
                cmd: up.cmd,
                deadline,
                signal,
            };
            ctx.start(exe, || {
                check()?;
                saved.check()
            })
        })();
        Some(match outcome {
            Some(Err(refused)) => refusal::capacity(up.cmd, exe, refused),
            Some(Ok((_, Some(owner)))) => report::Answer::Attached {
                owner,
                restart: Some(true),
            },
            Some(Ok((receipt, None))) => {
                report::started(up.cmd, name, start, &receipt, before.address(), signal)
            }
            None => report::unconfirmed(up.cmd),
        })
    }
}
