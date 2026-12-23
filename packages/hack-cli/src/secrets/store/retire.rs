//! Retire a store only after a fresh eligibility check under the same
//! lock used by existing writers. An exclusive rename leaves the complete
//! original file in one location and never removes a replacement.
mod keys;
mod location;
use super::{Error, Result, cipher, document::Snapshot};
use crate::{
    cli::Invocation,
    launcher, output,
    process::{QuitSignals, interrupted_exit},
    prompt,
    registry_lock::wait,
    saved::Directory,
};
pub(crate) use location::selected as configured_paths;
use location::{Location, Readers};
use std::{
    ffi::CString,
    fmt::Write,
    io,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{Arc, atomic::AtomicUsize},
    time::Duration,
};

fn refuse(message: impl Into<String>) -> Error {
    Error::Refused(message.into())
}

fn visible(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_control() {
            let _ = write!(out, "\\x{:02x}", c as u32);
        } else {
            out.push(c);
        }
    }
    output::label(&out)
}

struct Request<'a> {
    start: &'a Path,
    global: PathBuf,
    signal: &'a Arc<AtomicUsize>,
    allow: bool,
}
#[derive(PartialEq)]
struct Plan {
    location: Location,
    data: Snapshot,
    readers: Readers,
    keys: keys::Keys,
}
impl Request<'_> {
    fn plan(&self) -> Result<Plan> {
        let location = location::resolve(self.start, &self.global)?;
        let path = &location.canonical;
        let data = Snapshot::read(path, cipher::LIMIT).ok_or(Error::Changed)?;
        if data.bytes.is_empty() {
            return Err(refuse(format!(
                "There is no encrypted secret store with entries at {}; nothing was moved.",
                path.display()
            )));
        }
        let text = data.text()?;
        if !cipher::valid_envelope(text) {
            return Err(refuse(format!(
                "{} is not a Hack encrypted secret store (it does not hold the store's encrypted envelope), so it is not retired; nothing was moved. Check controlPlane.secrets.encryptedFile.path in the Hack config.",
                path.display()
            )));
        }
        let readers = Readers::scan(&self.global, &location)?;
        let keys = keys::check(&location, &readers, text, self.signal, self.allow)?;
        let plan = Plan {
            location,
            data,
            readers,
            keys,
        };
        self.verify(&plan)?;
        Ok(plan)
    }
    fn verify(&self, plan: &Plan) -> Result<()> {
        if location::resolve(self.start, &self.global)? != plan.location
            || Readers::scan(&self.global, &plan.location)? != plan.readers
            || !plan.keys.unchanged()
            || plan.data.unchanged(&plan.location.canonical).is_none()
            || interrupted_exit(self.signal).is_some()
        {
            return Err(Error::Changed);
        }
        Ok(())
    }
    fn retire(&self, approved: &Plan) -> Result<PathBuf> {
        let path = &approved.location.canonical;
        let parent = path.parent().ok_or(Error::Changed)?;
        let dir = Directory::hold(parent, false).ok_or(Error::Changed)?;
        let leaf = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or(Error::Changed)?;
        let source = CString::new(leaf).map_err(|_| Error::Changed)?;
        let lock = CString::new(format!("{leaf}.lock")).map_err(|_| Error::Changed)?;
        self.verify(approved)?;
        let guard = wait::acquire(&dir, &lock, self.signal, Duration::from_secs(10)).map_err(
            |e| match e {
                wait::Error::Timeout { .. } => refuse(
                    "Timed out waiting for the encrypted secret store lock. Nothing was moved.",
                ),
                wait::Error::Changed => Error::Changed,
            },
        )?;
        guard.owns().ok_or(Error::Changed)?;
        let file = dir
            .file(&source, libc::O_RDONLY)
            .map_err(|_| Error::Changed)?;
        if self.plan()? != *approved {
            return Err(Error::Changed);
        }
        let original = file.metadata().map_err(|_| Error::Changed)?;
        let now = output::timestamp(time::OffsetDateTime::now_utc());
        let stamp = now
            .split_once('.')
            .ok_or(Error::Changed)?
            .0
            .replace(['-', ':'], "");
        let name = format!("{leaf}.retired-{stamp}Z");
        let dest = parent.join(&name);
        let archive = dest.join(leaf);
        dir.create_child(&CString::new(name).map_err(|_| Error::Changed)?)
            .map_err(|e| {
                if e.kind() == io::ErrorKind::AlreadyExists {
                    refuse(format!(
                        "{} already exists; nothing was moved. Retry in a second.",
                        dest.display()
                    ))
                } else {
                    refuse(format!(
                        "Could not create {}. Nothing was moved.",
                        dest.display()
                    ))
                }
            })?;
        let held = Directory::hold(&dest, true).ok_or(Error::Changed)?;
        self.verify(approved)?;
        if guard.owns().is_none()
            || !dir.names(&source, &original)
            || interrupted_exit(self.signal).is_some()
        {
            return Err(Error::Changed);
        }
        dir.move_exclusive(&source,&held,&source).map_err(|_| {
        refuse(format!("Could not move the store exclusively into {}. Inspect both paths before retrying. Nothing was overwritten.",dest.display()))
    })?;
        // There is no portable compare-inode-and-rename syscall. Check the
        // held file after the move too. Never unlink or overwrite either name.
        if held.check().is_none()
            || dir.check().is_none()
            || !held.names(&source, &original)
            || Snapshot::read(&archive, cipher::LIMIT)
                .is_none_or(|s| s.bytes != approved.data.bytes)
        {
            return Err(refuse(format!(
                "An entry changed during the move. Inspect {} and {} before retrying. Nothing was deleted.",
                path.display(),
                archive.display()
            )));
        }
        Ok(archive)
    }
}

fn report(error: Error, signals: &QuitSignals) -> io::Result<ExitCode> {
    if let Some(code) = interrupted_exit(&signals.status) {
        return Ok(code);
    }
    match error {
        // The command reports its own decision. The reference never raises a
        // closed exception for a rejected archive, even in debug mode.
        Error::Refused(message) => {
            output::diagnostic(&format!("ERROR: {}", visible(&message)));
            Ok(ExitCode::FAILURE)
        }
        Error::Changed => output::closed(
            false,
            "Could not verify the confirmed secret store, configuration or key files. Nothing was moved. Run hack doctor and confirm the current target.",
        ),
        other => other.report(false),
    }
}

pub(in crate::secrets) fn run(
    cmd: &Invocation,
    interactive: bool,
    signals: &QuitSignals,
) -> io::Result<ExitCode> {
    let start = Path::new(cmd.value("path").filter(|s| !s.is_empty()).unwrap_or("."));
    let global = match location::global() {
        Ok(p) => p,
        Err(err) => return report(err, signals),
    };
    let request = Request {
        start,
        global,
        signal: &signals.status,
        allow: cmd.flag("allow-unchecked"),
    };
    let approved = match request.plan() {
        Ok(plan) => plan,
        Err(e) => return report(e, signals),
    };
    let display = visible(&approved.location.display());
    if !cmd.flag("yes") {
        let msg = format!(
            "Move the encrypted secret store {display} aside? Its entries stay in the moved file, which can be put back."
        );
        if !interactive {
            return super::super::required(
                &msg,
                "Pass --yes to confirm (`hack secrets retire-store --yes`), or run it in a terminal.",
            );
        }
        match prompt::ask(&signals.status, |p| p.confirm(&msg, false)) {
            Ok(true) => (),
            Ok(false) => return Ok(ExitCode::SUCCESS),
            Err(e) => return super::super::canceled(e, &signals.status),
        }
    }
    let archive = match request.retire(&approved) {
        Ok(path) => path,
        Err(e) => return report(e, signals),
    };
    let from = approved.location.canonical.to_string_lossy();
    let to = archive.to_string_lossy();
    output::text(&format!(
        "Moved the encrypted secret store {display} to {}.\nNothing was deleted, and no entry was read or printed. The key file was left alone.\nTo put it back (while no store is at {}): mv {} {}",
        visible(&to),
        visible(&from),
        visible(&launcher::quote(&to)),
        visible(&launcher::quote(&from))
    ))?;
    Ok(ExitCode::SUCCESS)
}
