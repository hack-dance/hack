//! Scoped command journals. No project retarget, stale generation or supplied
//! command id may cause a read from a different checkout or branch.
mod admission;
mod capture;
mod channel;
pub(crate) mod direct;
pub(crate) mod mask;
mod policy;
mod route;
mod start;
mod supervisor;
pub(crate) use channel::{ARG, worker};
pub(crate) use start::Plan;

pub(crate) fn sweep(home: &std::path::Path) {
    if let Ok(real) = home.canonicalize() {
        store::prune(
            &real.join("commands"),
            recovery::now(),
            &std::sync::atomic::AtomicUsize::new(0),
        );
    }
}

mod cancel;
mod files;
mod format;
mod identity;
mod inspect;
mod read;
mod recovery;
mod request;
pub(crate) use request::{Pending, preflight};
mod stop;
mod store;
mod writer;

use crate::{
    cli::{Invocation, VERSION},
    compose, config, inputs, output,
    process::{QuitSignals, interrupted_exit},
    project::Project,
    saved::{Directory, Record},
    settings,
};
use format::{Meta, millis};
use std::{io, path::PathBuf, process::ExitCode};

pub(crate) const ADMISSION_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

struct Journal {
    store: Directory,
    path: PathBuf,
    dir: Directory,
    record: Record,
    meta: Meta,
}

fn not_found(machine: bool) -> io::Result<ExitCode> {
    output::failure(
        machine,
        "E_COMMAND_NOT_FOUND",
        "No background command with this id exists for the selected project and instance.",
    )
}
fn expired(machine: bool) -> io::Result<ExitCode> {
    output::failure(
        machine,
        "E_RESULT_EXPIRED",
        "This background command's result has expired and its output was removed.",
    )
}
fn permission(machine: bool) -> io::Result<ExitCode> {
    output::failure(
        machine,
        "E_PERMISSION",
        "A background command record is not a private regular file; it was not read.",
    )
}

pub fn run(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    let machine = cmd.flag("json");
    let project = Project::select(cmd).ok()?;
    // Match the legacy selector before reading or pruning the journal. A
    // matching command id does not grant access from an authored checkout.
    match config::legacy::inspect_root(&project.root)? {
        inputs::Format::Native => return Some(inputs::legacy_only(machine)),
        inputs::Format::Conflict => return Some(inputs::conflict(machine)),
        inputs::Format::Legacy => {}
    }
    let config = config::legacy::read(&project.dir)?.ok()?;
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    let instance = compose::Instance::select(cmd, &project, &config, signal);
    if let Some(exit) = interrupted_exit(signal) {
        return Some(Ok(exit));
    }
    let instance = instance?;
    let home = settings::activated_cli_home()
        .ok()?
        .or_else(settings::home)?;
    let id = cmd.value("@commandId")?;
    let root = home.join("commands");
    let fail = |result| {
        instance.notice();
        Some(result)
    };
    if inputs::absent(&root) {
        return fail(not_found(machine));
    }
    let root = home.canonicalize().ok()?.join("commands");
    let now = millis(&output::now())?;
    store::prune(&root, now, signal);
    let journal = match Journal::load(&root, id) {
        Ok(journal) => journal,
        Err(store::Problem::Absent) => return fail(not_found(machine)),
        Err(store::Problem::Private) => return fail(permission(machine)),
        Err(store::Problem::Version(writer, version)) => {
            return fail(output::failure(
                machine,
                "E_JOURNAL_VERSION",
                &format!(
                    "This background command was recorded by Hack {writer} in journal format {version}; this Hack ({VERSION}) reads format 1. Use the newer Hack to read it."
                ),
            ));
        }
    };
    if journal.meta.project_root != project.root.to_str()?
        || journal.meta.instance_id != instance.branch.as_deref().unwrap_or("@base")
    {
        return fail(not_found(machine));
    }
    if !inputs::absent(&journal.path.join("expired.json")) {
        return fail(expired(machine));
    }
    let Ok(events) = journal.events() else {
        return fail(permission(machine));
    };
    let end = events.iter().find(|e| e.ended());
    if let Some(e) = end
        && journal.due(e, now)
    {
        return fail(
            match journal.locked().and_then(|_lock| journal.expire(e, now)) {
                Ok(()) => expired(machine),
                Err(_) => permission(machine),
            },
        );
    }
    if !project.unchanged() || journal.current().is_err() {
        return fail(permission(machine));
    }
    instance.notice();
    let result = match cmd.path.as_str() {
        "commands show" => journal
            .refresh(signal)
            .and_then(|(events, owner)| inspect::show(&journal, &events, owner, machine)),
        "commands cancel" => journal.cancel(machine, signal),
        _ => read::run(cmd, &journal, events, signal),
    };
    Some(match result {
        _ if interrupted_exit(signal).is_some() => {
            Ok(interrupted_exit(signal).unwrap_or(ExitCode::FAILURE))
        }
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => permission(machine),
        other => other,
    })
}
