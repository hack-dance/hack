//! Foreground runs use the internal override for this checkout and copy.
//! The stack can be absent, cached, or require one Docker read. A
//! failed run can refresh the next invocation, never repeat this one.
mod render;
use super::{Generated, Selection, foreground};
use crate::{
    cli::Invocation,
    compose::ingress::{self, Addresses, Stack},
    inputs,
    output::stream,
    process::interrupted_exit,
    settings,
};
use std::{
    io,
    net::Ipv4Addr,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
};

/// Only mount a regular, already public export at its canonical path.
/// Never read certificate material or widen permissions in this path.
#[derive(Clone, PartialEq)]
struct Export {
    path: PathBuf,
    id: (u64, u64, i64, i64),
}

impl Export {
    fn find(path: PathBuf) -> Option<Option<Self>> {
        if inputs::absent(&path) {
            return Some(None);
        }
        let m = path.symlink_metadata().ok()?;
        if !m.is_file()
            || m.mode() & 0o444 != 0o444
            || path.canonicalize().ok()? != path
            || !path
                .to_str()?
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/._- ".contains(&b))
        {
            return None;
        }
        Some(Some(Self {
            path,
            id: (m.dev(), m.ino(), m.ctime(), m.ctime_nsec()),
        }))
    }
}

#[derive(Clone, PartialEq)]
struct Sources {
    lookup: bool,
    // IndexMap equality ignores order. A different order changes the file.
    aliases: Vec<(String, String)>,
    addresses: Option<Addresses>,
    tls: bool,
    cert: Option<Export>,
    bundle: Option<Export>,
}

impl Sources {
    fn read(selection: &Selection) -> Option<Self> {
        let config = &selection.compose.settings;
        let enabled = |key| match config.pointer(key) {
            Some(v) => v.as_bool(),
            None => Some(true),
        };
        let home = settings::home()?;
        let addresses = if enabled("/internal/dns")? {
            Some(Addresses::explicit()?)
        } else {
            None
        };
        let tls = enabled("/internal/tls")?;
        let pki = home.join("caddy/pki");
        let cert = if tls {
            Export::find(pki.join("caddy-local-authority.crt"))?
        } else {
            None
        };
        let bundle = if cert.is_some() {
            Export::find(pki.join("caddy-host-trust-bundle.pem"))?
        } else {
            None
        };
        // Even a trust-only or aliases-only override can require a refresh
        // after failure. Neither needs a DNS lookup before the command.
        let aliases = crate::compose::aliases::for_run(selection)?;
        let lookup = (addresses.is_some() || cert.is_some() || !aliases.is_empty())
            && Addresses::explicit()?.lookup(&home);
        Some(Self {
            lookup,
            aliases,
            addresses,
            tls,
            cert,
            bundle,
        })
    }

    fn resolved(&self, pair: Option<Addresses>) -> Self {
        let mut sources = self.clone();
        if sources.addresses.is_some() && pair.is_some() {
            sources.addresses = pair;
        }
        sources
    }

    fn warn(&self, signal: &AtomicUsize, direct: Option<String>) -> io::Result<()> {
        let warn = |msg: &str| -> io::Result<()> {
            if interrupted_exit(signal).is_none() {
                stream::line(io::stderr(), &format!("WARN: {msg}"), signal)?;
            }
            Ok(())
        };
        if let Some(ip) = &self.addresses {
            let hint = direct.map(|text| format!("{text} "));
            let fallback = hint.as_deref().unwrap_or("Publish a service port with Compose `ports:`, for example `127.0.0.1:8080:80`, then run `hack up`. ");
            if ip.dns.is_none() {
                warn(&format!(
                    "CoreDNS is not reachable; internal DNS for *.hack is disabled. {fallback}For managed routing, run `hack global install` (or `hack global up`)."
                ))?;
            }
            if ip.caddy.is_none() {
                let hint = if ip.dns.is_some() { fallback } else { "" };
                warn(&format!(
                    "Caddy is not reachable; internal *.hack host mappings are disabled. {hint}Run `hack global install` (or `hack global up`)."
                ))?;
            }
        }
        if self.tls {
            if self.cert.is_none() {
                warn(
                    "Caddy Local CA cert not found; internal TLS trust is disabled. Run `hack global trust` (or `hack global ca`).",
                )?;
            } else if self.bundle.is_none() {
                warn(
                    "Combined trust bundle not found; containers get Node-only trust for *.hack hosts (OpenSSL-based tools keep public roots but won't trust internal TLS). Run `hack global trust` to generate it.",
                )?;
            }
        }
        Ok(())
    }
}

pub(in crate::compose) struct Internal {
    sources: Sources,
    stack: Option<Stack>,
    path: PathBuf,
    file: Option<Generated>,
}

/// Inventory may validate existing public inputs, but must never inspect
/// containers, refresh ingress or write trust material to make them match.
pub(in crate::compose) fn recorded_internal(selection: &Selection) -> Option<String> {
    let sources = Sources::read(selection)?;
    let pair = if sources.lookup && sources.addresses.is_some() {
        Some(Addresses::recorded()?)
    } else {
        None
    };
    render::document(selection, &sources.resolved(pair))?
}

impl Internal {
    pub(super) fn prepare(selection: &Selection) -> Option<Self> {
        let sources = Sources::read(selection)?;
        let path = foreground::internal_store(
            &selection.project.dir,
            selection.instance.branch.as_deref(),
        )?;
        let stack = if sources.lookup {
            Some(Stack::prepare()?)
        } else {
            None
        };
        // Validate the longest possible rendering while handoff is still
        // possible. Never publish this sample as an observed address.
        let pair = if stack.is_some() {
            Some(Addresses {
                dns: Some(Ipv4Addr::BROADCAST),
                caddy: Some(Ipv4Addr::BROADCAST),
            })
        } else {
            None
        };
        let file = if render::document(selection, &sources.resolved(pair))?.is_some() {
            let home = settings::home()?;
            let root = if inputs::absent(&home) {
                home.parent()?
            } else {
                &home
            };
            Some(Generated::at(
                root,
                path.parent()?,
                path.file_name()?.to_str()?,
                String::new(),
            )?)
        } else {
            // Leave removal of a stale local override to the resolver.
            if !inputs::absent(&path) {
                return None;
            }
            None
        };
        Some(Self {
            sources,
            stack,
            path,
            file,
        })
    }

    pub(super) fn path(&self) -> Option<&Path> {
        self.file.as_ref().map(|f| f.path.as_path())
    }

    pub(super) fn pending(&self) -> bool {
        self.sources.addresses.is_some()
            && self.stack.as_ref().is_some_and(|s| s.addresses.is_none())
    }

    pub(in crate::compose) fn recheck(&self, selection: &Selection) -> Option<()> {
        if self.file.is_none() && !inputs::absent(&self.path) {
            return None;
        }
        if let Some(stack) = &self.stack {
            stack.check()?;
        }
        (Sources::read(selection)? == self.sources).then_some(())
    }

    fn inspect(
        &mut self,
        selection: &Selection,
        cmd: &Invocation,
        signal: &AtomicUsize,
        after: bool,
    ) -> Option<()> {
        let file = self.file.as_ref()?;
        self.stack.as_mut()?.inspect(signal, || {
            selection.recheck(cmd, signal)?;
            super::ordinary(selection)?;
            if Sources::read(selection)? != self.sources {
                return None;
            }
            if after { file.current() } else { file.ready() }
        })
    }

    fn install(
        &mut self,
        selection: &Selection,
        cmd: &Invocation,
        signal: &AtomicUsize,
        after: bool,
    ) -> Option<()> {
        let pair = self.stack.as_ref().and_then(|s| s.addresses);
        let sources = self.sources.resolved(pair);
        let direct = if after && sources.addresses.is_some_and(|ip| !ip.complete()) {
            ingress::direct(selection, signal)
        } else {
            None
        };
        selection.recheck(cmd, signal)?;
        super::ordinary(selection)?;
        self.recheck(selection)?;
        let text = render::document(selection, &sources)?;
        sources.warn(signal, direct).ok()?;
        if interrupted_exit(signal).is_some() {
            return None;
        }
        self.recheck(selection)?;
        if let Some(file) = &mut self.file {
            if !file.install_optional(text, after)? {
                self.file = None;
            }
        } else if text.is_some() {
            return None;
        }
        self.current()
    }

    // A terminal start asks about DNS using the live stack. A usable
    // address on disk is enough for a one-off, but not for this question.
    pub(in crate::compose) fn live_dns(
        &mut self,
        selection: &Selection,
        cmd: &Invocation,
        signal: &AtomicUsize,
    ) -> Option<bool> {
        self.recheck(selection)?;
        if let Some(stack) = &mut self.stack {
            stack.inspect(signal, || {
                selection.recheck(cmd, signal)?;
                super::ordinary(selection)?;
                (Sources::read(selection)? == self.sources).then_some(())
            })?;
        }
        let live = self.stack.as_ref().and_then(|stack| stack.addresses);
        Some(self.sources.resolved(live).addresses?.dns.is_some())
    }
    pub(in crate::compose) fn reload(&mut self, selection: &Selection) -> Option<()> {
        *self = Self::prepare(selection)?;
        Some(())
    }
    pub(super) fn publish(
        &mut self,
        selection: &Selection,
        cmd: &Invocation,
        signal: &AtomicUsize,
    ) -> Option<()> {
        if self.pending() {
            self.inspect(selection, cmd, signal, false)?;
        }
        self.install(selection, cmd, signal, false)
    }

    /// A fresh initial answer also satisfies the refresh check. With DNS
    /// disabled, the first consultation can happen after a command failed.
    pub(super) fn refresh(
        &mut self,
        selection: &Selection,
        cmd: &Invocation,
        signal: &AtomicUsize,
    ) -> Option<()> {
        let Some(stack) = self
            .stack
            .as_ref()
            .filter(|s| s.can_read() && self.file.is_some())
        else {
            return Some(());
        };
        let used = stack.addresses;
        self.inspect(selection, cmd, signal, true)?;
        if used.is_none() || self.stack.as_ref()?.addresses == used {
            return Some(());
        }
        self.install(selection, cmd, signal, true)?;
        stream::line(io::stderr(),"Hack: the global proxy or DNS address changed since Hack recorded it, so this run may have used the old one. The internal override is updated; run the command again if the failure was a name or connection error.",signal).ok()?;
        Some(())
    }

    pub(super) fn current(&self) -> Option<()> {
        if let Some(file) = &self.file {
            file.current()?;
        } else if !inputs::absent(&self.path) {
            return None;
        }
        Some(())
    }
}
