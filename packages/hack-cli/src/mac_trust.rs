//! Read-only TLS checks against the System keychain. Inspect the exact
//! public certificate before asking macOS to verify the configured export.
use crate::{host::Program, process::Task};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::{
    path::Path,
    process::{Command, Output},
    sync::atomic::AtomicUsize,
    time::Duration,
};
use x509_cert::{Certificate, der::Decode};

pub(crate) const STORE: &str = "/Library/Keychains/System.keychain";

pub(crate) fn certificates(list: &[u8]) -> impl Iterator<Item = (Vec<u8>, Certificate)> + '_ {
    std::str::from_utf8(list)
        .unwrap_or_default()
        .split("-----BEGIN CERTIFICATE-----")
        .skip(1)
        .filter_map(|piece| {
            let (encoded, _) = piece.split_once("-----END CERTIFICATE-----")?;
            let body = encoded.split_ascii_whitespace().collect::<String>();
            let der = STANDARD.decode(body).ok()?;
            let parsed = Certificate::from_der(&der).ok()?;
            Some((der, parsed))
        })
}

pub(crate) struct Keychain<'a> {
    pub signal: &'a AtomicUsize,
    pub deadline: Duration,
}
impl Keychain<'_> {
    fn security(&self, args: &[&str]) -> Option<Output> {
        let mut cmd = Command::new("/usr/bin/security");
        cmd.env_clear().current_dir("/").args(args);
        let out = Task::capture_bounded(
            &mut Program::isolated(&cmd)?,
            &[],
            self.signal,
            self.deadline,
            8 * 1024 * 1024,
            8192,
        )
        .ok()?;
        match out.status.code()? {
            124 | 127 => None,
            _ => Some(out),
        }
    }

    pub fn listing(&self) -> Option<Output> {
        self.security(&["find-certificate", "-a", "-p", STORE])
    }

    pub fn trusted(&self, path: &Path) -> Option<bool> {
        Some(
            self.security(&[
                "verify-cert",
                "-c",
                path.to_str()?,
                "-p",
                "ssl",
                "-l",
                "-k",
                STORE,
                "-L",
                "-q",
            ])?
            .status
            .success(),
        )
    }
}
