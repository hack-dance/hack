//! Start the actual command only after the parent has verified the pane and
//! published both process identities. No project payload goes through tmux.
use super::{child, failure::Tail, journal::Journal, *};
use hack_lifecycle_supervisor::protocol::{self, Process};
use serde::{Deserialize, Serialize};
use std::{
    env,
    ffi::OsString,
    os::{
        fd::OwnedFd,
        unix::{net::UnixStream, process::CommandExt},
    },
    path::PathBuf,
    process::Stdio,
};

pub(crate) const PANE: &str = "--internal-lifecycle-pane";
pub(crate) const COMMAND: &str = "--internal-lifecycle-command";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::compose::lifecycle) struct Job {
    pub process: Process,
    pub dir: PathBuf,
    pub project: String,
    pub window: String,
    pub session: String,
}

pub(crate) fn run(args: &[OsString]) -> Option<ExitCode> {
    match args {
        [arg] if arg == COMMAND => launch(),
        [arg, path] if arg == PANE => pane(Path::new(path)),
        _ => None,
    }
}

fn launch() -> Option<ExitCode> {
    let mut input = io::stdin();
    let process: Process = protocol::read(&mut input).ok()?;
    process.validate().ok()?;
    // The controller sends exact argument boundaries for authored exec.
    // Shell declarations already contain the explicit /bin/sh -c prefix.
    let (program, arguments) = process.argv.split_first()?;
    let mut command = Command::new(program);
    command
        .env_clear()
        .envs(&process.env)
        .current_dir(&process.cwd)
        .args(arguments)
        .stdin(Stdio::null());
    for name in process::KEY_MATERIAL {
        command.env_remove(name);
    }
    let error = command.exec();
    Some(ExitCode::from(if error.kind() == io::ErrorKind::NotFound {
        127
    } else {
        126
    }))
}

fn pane(path: &Path) -> Option<ExitCode> {
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    let mut control = UnixStream::connect(path).ok()?;
    let (mut sender, reader) = UnixStream::pair().ok()?;
    let mut cmd = Command::new(env::current_exe().ok()?);
    cmd.env_clear().arg(COMMAND);
    let mut task =
        Task::with_input(&mut cmd, Kind::Follow, Stdio::from(OwnedFd::from(reader))).ok()?;
    protocol::write(&mut control, &task.id()).ok()?;
    let job: Job = protocol::read(&mut control).ok()?;
    job.process.validate().ok()?;
    if !job.dir.is_absolute() || !crate::compose::valid_project(&job.project) {
        return None;
    }
    let service = job.process.display_name.as_deref()?;
    let mut journal = Journal::for_project(&job.dir, &job.project, service);
    let protected = job
        .process
        .mask_environment
        .iter()
        .map(|key| job.process.env.get(key).cloned())
        .collect::<Option<Vec<_>>>()?;
    let mask = Matcher::for_hooks(&protected);
    if interrupted_exit(signal).is_some() {
        return None;
    }
    protocol::write(&mut sender, &job.process).ok()?;
    drop(sender);
    journal.append(
        "meta",
        &format!(
            "[start] process launched in tmux:{}:{}",
            job.session, job.window
        ),
    );
    protocol::write(&mut control, &true).ok()?;
    drop(control);
    task.sweep_on_exit();
    let exit = child::pump(
        &mut task,
        signal,
        child::Stop::Persistent,
        child::Output::Separate,
        &mut journal,
        &mut Tail::default(),
        &mask,
    )
    .ok()?;
    journal.append("meta", &format!("[end] process exited: {exit}"));
    Some(ExitCode::from(exit as u8))
}
