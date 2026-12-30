//! A one-off can reuse addresses only for this launcher engine and a
//! settled stack generation. Capture one Docker read before dispatch, or
//! reserve it to refresh a cache hit after failure. Never replay a command.
mod access;
pub(super) use access::{Container, grafana, inventory};
mod record;

use super::{client::PROTOCOL, docker};
use crate::{
    host::Program,
    inputs,
    process::{Task, interrupted_exit},
    saved::Directory,
    settings,
};
use record::{Observation, Snapshot};
use std::{env, io, net::Ipv4Addr, path::Path, sync::atomic::AtomicUsize, time::Duration};

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct Addresses {
    pub dns: Option<Ipv4Addr>,
    pub caddy: Option<Ipv4Addr>,
}

impl Addresses {
    pub fn explicit() -> Option<Self> {
        let read = |name| {
            let raw = settings::var(name)?;
            if raw.is_empty() {
                return Some(None);
            }
            Some(Some(raw.parse().ok()?))
        };
        Some(Self {
            dns: read("HACK_COREDNS_IP")?,
            caddy: read("HACK_CADDY_IP")?,
        })
    }

    pub(in crate::compose) fn recorded() -> Option<Self> {
        let root = settings::home()?.join("caddy");
        let dir = Directory::hold(&root, false)?;
        let state = Snapshot::read(&root)?;
        let pair = Self::explicit()?.or(state.cached()??);
        dir.check()?;
        state.current().then_some(pair)
    }

    pub fn complete(self) -> bool {
        self.dns.is_some() && self.caddy.is_some()
    }

    pub fn lookup(self, home: &Path) -> bool {
        !self.complete() && !inputs::absent(&home.join("caddy/docker-compose.yml"))
    }

    fn or(self, other: Self) -> Self {
        Self {
            dns: self.dns.or(other.dns),
            caddy: self.caddy.or(other.caddy),
        }
    }
}

// Only the launcher's environment selects the proxy stack. Managed
// application variables are scoped to the later project commands.
fn prepare(args: &[String]) -> Option<Program> {
    let mut cmd = docker::command();
    cmd.current_dir(env::current_dir().ok()?).args(args);
    Program::prepare(&cmd)
}

fn capture(program: Program, signal: &AtomicUsize) -> io::Result<std::process::Output> {
    Task::capture_bounded(
        &mut program.into_command(),
        &[],
        signal,
        Duration::from_secs(15),
        2 * 1024 * 1024,
        128 * 1024,
    )
}

pub(super) struct Stack {
    directory: Directory,
    state: Snapshot,
    explicit: Addresses,
    pub addresses: Option<Addresses>,
    probe: Option<Program>,
}

impl Stack {
    pub fn prepare() -> Option<Self> {
        let root = settings::home()?.join("caddy");
        let directory = Directory::hold(&root, false)?;
        let state = Snapshot::read(&root)?;
        let explicit = Addresses::explicit()?;
        let addresses = state.cached()?.map(|pair| explicit.or(pair));
        let plan = Self {
            directory,
            state,
            explicit,
            addresses,
            probe: Some(prepare(&PROTOCOL.ingress_inspect)?),
        };
        plan.check()?;
        Some(plan)
    }

    pub fn check(&self) -> Option<()> {
        self.directory.check()?;
        (self.explicit == Addresses::explicit()? && self.state.current()).then_some(())
    }

    pub fn can_read(&self) -> bool {
        self.probe.is_some()
    }

    /// A refresh changes the *next* invocation only. A complete fresh
    /// answer may be recorded even when Docker failed on an alternate name.
    pub fn inspect(&mut self, signal: &AtomicUsize, valid: impl Fn() -> Option<()>) -> Option<()> {
        self.check()?;
        valid()?;
        let reply = capture(self.probe.take()?, signal).ok()?;
        let found = Observation::parse(&reply)?;
        let addresses = self.explicit.or(found.addresses());
        self.state.update(&self.directory, found, || {
            if interrupted_exit(signal).is_some() {
                return None;
            }
            valid()
        })?;
        self.check()?;
        self.addresses = Some(addresses);
        Some(())
    }
}

pub(super) use access::direct;
