//! Diagnostics never own a child. Only the foreground waiter can cancel or
//! reap it, even while the system process snapshot or disk writes are slow.
use super::{
    processes::Snapshot,
    record::{Identity, Lifetime, Record, Status, number},
    store::Store,
};
use crate::{
    config::HostEnv,
    output::{self, Diagnostics},
    process::uuid,
};
use std::{io, path::Path, sync::atomic::AtomicUsize, thread};

pub(super) struct Launch<'a> {
    pub env: &'a HostEnv,
    pub program: &'a str,
    pub child: u32,
    pub group: u32,
    pub lifetime: Lifetime,
    pub timeout_ms: Option<f64>,
}

pub(super) struct Completion {
    pub finished_at: String,
    pub code: u8,
    pub status: Status,
    pub cpu_ms: Option<f64>,
    pub max_rss_bytes: Option<u64>,
}

impl Launch<'_> {
    fn start(&self, started_at: String) -> io::Result<(Store, Record)> {
        let wrapper = std::process::id();
        let snapshot = Snapshot::read(Some((wrapper, self.child)), &AtomicUsize::new(0));
        let identity = |pid| Identity {
            pid,
            birth: snapshot
                .as_ref()
                .and_then(|s| s.get(pid))
                .map(|row| row.birth.clone()),
        };
        let row = Record {
            version: 1,
            id: uuid()?,
            project: self.env.project_name().into(),
            project_root: self.env.root().to_string_lossy().into_owned(),
            executable: Path::new(self.program)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            wrapper: identity(wrapper),
            child: identity(self.child),
            owns_process_group: true,
            process_group_id: Some(self.group),
            lifetime: self.lifetime,
            timeout_ms: self.timeout_ms.and_then(number),
            started_at,
            finished_at: None,
            interrupted_at: None,
            status: Status::Running,
            exit_code: None,
            cpu_time_ms: None,
            max_rss_bytes: None,
        };
        let store = Store::create(self.env.home())?;
        store.write(&row, None)?;
        Ok((store, row))
    }

    /// Complete in spawn/exit order, but disarm timers as soon as the
    /// foreground observes completion. Never wait for ps before forwarding.
    pub fn run(self, wait: impl FnOnce() -> Completion) -> u8 {
        let started_at = output::now();
        let (prior, result) = thread::scope(|scope| {
            let handle = thread::Builder::new()
                .name("host-observation".into())
                .spawn_scoped(scope, move || self.start(started_at));
            let result = wait();
            let row = handle.ok().and_then(|h| h.join().ok()).and_then(Result::ok);
            (row, result)
        });
        if !prior.is_some_and(|(store, row)| result.finish(&store, &row).is_ok())
            && let Ok(warning) = Diagnostics::open()
        {
            warning.line("hack: host-command diagnostics unavailable; execution continues.");
            warning.flush();
        }
        result.code
    }
}

impl Completion {
    fn finish(&self, store: &Store, prior: &Record) -> io::Result<()> {
        let row = Record {
            finished_at: Some(self.finished_at.clone()),
            status: self.status,
            exit_code: Some(self.code.into()),
            cpu_time_ms: self.cpu_ms.and_then(number),
            max_rss_bytes: self.max_rss_bytes.map(Into::into),
            ..prior.clone()
        };
        store.write(&row, Some(prior))?;
        store.expire()
    }
}
