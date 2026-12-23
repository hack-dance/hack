//! Read-only diagnostics. A missing key never provisions a replacement,
//! consults the keychain or suggests moving an unrecognized file.
use super::*;
use crate::{
    launcher::quote,
    secrets::store::{
        configured_paths,
        inspection::{self, KeyState},
    },
    settings::display_path,
};
use std::path::Path;

const FAILURE: &str = "The secret store and env layers could not be checked (the secrets configuration or a layer could not be read). Make the project and global Hack config and the env layer files readable and valid, then re-run hack doctor.";

#[derive(Default)]
struct Findings {
    error: Vec<String>,
    warn: Vec<String>,
    info: Vec<String>,
}
impl Findings {
    fn store(&mut self, project: &Project, signal: &AtomicUsize) -> Option<()> {
        let global = settings::config_path()?;
        let Some((file, source)) = configured_paths(
            &global,
            Some(&project.dir),
            config::BackendPurpose::FindOpener,
        )?
        else {
            return Some(());
        };
        let show = |path: &Path| display_path(&project.root, path);
        let store = show(&file);
        let key = show(&source);
        let store_arg = quote(file.to_str()?);
        let key_arg = quote(source.to_str()?);
        for path in inspection::retired(&file) {
            let shown = show(&path);
            let saved = quote(path.to_str()?);
            self.info.push(format!("Retired secret store kept at {shown}; Hack no longer reads it. To put it back while no store is at {store}: mv {saved} {store_arg}"));
        }
        match inspection::inspect(&file,&source,signal){
            KeyState::Absent | KeyState::Opens{..}=>{},
            KeyState::Unreadable if inspection::refused_store(&file)=>{
                self.error.push(format!("The encrypted secret store {store} is a symlink, not a regular file, or too large, so Hack refuses to read or change it. Replace it with a regular file this user owns (for a symlink: copy the target's contents to {store} with mode 600), then re-run hack doctor."));
            },
            KeyState::Unreadable=>self.error.push(format!("The encrypted secret store {store} exists but cannot be read; Hack will not read or change it. Make it a regular file this user owns and can read and write (chmod 600 {store_arg}), then re-run hack doctor.")),
            KeyState::Refused(_)=>self.error.push(format!("The key {key} for {store} is refused: it is a symlink, other users can read or write it, or git tracks it. Replace it with a regular, untracked file this user owns (chmod 600 {key_arg}; git rm --cached {key_arg} if tracked, then rotate it).")),
            KeyState::Uninspected=>self.error.push(format!("The encrypted secret store {store} could not be checked. Its key file {key} is absent and this check does not open the OS keychain. Restore access to the matching key before changing the store.")),
            state @ (KeyState::Missing | KeyState::Wrong{..})=>{
                let used=inspection::uses(&global,&project.dir);
                let message=if inspection::envelope_present(&file){
                    let reason=if matches!(state,KeyState::Missing){
                        format!("The encrypted secret store {store} has entries, but its key {key} is missing.")
                    }else{
                        format!("The available key does not open the encrypted secret store {store}, or the store is damaged.")
                    };
                    let usage=if used{"This project's env contract reads it."}else{"This project does not read it."};
                    format!("{reason} Its entries cannot be counted or read without that key. {usage} Restore the matching key before changing the store. Do not provision a new key: it cannot open these entries.")
                }else{
                    format!("The configured encrypted secret store path {store} does not hold a Hack encrypted secret store (no store envelope), so Hack does not read, change or retire it. Check controlPlane.secrets.encryptedFile.path in the Hack config.")
                };
                if used {self.error.push(message);} else {self.warn.push(message);}
            }
        }
        Some(())
    }

    fn finish(self) -> (&'static str, String) {
        let status = if !self.error.is_empty() {
            "error"
        } else if !self.warn.is_empty() {
            "warn"
        } else {
            "ok"
        };
        let mut messages = self.error;
        messages.extend(self.warn);
        messages.extend(self.info);
        if messages.is_empty() {
            return ("ok", "Every stored secret opens with the key in use".into());
        }
        (
            status,
            messages
                .iter()
                .map(|s| output::label(s))
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }
}

pub(super) fn observe(audit: &mut Audit, project: &Project, config: &Value, signal: &AtomicUsize) {
    let start = Instant::now();
    let mut findings = Findings::default();
    if findings.store(project, signal).is_none() {
        findings.error.push(FAILURE.into());
    }
    match config::layer_problems(project, config, signal) {
        Some(problems) => findings.error.extend(problems),
        None if findings.error.is_empty() => findings.error.push(FAILURE.into()),
        None => (),
    }
    let (status, detail) = findings.finish();
    audit.record("secret integrity", start, status, detail);
}
