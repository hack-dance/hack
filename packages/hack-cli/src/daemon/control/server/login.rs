//! Only the login service may request an automatic pass. Keep it off the
//! request and inventory threads. A fresh successful inventory can resume
//! an engine timeout. Nothing else starts a second pass.
use super::{Paths, Server, endpoint::Endpoint};
use crate::{projects::autostart, settings};
use std::{
    sync::{Arc, atomic::Ordering},
    thread::{self, JoinHandle},
};

pub(in crate::daemon::control) fn enabled() -> bool {
    settings::var("HACK_DAEMON_LOGIN_SERVICE").as_deref() == Some("1")
        && settings::var("HACK_DAEMON_AUTOSTART_DISABLE").is_some_and(|s| s != "1")
}

#[derive(Default)]
pub(super) enum Pass {
    #[default]
    Done,
    Running(JoinHandle<Option<bool>>),
    Waiting(u64),
}

impl Pass {
    fn launch(paths: &Paths, server: &Server) -> Option<Self> {
        let root = paths.root.parent()?.to_owned();
        let signal = Arc::clone(&server.signal);
        thread::Builder::new()
            .name("login-autostart".into())
            .spawn(move || autostart::login_pass(&root, &signal))
            .ok()
            .map(Self::Running)
    }

    pub fn start(paths: &Paths, server: &Server, endpoint: &mut Endpoint) -> Self {
        if !enabled() {
            return Self::Done;
        }
        Self::launch(paths, server).unwrap_or_else(|| Self::failed(endpoint))
    }

    fn failed(endpoint: &mut Endpoint) -> Self {
        endpoint.event("Autostart could not complete. Inspect hack autostart list or run hack autostart run --no-interactive. Values omitted.");
        Self::Done
    }

    fn update(&mut self, paths: &Paths, server: &Server) -> Option<()> {
        match self {
            Self::Done => (),
            Self::Running(handle) if !handle.is_finished() => (),
            Self::Running(_) => {
                let Self::Running(handle) = std::mem::take(self) else {
                    return None;
                };
                if handle.join().ok()?? {
                    *self = Self::Waiting(server.metrics.lock().ok()?.successful_refreshes())
                }
            }
            Self::Waiting(seen) => {
                if server.metrics.lock().ok()?.successful_refreshes() != *seen {
                    *self = Self::launch(paths, server)?;
                }
            }
        }
        Some(())
    }

    pub fn poll(&mut self, paths: &Paths, server: &Server, endpoint: &mut Endpoint) {
        if server.signal.load(Ordering::Relaxed) == 0 && self.update(paths, server).is_none() {
            *self = Self::failed(endpoint);
        }
    }
    pub fn stop(self) {
        if let Self::Running(handle) = self {
            let _ = handle.join();
        }
    }
}
