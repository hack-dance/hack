//! Start persistent before-hooks in declaration order, then the named
//! processes. Never infer liveness from the PID in the project journal.
use super::*;
use hack_lifecycle_supervisor::protocol::{Process, Receipt};
use hack_runtime_core::Hex;
use sha2::{Digest, Sha256};
use std::{env, os::unix::fs::MetadataExt, path::PathBuf};

pub(super) fn running(status: &Receipt, name: &str) -> bool {
    status.live_process_names.iter().any(|n| n == name)
        && status
            .processes
            .iter()
            .any(|s| supervisor::name(s) == name && s.phase == "running")
}

fn environment(env: &Values, engine: crate::config::Engine) -> Option<Values> {
    let mut cmd = process::tool("/bin/sh");
    if engine == crate::config::Engine::Native {
        crate::native::lifecycle_child(&mut cmd)?;
    }
    cmd.envs(env);
    for name in process::KEY_MATERIAL {
        cmd.env_remove(name);
    }
    resolved(&cmd)
}

pub(in crate::compose::lifecycle) fn resolved(cmd: &std::process::Command) -> Option<Values> {
    let mut data = std::env::vars_os().collect::<std::collections::BTreeMap<_, _>>();
    for (name, value) in cmd.get_envs() {
        if let Some(value) = value {
            data.insert(name.into(), value.into());
        } else {
            data.remove(name);
        }
    }
    data.into_iter()
        .map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

pub(in crate::compose::lifecycle) fn runner(config: &Value) -> Option<bool> {
    match env::var_os("HACK_LIFECYCLE_RUNNER")
        .as_deref()
        .map(|v| v.to_str())
        .unwrap_or_else(|| {
            config
                .pointer("/lifecycle/runner")
                .map_or(Some("mux"), Value::as_str)
        })? {
        "mux" => Some(false),
        "supervisor" => Some(true),
        _ => None,
    }
}

fn owner_root(dir: &Path, entry: &Value) -> Option<PathBuf> {
    let root = supervisor::root(dir, entry)?;
    let servers = root.parent()?;
    // Direct startup can precede project registration or the first
    // activity entry. Use the same parent checks as a registry writer.
    let home = crate::project::registration::directory(servers.parent()?, true)?;
    home.ensure_child(c"lifecycle-supervisors").ok()?;
    let folder = Directory::hold(servers, true)?;
    let key = CString::new(root.file_name()?.to_str()?).ok()?;
    folder.ensure_child(&key).ok()?;
    Directory::hold(&root, true)?;
    folder.check()?;
    home.check()?;
    Some(root)
}

fn new_entry(scope: &ProcessContext, hash: &str) -> Option<Value> {
    let branch = scope.branch;
    let suffix = branch.map(|b| format!("-{b}")).unwrap_or_default();
    let mut row = json!({
        "projectName":scope.base,"branch":branch,"composeProject":scope.project,
        "sessionName":format!("{}--lifecycle{suffix}",scope.base),"backend":"supervisor",
        "ownershipToken":process::uuid().ok()?,"cleanupEpoch":process::uuid().ok()?,
        "definitionHash":hash,"processes":[],"supervisorLaunchAttempted":false,
    });
    row["supervisorRoot"] = json!(owner_root(&scope.checkout.dir, &row)?);
    Some(row)
}

impl Lease<'_> {
    fn decide(&self, hash: &str) -> Result<(), Error> {
        if self.owner.decided.get() {
            return Ok(());
        }
        let existing = self.owner.entry.borrow().clone();
        if let Some(mut row) = existing {
            let status = supervisor::observe(self.dir, &row, self.signal).ok_or_else(refused)?;
            self.check_owner()?;
            if !status.unknown_process_names.is_empty() {
                return Err(refused());
            }
            let processes = row["processes"].as_array().ok_or_else(refused)?;
            let adopt = row["definitionHash"] == hash
                && !processes.is_empty()
                && processes.iter().all(|p| {
                    p["name"]
                        .as_str()
                        .is_some_and(|name| running(&status, name))
                });
            if adopt {
                row["cleanupEpoch"] = json!(process::uuid().map_err(|_| conflict())?);
                self.save(Some(row))?;
            } else {
                self.stop()?;
            }
        }
        self.owner.decided.set(true);
        Ok(())
    }

    fn start(&self, process: Process) -> Result<(), Error> {
        let name = process.display_name.as_deref().ok_or_else(refused)?;
        let mut row = self.owner.entry.borrow().clone().ok_or_else(conflict)?;
        let existing = supervisor::observe(self.dir, &row, self.signal).ok_or_else(refused)?;
        self.check_owner()?;
        if !existing.unknown_process_names.is_empty() {
            return Err(refused());
        }
        if running(&existing, name) {
            return self.check();
        }
        if existing.live_process_names.iter().any(|v| v == name)
            || row["processes"]
                .as_array()
                .ok_or_else(refused)?
                .iter()
                .any(|p| p["name"] == name)
        {
            return Err(refused());
        }
        let log = self
            .dir
            .join(".internal/lifecycle")
            .join(format!("{}.log", self.project.to_ascii_lowercase()));
        let meta = log.symlink_metadata().map_err(|_| conflict())?;
        if !meta.is_file()
            || meta.nlink() != 1
            || meta.mode() & 0o7777 != 0o600
            || meta.uid() != unsafe { libc::getuid() }
        {
            return Err(conflict());
        }
        row["supervisorLaunchAttempted"] = json!(true);
        self.save(Some(row.clone()))?;
        row = self.owner.entry.borrow().clone().ok_or_else(conflict)?;
        let receipt = supervisor::launch(
            self.dir,
            &row,
            process,
            &log,
            existing.live_process_names.is_empty(),
            self.signal,
            || self.check().ok(),
        )
        .ok_or_else(refused)?;
        row["supervisorPid"] = json!(receipt.supervisor_pid);
        row["processes"] = Value::Array(
            receipt
                .processes
                .iter()
                .map(|p| {
                    let name = supervisor::name(p);
                    let mut recorded = json!({"name":name,"windowName":name,"logPath":log,
                "processGroupId":p.process_group_id,"guardPid":p.guard_pid,
                "guardStartTime":p.guard_start_time,"bootId":p.boot_id});
                    if let Some(pid) = p.command_pid {
                        recorded["commandPid"] = json!(pid);
                    }
                    recorded
                })
                .collect(),
        );
        self.save(Some(row))
    }
}

impl Controller {
    pub(in crate::compose::lifecycle) fn start_process(
        &self,
        scope: &ProcessContext,
        step: &CommandSpec,
        env: &Values,
        protected: &[String],
    ) -> Result<(), Error> {
        let hash = fingerprint::hash(scope.up, scope.processes, env, scope.overlay)
            .ok_or_else(conflict)?;
        let vars = environment(env, scope.engine).ok_or_else(conflict)?;
        let mask_environment = env
            .iter()
            .filter(|(key, value)| {
                vars.contains_key(*key) && !value.is_empty() && protected.contains(value)
            })
            .map(|(key, _)| key.clone())
            .collect();
        let process = Process {
            name: format!("service-{:x}", Hex(Sha256::digest(step.service.as_bytes()))),
            display_name: Some(step.service.clone()),
            argv: vec!["/bin/sh".into(), "-c".into(), step.text.clone()],
            cwd: scope.checkout.root.join(step.cwd.as_deref().unwrap_or("")),
            env: vars,
            mask_environment,
        };
        self.start_prepared(scope, step, env, process, &hash)
    }

    pub(in crate::compose::lifecycle) fn start_prepared(
        &self,
        scope: &ProcessContext,
        step: &CommandSpec,
        session_env: &Values,
        process: Process,
        hash: &str,
    ) -> Result<(), Error> {
        process.validate().map_err(|_| refused())?;
        if !scope.checkout.unchanged() {
            return Err(conflict());
        }
        journal::prepare(scope).ok_or_else(conflict)?;
        self.with_lease(
            &scope.checkout.dir,
            scope.project,
            scope.signal,
            scope.verify,
            |lease| {
                if !runner(scope.config).ok_or_else(conflict)? {
                    return lease.start_mux(scope, hash, step, session_env, process);
                }
                if self
                    .entry
                    .borrow()
                    .as_ref()
                    .is_some_and(|r| r["backend"] == "tmux")
                {
                    lease.stop()?;
                }
                lease.decide(hash)?;
                if lease.external(scope, step)? {
                    return Ok(());
                }
                if !self.active() {
                    let entry = new_entry(scope, hash).ok_or_else(refused)?;
                    self.created.set(true);
                    lease.save(Some(entry))?;
                }
                lease.start(process)
            },
        )
    }
}
