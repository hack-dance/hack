//! Stop one Compose project. A successful Compose exit can leave orphaned
//! services. Direct stop and removal require a full ID and a checkout match.
mod observation;
use super::*;
use crate::compose::{managed::Values, run, usage::Update};
pub(super) use observation::Container;
use observation::Remaining;

pub(super) struct Shutdown {
    env: Values,
    stale: Option<run::Generated>,
    usage: Option<Update>,
    completion: completion::Rules,
    profiles: indexmap::IndexSet<String>,
}
impl Shutdown {
    pub(super) fn prepare(selection: &Selection, cmd: &Invocation) -> Option<Self> {
        let config = &selection.compose.settings;
        if let Some(logs) = config.get("logs")
            && !logs.as_object()?.keys().all(|key| {
                matches!(
                    key.as_str(),
                    "follow_backend" | "snapshot_backend" | "followBackend" | "snapshotBackend"
                ) || (matches!(key.as_str(), "clear_on_down" | "clearOnDown") && logs[key] == false)
            })
        {
            return None;
        }
        let (env, stale) = run::shutdown_environment(selection)?;
        let mut profiles = selection.prior_profiles();
        profiles.extend(crate::compose::foreground::profile_list(
            cmd.value("profile").unwrap_or_default(),
        ));
        profiles.extend(selection.current_profiles()?);
        Some(Self {
            profiles,
            completion: completion::Rules::prepare(selection, cmd, &[])?,
            env,
            stale,
            usage: selection.usage()?,
        })
    }
    pub(super) fn run(mut self, scope: &Scope) -> Result<io::Result<ExitCode>, Error> {
        if let Some(mut file) = self.stale.take() {
            scope.initial().ok_or_else(conflict)?;
            file.publish_locked(c"compose.env.override.yml.lock", || scope.initial())
                .map_err(|_| conflict())?;
        }
        if let Some(update) = self.usage.take() {
            scope
                .selection
                .record_usage(update, scope.signal)
                .map_err(|_| conflict())?;
        }
        let timeout = stop::timeout(scope)?;
        let pinned = scope.selection.compose.settings["remotes"]
            .as_object()
            .is_some_and(|v| !v.is_empty())
            || scope.hooks.has_down_before()
            || scope.hooks.controller.active()
            || scope.cmd.value("expect-compose-project").is_some()
            || scope
                .selection
                .launch
                .selected
                .as_ref()
                .is_some_and(|r| r.pinned);
        let engine = launch::Evidence::capture(&scope.client()).map_err(Error::Usage)?;
        let plan = Plan {
            scope,
            engine,
            env: self.env,
            profiles: self.profiles,
            completion: self.completion,
            pinned,
            timeout,
        };
        plan.run()
    }
}

struct Plan<'a> {
    scope: &'a Scope<'a>,
    engine: launch::Evidence,
    env: Values,
    completion: completion::Rules,
    profiles: indexmap::IndexSet<String>,
    pinned: bool,
    timeout: Option<u64>,
}

fn cap(seconds: Option<u64>, count: usize) -> Duration {
    Duration::from_secs(
        90.max(
            seconds
                .unwrap_or(0)
                .saturating_mul(count as u64)
                .saturating_add(30),
        ),
    )
}

impl Plan<'_> {
    fn verify(&self) -> Result<(), Error> {
        let scope = self.scope;
        scope.initial().ok_or_else(conflict)?;
        if !matches!(run::shutdown_environment(scope.selection),Some((env,None)) if env==self.env) {
            return Err(conflict());
        }
        self.engine
            .verify(&scope.client())
            .map_err(|msg| Error::Reported("E_DOCKER_UNAVAILABLE", msg))?;
        scope.initial().ok_or_else(conflict)
    }

    fn compose(&self, args: &[&str]) -> Result<Command, Error> {
        let scope = self.scope;
        let name =
            (self.pinned || scope.selection.instance.branch.is_some()).then_some(scope.project);
        let mut cmd = scope.client().compose(name);
        for profile in &self.profiles {
            cmd.args(["--profile", profile]);
        }
        cmd.envs(&self.env).args(args);
        Ok(Program::prepare(&cmd).ok_or_else(conflict)?.into_command())
    }

    fn list(&self, full: bool) -> Result<String, Error> {
        let args: &[&str] = if full {
            &["ps", "--all", "--no-trunc", "--format", "json"]
        } else {
            &["ps", "--all", "--format", "json"]
        };
        let mut command = self.compose(args)?;
        ownership::listing(&mut command, self.scope.signal, true)
    }

    fn owned(&self) -> Result<(), Error> {
        self.verify()?;
        if self.pinned {
            ownership::require(
                &self.list(true)?,
                &self.scope.selection.project.dir,
                &[],
                "stop",
            )?;
            self.verify()?;
        }
        Ok(())
    }

    fn observed(&self) -> Result<Vec<Container>, String> {
        self.list(true)
            .and_then(|s| Container::decode(&s))
            .map_err(|e| match e {
                Error::Compose(s) => s,
                Error::Closed(_, s) => s.to_owned(),
                _ => "docker compose ps failed".to_owned(),
            })
    }

    fn networks(&self) -> Result<Vec<String>, String> {
        let scope = self.scope;
        let label = format!("label=com.docker.compose.project={}", scope.project);
        let mut command = scope
            .docker(
                &["network", "ls", "--filter", &label, "--format", "{{.Name}}"],
                &[],
            )
            .map_err(|_| "docker network ls failed")?;
        let reply = Task::capture(&mut command, &[], scope.signal, Duration::from_secs(15))
            .map_err(|e| match e.kind() {
                io::ErrorKind::TimedOut => "docker network ls timed out",
                _ => "docker network ls failed",
            })?;
        if !reply.status.success() {
            return Err(match reply.status.code() {
                Some(124) => "docker network ls timed out".into(),
                Some(exit) => format!("docker network ls failed (exit {exit})"),
                None => "docker network ls failed".into(),
            });
        }
        let raw = std::str::from_utf8(&reply.stdout)
            .map_err(|_| "docker network ls printed unreadable output")?;
        let mut names = vec![];
        for name in raw.lines().map(settings::trim).filter(|s| !s.is_empty()) {
            if !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            {
                return Err("docker network ls printed an unexpected entry".into());
            }
            names.push(name.to_owned())
        }
        names.sort_by(|a, b| output::locale_cmp(a, b));
        names.dedup();
        Ok(names)
    }
    fn down(
        &self,
        revision: &mut mutation::Revision,
        count: usize,
    ) -> Result<(i32, Option<u64>), Error> {
        let timeout = self.timeout.map(|n| n.to_string());
        let mut args = vec!["down"];
        if let Some(n) = timeout.as_deref() {
            args.extend(["--timeout", n])
        }
        let mut command = self.compose(&args)?;
        self.verify()?;
        let mut task = revision.spawn(&mut command, Kind::Follow, || self.scope.initial())?;
        let limit = cap(self.timeout, count);
        loop {
            if interrupted_exit(self.scope.signal).is_some() {
                return Err(conflict());
            }
            if task.elapsed() >= limit {
                return Ok((124, Some(limit.as_secs())));
            }
            if let Some(status) = task.poll_stream(|_, _| Ok(())).map_err(|_| conflict())? {
                return Ok((status.code().ok_or_else(conflict)?, None));
            }
        }
    }

    fn finish(&self, revision: &mut mutation::Revision) -> Result<(), Error> {
        let scope = self.scope;
        let first = self.observed();
        self.verify()?;
        let ids = first
            .as_ref()
            .ok()
            .into_iter()
            .flatten()
            .filter(|row| row.owned(scope))
            .map(|row| row.id.clone())
            .collect::<Vec<_>>();
        if ids.is_empty() {
            return Remaining::observe(scope, first, Ok(vec![])).confirm();
        }
        let timeout = self.timeout.map(|v| v.to_string());
        let mut stop = vec!["stop"];
        if let Some(value) = timeout.as_deref() {
            stop.extend(["-t", value])
        }
        // A daemon change after a stop must never redirect the removal.
        for (args, limit) in [
            (
                stop,
                Duration::from_secs(600).max(cap(self.timeout, ids.len())),
            ),
            (vec!["rm"], Duration::from_secs(15)),
        ] {
            let mut cmd = scope.docker(&args, &ids)?;
            self.verify()?;
            let _ = scope.dispatch(revision, &mut cmd, limit)?;
        }
        self.owned()?;
        let (exit, timeout) = self.down(revision, 1)?;
        self.verify()?;
        let remaining = Remaining::observe(scope, self.observed(), self.networks());
        self.verify()?;
        if exit != 0 {
            return Err(remaining.retry_failure(exit, timeout));
        }
        remaining.confirm()
    }

    fn run(&self) -> Result<io::Result<ExitCode>, Error> {
        let scope = self.scope;
        self.owned()?;
        let remotes = if scope.selection.compose.settings["remotes"]
            .as_object()
            .is_some_and(|v| !v.is_empty())
        {
            Targets::shutdown(
                scope.selection,
                scope.project,
                &self.list(false)?,
                scope.signal,
            )?
        } else {
            Targets::default()
        };
        let scope = &Scope {
            remotes: &remotes,
            ..*scope
        };
        let before = scope.hooks.has_down_before();
        let mut warning = self
            .completion
            .interruption(scope, || self.list(false), None, before)?;
        scope.mark_helpers_stopping()?;
        scope.hooks(Phase::DownBefore, None, || self.owned())?;
        if before {
            self.verify()?;
            warning = self.completion.interruption(
                scope,
                || self.list(false),
                warning.as_ref(),
                false,
            )?;
        }
        let mut running = vec![];
        if scope.cmd.flag("json") || self.timeout.is_some_and(|n| n > 0) {
            for row in Container::decode(&self.list(false)?)? {
                if row.state == "running" && !row.one_off {
                    running.push(row.name)
                }
            }
            running.sort();
            running.dedup();
        }
        self.owned()?;
        let mut revision = scope.begin()?;
        scope.phase("stopping")?;
        let since = output::now();
        let (exit, timeout) = self.down(&mut revision, running.len())?;
        self.verify()?;
        if exit != 0 {
            let mut detail = json!({"exitCode":exit});
            let message = match timeout {
                Some(seconds) => {
                    detail["timedOut"] = json!(true);
                    detail["capMs"] = json!(seconds * 1000);
                    format!(
                        "docker compose down reached its {seconds}s cap before finishing. Pass --timeout <seconds> or set compose.downTimeoutSeconds, and check services that ignore SIGTERM."
                    )
                }
                None => format!("docker compose down failed (exit {exit})"),
            };
            return Err(Error::Lifecycle {
                code: "E_COMPOSE_FAILED",
                message,
                detail,
                exit,
            });
        }
        self.finish(&mut revision)?;
        scope.phase("stopped")?;
        scope.hooks.controller.stop(scope, || {
            revision.check().ok_or_else(conflict)?;
            self.verify()
        })?;
        revision.check().ok_or_else(conflict)?;
        self.verify()?;
        scope.release_helpers(|| {
            revision.check().ok_or_else(conflict)?;
            self.verify()
        })?;
        let until = output::now().max(since.clone());
        let waits = events::collect(scope, &[], &since, &until).unwrap_or_default();
        self.verify()?;
        revision.retire(scope).ok_or_else(conflict)?;
        scope.hooks(Phase::DownAfter, None, || {
            revision.check().ok_or_else(conflict)?;
            scope.valid().ok_or_else(conflict)?;
            self.engine.verify(&scope.client()).map_err(Error::Usage)
        })?;
        if !scope.cmd.flag("json") {
            let mut text = format!(
                "✓ services  stopped · {}",
                output::duration(scope.start.elapsed().as_secs_f64())
            );
            for (service, ms) in waits {
                let delay = output::duration(ms as f64 / 1000.0);
                text.push_str(&format!("\n! kill timeout  {service} ({delay}) did not exit on its stop signal\nHandle SIGTERM / stop_signal (or use init: true / exec form) or set a shorter stop_grace_period / shutdown.grace."));
            }
            return Ok(stream::line(io::stdout(), &text, scope.signal));
        }
        let mut data =
            scope.data(json!({"started":[],"completed":[],"stopped":running,"failed":[]}));
        if let Some(warning) = warning {
            warning.report(&mut data);
        }
        data["cacheVolumesRemoved"] = json!([]);
        if !waits.is_empty() {
            data["killTimeouts"] = Value::Array(
                waits
                    .into_iter()
                    .map(|(service, ms)| json!({"service":service,"waitMs":ms}))
                    .collect(),
            );
        }
        Ok(scope.result(data))
    }
}
