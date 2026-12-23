//! Verify and publish the public export before invoking system or user
//! trust writers. After that point no outcome can transfer or replay.
use super::*;
use crate::{inputs::Prior, prompt, saved::Directory};
use std::{ffi::CStr, fs};

mod bundle;
mod nss;
mod system;

const EXPORT: &str = "caddy-local-authority.crt";
const INVALID: &str = "Current Caddy Local CA is not a self-signed root; no trust store was changed (code=linux_trust_ca_invalid). Run hack global up, then hack global trust, so Hack exports Caddy's CA again.";
const CHANGED: &str = "The exported CA or running Caddy changed. Retry hack global trust.";
type Result<T> = std::result::Result<T, &'static str>;

struct Verified<'a> {
    dir: Directory,
    location: PathBuf,
    root: Root,
    export: Prior,
    signal: &'a AtomicUsize,
}
impl<'a> Verified<'a> {
    fn start(home: &Path, mut root: Root, signal: &'a AtomicUsize) -> Result<Self> {
        if !root.validate() {
            return Err(INVALID);
        }
        let caddy = home.join("caddy");
        let parent = Directory::hold(&caddy, false).ok_or(CHANGED)?;
        let location = caddy.join("pki");
        if inputs::absent(&location) {
            fs::create_dir(&location).map_err(|_| CHANGED)?;
        }
        let dir = Directory::hold(&location, false).ok_or(CHANGED)?;
        let path = location.join(EXPORT);
        let before = Prior::read(&path).ok_or(CHANGED)?;
        if let Some(existing) = before.text.as_ref().filter(|s| root.current(s)) {
            root.pem = existing.clone();
        } else {
            if before.readonly() {
                return Err(CHANGED);
            }
            dir.publish_caddy_root(root.pem.as_bytes(), before.text.is_none(), || {
                if interrupted_exit(signal).is_some()
                    || !root.running(signal)
                    || parent.check().is_none()
                    || Prior::read(&path).as_ref() != Some(&before)
                {
                    return Err(io::ErrorKind::InvalidInput.into());
                }
                Ok(())
            })
            .map_err(|_| CHANGED)?;
        }
        let export = Prior::read(&path)
            .filter(|f| f.text.as_deref() == Some(&root.pem))
            .ok_or(CHANGED)?;
        let ready = Self {
            location,
            dir,
            root,
            export,
            signal,
        };
        ready.reverify()?;
        Ok(ready)
    }
    fn unchanged(&self) -> bool {
        interrupted_exit(self.signal).is_none()
            && self.dir.check().is_some()
            && Prior::read(&self.location.join(EXPORT)).as_ref() == Some(&self.export)
    }
    fn reverify(&self) -> Result<()> {
        if self.root.running(self.signal) && self.unchanged() {
            Ok(())
        } else {
            Err(CHANGED)
        }
    }
    fn apply(&self, interactive: bool) -> Result<()> {
        let family = system::install(self, interactive)?;
        self.reverify()?;
        nss::install(&self.root, family, self.signal)?;
        self.reverify()?;
        bundle::publish(self)
    }
}

pub(in crate::compose::global) fn trust(
    home: &Path,
    interactive: bool,
    signal: &AtomicUsize,
) -> io::Result<ExitCode> {
    let result = match Root::runtime(signal) {
        Ok(root) => Verified::start(home, root, signal).and_then(|v| v.apply(interactive)),
        Err(message) => {
            output::diagnostic(&format!(
                "ERROR: {message} (code=linux_trust_ca_unverified). Run hack global up, then hack global trust."
            ));
            return Ok(interrupted_exit(signal).unwrap_or(ExitCode::FAILURE));
        }
    };
    if let Err(reason) = result {
        output::diagnostic(&format!("ERROR: {reason}"));
        return Ok(interrupted_exit(signal).unwrap_or(ExitCode::FAILURE));
    }
    Ok(interrupted_exit(signal).unwrap_or(ExitCode::SUCCESS))
}
