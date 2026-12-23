use super::*;
use std::collections::BTreeMap;

const NO_DOCKER: &str = "This machine has no `docker` command, and Hack's Compose runtime needs Docker Engine with Docker Compose v2. Install them, or turn on the Docker option of the cloud or sandbox environment you are in, then check with `docker info` and `docker compose version` and retry. Without a container engine, Hack still resolves the project's env and runs host commands with it: `hack env exec --service <service> -- <command>` and `hack env explain <key> --service <service>`. See https://hack.foo/docs/v5/guides/cloud-environments";
use crate::compose::NO_COMPOSE;

/// A missing inventory suppresses the advisory, never changes the target.
pub(super) fn retarget_warning(scope: &Scope) -> Option<String> {
    use std::collections::BTreeSet;
    let dir = scope.selection.project.dir.canonicalize().ok()?;
    let mut groups = BTreeMap::<String, BTreeSet<String>>::new();
    for row in crate::compose::inventory::copies_on(&scope.client()).ok()? {
        if interrupted_exit(scope.signal).is_some() {
            return None;
        }
        if row.project == scope.project
            || !target::valid(&row.project)
            || !row.dir.canonicalize().is_ok_and(|path| path == dir)
        {
            continue;
        }
        let states = groups.entry(row.project).or_default();
        let state = settings::trim(&row.state).to_ascii_lowercase();
        if matches!(
            state.as_str(),
            "created" | "paused" | "restarting" | "running"
        ) {
            states.insert(state);
        }
    }
    // A stopped container can still identify a running checkout-local helper.
    for (project, states) in &mut groups {
        if interrupted_exit(scope.signal).is_some() {
            return None;
        }
        if !states.contains("running")
            && crate::compose::inventory::processes(project, &dir, scope.signal)
                .iter()
                .any(|(_, row)| row.base["State"] == "running")
        {
            states.insert("running".into());
        }
    }
    groups.retain(|_, states| !states.is_empty());
    if groups.is_empty() {
        return None;
    }
    let mut entries = groups.into_iter().collect::<Vec<_>>();
    entries.sort_by(|a, b| output::locale_cmp(&a.0, &b.0));
    let existing = entries
        .into_iter()
        .map(|(name, states)| {
            let states = states.into_iter().collect::<Vec<_>>().join(", ");
            format!(r#""{name}" ({states})"#)
        })
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!(
        r#"This worktree already owns {existing}; auto-targeting new instance "{}". Pass --branch <name> to target an existing instance explicitly."#,
        scope.project
    ))
}

pub(super) fn preflight(scope: &Scope, files: &Startup) -> Result<(), Error> {
    use crate::compose::{docker, status};
    let checks = [
        (
            "docker version",
            vec!["version", "--format", "{{.Server.Version}}"],
            None,
        ),
        (
            "docker compose version",
            vec!["compose", "version", "--short"],
            None,
        ),
    ];
    let networks = networks::shared(scope)?.into_iter().map(|network| {
        (
            "docker network inspect",
            vec!["network", "inspect", "--format", "{{.Name}}", network],
            Some(network),
        )
    });
    for (name, args, network) in checks.into_iter().chain(networks) {
        scope.initial().ok_or_else(conflict)?;
        let missing = || Error::Closed("E_DOCKER_UNAVAILABLE", NO_DOCKER);
        let mut command = scope.docker(&args, &[]).map_err(|_| missing())?;
        let reply = docker::read(
            &mut command,
            scope.signal,
            Instant::now() + Duration::from_secs(20),
        );
        let absent = network.filter(|_| {
            reply
                .as_ref()
                .is_ok_and(|r| r.stderr.to_ascii_lowercase().contains("not found"))
        });
        let (code, message) = match reply {
            Ok(result) if result.code == 0 => continue,
            Ok(result) => {
                let values = files
                    .environment()
                    .values()
                    .map(String::as_str)
                    .collect::<Vec<_>>();
                status::engine_failure(&result, &values)
            }
            Err(e) if e.kind() == io::ErrorKind::TimedOut => (
                "E_DOCKER_UNAVAILABLE",
                format!(
                    "{name} did not finish within Hack's inspection time limit, so it was stopped. The Docker engine may be hung or heavily loaded; check `docker info` and retry."
                ),
            ),
            Err(_) => return Err(missing()),
        };
        if code == "E_DOCKER_UNAVAILABLE"
            || (code == "E_PERMISSION" && message.starts_with("Permission denied connecting"))
        {
            return Err(Error::Reported(
                code,
                message.replacen(
                    "docker compose ps did not finish",
                    &format!("{name} did not finish"),
                    1,
                ),
            ));
        }
        if let Some(network) = absent {
            return Err(Error::Lifecycle {
                code: "E_GLOBAL_INFRA_DOWN",
                message: format!(
                    "This project joins Hack's shared network {network}, which does not exist on this Docker engine yet. Run `hack global install` once on this machine to create it and start Hack's proxy, then retry. Creating the network and starting the proxy need no sudo; its DNS and certificate trust steps can ask for it and can be skipped."
                ),
                detail: json!({"network":network,"next":"hack global install"}),
                exit: 1,
            });
        }
        if name == "docker compose version" {
            return Err(Error::Closed("E_DOCKER_UNAVAILABLE", NO_COMPOSE));
        }
    }
    Ok(())
}

pub(super) fn proxy(scope: &Scope) -> Result<(), Error> {
    let cfg = &scope.selection.compose.settings;
    if cfg.pointer("/internal/dns") == Some(&Value::Bool(false))
        && cfg.pointer("/internal/tls") == Some(&Value::Bool(false))
        && !networks::shared(scope)?.contains("hack-dev")
    {
        return Ok(());
    }
    let mut cmd = scope.docker(
        &[
            "ps",
            "--all",
            "--filter",
            "label=com.docker.compose.project=hack-dev-proxy",
            "--filter",
            "label=com.docker.compose.oneoff=False",
            "--format",
            r#"{{.Label "com.docker.compose.service"}} {{.State}}"#,
        ],
        &[],
    )?;
    let Ok(output) = Task::capture(&mut cmd, &[], scope.signal, Duration::from_secs(5)) else {
        return Ok(());
    };
    if !output.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let has = |key: &str, state: &str| {
        let expected = format!("{key} {state}");
        text.lines().any(|row| settings::trim(row) == expected)
    };
    let stopped = ["caddy", "coredns"]
        .into_iter()
        .filter(|s| {
            !has(s, "running")
                && ["exited", "dead", "created"]
                    .iter()
                    .any(|state| has(s, state))
        })
        .collect::<Vec<_>>();
    if stopped.is_empty() {
        return Ok(());
    }
    Err(Error::Reported(
        "E_GLOBAL_INFRA_DOWN",
        format!(
            "Global proxy is stopped ({}). Run `hack global up`, then retry.",
            stopped.join(", ")
        ),
    ))
}

type Snapshot = indexmap::IndexMap<String, BTreeMap<String, State>>;
enum State {
    Running,
    Completed,
    Pending,
    Failed,
}

fn snapshot(text: &str, requested: &[&str], rules: &completion::Rules) -> Result<Snapshot, Error> {
    let mut items = Snapshot::new();
    for row in ownership::rows(text)? {
        if (!requested.is_empty()
            && !row["Service"]
                .as_str()
                .is_some_and(|s| requested.contains(&s)))
            || ownership::label(&row["Labels"], "com.docker.compose.oneoff")
                .is_some_and(|v| v.eq_ignore_ascii_case("true"))
        {
            continue;
        }
        let name = row["Service"]
            .as_str()
            .filter(|s| crate::compose::service_name(s))
            .ok_or_else(conflict)?;
        let id = row["ID"].as_str().unwrap_or_default();
        let state = match row["State"]
            .as_str()
            .ok_or_else(conflict)?
            .to_ascii_lowercase()
            .as_str()
        {
            "running" => State::Running,
            "created" | "restarting" | "" => State::Pending,
            "exited"
                if rules.completed.contains(name)
                    && (row["ExitCode"].as_i64() == Some(0)
                        || row["ExitCode"]
                            .as_str()
                            .is_some_and(|s| settings::trim(s).parse::<i32>() == Ok(0))) =>
            {
                State::Completed
            }
            _ => State::Failed,
        };
        if items
            .entry(name.to_owned())
            .or_default()
            .insert(id.to_owned(), state)
            .is_some()
        {
            return Err(conflict());
        }
    }
    Ok(items)
}

#[derive(Default)]
pub(super) struct Started {
    pub running: Vec<String>,
    pub completed: Vec<String>,
}

impl Started {
    pub fn render(&self, width: usize) -> String {
        let mut lines = vec![];
        for name in &self.completed {
            lines.push(format!("✓ services  {name:width$}  completed"));
        }
        for name in &self.running {
            lines.push(format!("✓ services  {name:width$}  up"));
        }
        lines.join("\n")
    }
}
impl Plan<'_> {
    /// Confirm replica membership on two independent listings. A service
    /// that disappeared during replacement remains pending, even if all
    /// its siblings are running.
    pub(super) fn observe(&self, deadline: Instant) -> Result<Started, Error> {
        let scope = self.scope;
        let mut previous: Option<Snapshot> = None;
        let mut seen = indexmap::IndexSet::new();
        loop {
            let mut cmd = self.compose(&[], &["ps", "--all", "--format", "json"])?;
            self.verify()?;
            let reply = ownership::listing(&mut cmd, scope.signal, true);
            self.verify()?;
            let mut rows = snapshot(&reply?, scope.requested, self.completion)?;
            if !self.files.targets().is_empty() {
                rows.retain(|key, _| self.files.targets().contains(key));
                seen.extend(self.files.targets().iter().cloned());
            }
            seen.extend(rows.keys().cloned());
            let mut pending = rows.is_empty();
            let mut stable = !rows.is_empty();
            let mut started = Started::default();
            let mut failed = vec![];
            for name in &seen {
                let Some(items) = rows.get(name) else {
                    pending = true;
                    failed.push(name.clone());
                    continue;
                };
                let settled = !items.contains_key("")
                    && previous
                        .as_ref()
                        .and_then(|p| p.get(name))
                        .is_some_and(|p| p.keys().eq(items.keys()));
                stable &= settled;
                pending |= items.contains_key("")
                    || items.values().any(|state| matches!(state, State::Pending));
                if !settled {
                    failed.push(name.clone());
                    continue;
                }
                for state in items.values() {
                    match state {
                        State::Running => started.running.push(name.clone()),
                        State::Completed => started.completed.push(name.clone()),
                        State::Pending | State::Failed => failed.push(name.clone()),
                    }
                }
            }
            if stable && !pending && failed.is_empty() {
                return Ok(started);
            }
            if (stable && !pending) || (previous.is_some() && Instant::now() >= deadline) {
                failed.sort();
                let project = selected_name(scope)
                    .map(str::to_owned)
                    .or_else(|| crate::project::slug(scope.selection.project.label()))
                    .unwrap_or_default();
                let message = if failed.is_empty() {
                    format!(
                        "Startup incomplete for {}: Compose reported no services after startup",
                        project
                    )
                } else {
                    format!(
                        "Startup incomplete for {}: {} did not reach running or successful completion",
                        project,
                        failed.join(", ")
                    )
                };
                let mut detail = json!({"running":started.running,"completed":started.completed,"failed":failed});
                if !scope.requested.is_empty() && scope.cmd.path == "restart" {
                    detail = json!({"services":scope.requested});
                } else if seen.is_empty() {
                    detail["inspection"] = json!("no_services_reported");
                }
                return Err(Error::Lifecycle {
                    code: "E_STARTUP_INCOMPLETE",
                    message,
                    detail,
                    exit: 1,
                });
            }
            if previous.is_some() && pending {
                std::thread::sleep(
                    Duration::from_millis(100)
                        .min(deadline.saturating_duration_since(Instant::now())),
                );
            }
            previous = Some(rows);
        }
    }
}
