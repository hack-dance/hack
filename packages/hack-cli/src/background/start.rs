//! Run admission only after resolving the selected Compose operation.
//! A durable receipt or a partial launch never falls through to another CLI.
use super::{
    Journal,
    admission::{bounded, token},
    channel,
    format::{Meta, Redaction},
    policy::Policy,
    request::{Failure, Reply, Request},
    route::{Launch, Route},
};
use crate::{
    cli::{Invocation, VERSION},
    output,
    process::interrupted_exit,
    project::Project,
    settings,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    path::PathBuf,
    process::Command,
    sync::atomic::AtomicUsize,
};

fn caller() -> String {
    if let Some(name) = settings::var("HACK_COMMAND_CALLER") {
        let name = settings::trim(&name);
        if !name.is_empty() && name.encode_utf16().count() <= 128 {
            return name.into();
        }
    }
    // SAFETY: getsid(0) queries our own session.
    let id = unsafe { libc::getsid(0) };
    if id > 0 {
        format!("cli:session-{id}")
    } else {
        "cli:unknown".into()
    }
}

fn from_file() -> bool {
    let mut info = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: fstat populates the entire output on success.
    if unsafe { libc::fstat(libc::STDIN_FILENO, info.as_mut_ptr()) } != 0 {
        return false;
    }
    let info = unsafe { info.assume_init() };
    info.st_mode & libc::S_IFMT == libc::S_IFREG && info.st_size > 0
}

pub(crate) struct Plan {
    request: Request,
    project_id: String,
    cwd: PathBuf,
    route: Route,
    env: BTreeMap<String, String>,
    mask: Vec<String>,
}
fn inherited() -> Option<BTreeMap<String, String>> {
    env::vars_os()
        .map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

impl Plan {
    pub fn direct(
        cmd: &Invocation,
        project: &Project,
        branch: Option<&str>,
        name: &str,
        receipt: String,
    ) -> Option<Self> {
        // The Hack child resolves managed layers itself. Keep its key
        // material on the existing private delivery channel, out of launch.json.
        let mut env = inherited()?;
        env.remove("HACK_BACKGROUND_EXIT_CONFIRMED_FILE");
        env.remove("BUN_OPTIONS");
        env.remove("BUN_RUNTIME_TRANSPILER_CACHE_PATH");
        Some(Self {
            request: Request::new(cmd, project, branch)?,
            project_id: crate::project::slug(name)?,
            cwd: project.dir.clone(),
            route: Route::Direct {
                origin: env::current_dir().ok()?,
                receipt,
            },
            env,
            mask: Vec::new(),
        })
    }
    pub fn prepare(
        cmd: &Invocation,
        project: &Project,
        branch: Option<&str>,
        project_id: &str,
        compose: &Command,
        values: &BTreeMap<String, String>,
    ) -> Option<Self> {
        let request = Request::new(cmd, project, branch)?;
        let cwd = compose.get_current_dir()?.to_owned();
        if cwd != project.dir {
            return None;
        }
        let mut env = inherited()?;
        for (key, value) in compose.get_envs() {
            let key = key.to_str()?;
            if let Some(value) = value {
                env.insert(key.to_owned(), value.to_str()?.to_owned());
            } else {
                env.remove(key);
            }
        }
        for key in crate::process::KEY_MATERIAL {
            env.remove(*key);
        }
        let compose = std::iter::once(compose.get_program())
            .chain(compose.get_args())
            .map(|s| s.to_str().map(String::from))
            .collect::<Option<Vec<_>>>()?;
        if compose.first()?.as_str() != "docker" || compose.get(1)?.as_str() != "compose" {
            return None;
        }
        let mask = values
            .values()
            .filter(|v| !v.is_empty())
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        Some(Self {
            request,
            project_id: crate::project::slug(project_id)?,
            cwd,
            route: Route::Compose(compose),
            env,
            mask,
        })
    }

    fn meta(&self, cmd: &Invocation, service: &str, policy: &Policy) -> Result<Meta, Failure> {
        let full = policy.capture == "full";
        let live = matches!(self.route, Route::Compose(_));
        Ok(Meta {
            format_version: 1,
            writer_version: VERSION.into(),
            command_id: format!("cmd_{}", token::<26>()?),
            generation: token::<8>()?,
            request_key: self.request.key.clone(),
            fingerprint: self.request.fingerprint.clone(),
            operation: cmd.path.clone(),
            backend: if live { "compose" } else { "native" }.into(),
            project_id: self.project_id.clone(),
            project_root: self.request.project_root.clone(),
            instance_id: self.request.instance.clone(),
            service: service.into(),
            argv: cmd.values("@cmd").map(String::from).collect(),
            workdir: cmd
                .value("workdir")
                .map(settings::trim)
                .filter(|s| !s.is_empty())
                .map(String::from),
            caller: caller(),
            accepted_at: output::now(),
            timeout_ms: policy.timeout,
            stall_after_ms: policy.stall,
            capture: policy.capture.clone(),
            retention_ms: policy.retention,
            live_output: if live { "available" } else { "unavailable" }.into(),
            stall_detection: if live && full {
                "available"
            } else {
                "unavailable"
            }
            .into(),
            redaction: Redaction {
                values: if full { self.mask.len() as u64 } else { 0 },
            },
        })
    }

    fn submit(
        self,
        cmd: &Invocation,
        skip: bool,
        signal: &AtomicUsize,
        verify: impl Fn() -> bool,
    ) -> Result<(Journal, bool), Failure> {
        if from_file() {
            return Err(Failure::new(
                "E_USAGE",
                "Background commands run with stdin closed; input redirected from a file would be ignored. Run the command in the foreground instead.",
            ));
        }
        let service = settings::trim(cmd.value("@service").ok_or_else(Failure::private)?);
        let policy = self.request.policy(&self.cwd)?;
        let count = self.mask.iter().filter(|v| v.len() >= 6).count();
        if policy.capture == "full" && count > 1024 {
            return Err(Failure::new(
                "E_USAGE",
                format!(
                    "This command's environment has {count} distinct values to redact; full capture supports at most 1024. Use --capture metadata (no output is stored) or run it in the foreground."
                ),
            ));
        }
        let meta = self.meta(cmd, service, &policy)?;
        let launch = Launch::new(cmd, self.cwd.clone(), self.route, service, &self.env, skip)?;
        let bytes = bounded(&launch)?;
        let input = channel::prepare(
            &meta,
            &bytes,
            self.env,
            if policy.capture == "full" {
                self.mask
            } else {
                vec![]
            },
        )?;
        let current = || verify() && self.request.policy(&self.cwd).is_ok_and(|p| p == policy);
        let (journal, reused) = self.request.accept(meta, &bytes, signal, &current)?;
        if !reused {
            match channel::launch(&journal, &input, signal, &current) {
                Ok(true) => (),
                Ok(false) => {
                    return Err(Failure::launch(
                        &journal.meta,
                        "The background supervisor did not start; the command was not run.",
                    ));
                }
                Err(_) => {
                    return Err(Failure::launch(
                        &journal.meta,
                        "The background supervisor did not acknowledge the launch. Check the command journal before retrying.",
                    ));
                }
            }
            journal.audit("start", None, None);
        }
        Ok((journal, reused))
    }

    pub fn start(
        self,
        cmd: &Invocation,
        skip: bool,
        signal: &AtomicUsize,
        verify: impl Fn() -> bool,
    ) -> Reply {
        let result = self.submit(cmd, skip, signal, verify);
        reply(result, cmd.flag("json"), signal)
    }
}

fn reply(result: Result<(Journal, bool), Failure>, machine: bool, signal: &AtomicUsize) -> Reply {
    if let Some(exit) = interrupted_exit(signal) {
        // The signal may have arrived after the supervisor acknowledged
        // launch, while we recorded the audit event. Never cancel a command
        // that a different request already started with the same key.
        if let Ok((journal, false)) = result {
            journal.mark_cancel()?;
        }
        return Ok(exit);
    }
    match result {
        Ok((journal, true)) => journal.reply(machine),
        Ok((journal, false)) => journal.meta.started(machine, false, "accepted"),
        Err(error) => error.show(machine),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::saved::Directory;
    use std::{fs, os::unix::fs::DirBuilderExt, process::ExitCode};

    #[test]
    fn interrupted_after_acknowledgement_cancels_only_a_new_command() {
        let (_scratch, project, root) = crate::saved::direct::tests::fixture();
        let id = "cmd_abcdefghijklmnopqrstuvwxyz";
        let dir = root.join(id);
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let meta = serde_json::json!({
            "commandId": id, "generation": "a1b2c3d4", "projectId": "sample",
            "projectRoot": project.root, "instanceId": "@base", "service": "web",
            "backend": "native", "operation": "exec", "argv": ["true"],
            "caller": "cli", "requestKey": "same-request", "fingerprint": "fixture",
            "writerVersion": VERSION, "formatVersion": 1, "workdir": null,
            "timeoutMs": 60000, "stallAfterMs": 0, "retentionMs": 60000,
            "capture": "metadata", "liveOutput": "unavailable",
            "stallDetection": "unavailable", "redaction": {"values": 0},
            "acceptedAt": output::now()
        });
        Directory::hold(&dir, true)
            .unwrap()
            .create_record(c"meta.json", &serde_json::to_vec(&meta).unwrap(), || Ok(()))
            .unwrap();
        let cancel = dir.join("cancel.json");
        for reused in [true, false] {
            let journal = Journal::load(&root, id).ok().unwrap();
            let signal = AtomicUsize::new(libc::SIGINT as usize);
            let exit = reply(Ok((journal, reused)), true, &signal).unwrap();
            assert_eq!(exit, ExitCode::from(130));
            assert_eq!(cancel.exists(), !reused);
        }
    }
}
