use super::events::{Counts, Watcher};
use super::protocol::{Request, token};
use crate::{cli::VERSION, output, projects::snapshot::Snapshot};
use serde_json::{Value, json};
use std::{
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

pub(super) struct Job {
    pub request: Request,
    pub result: mpsc::SyncSender<Option<Value>>,
}
pub(super) struct Metrics {
    pub started_at: String,
    pub start: Instant,
    last: Option<Instant>,
    last_at: Option<String>,
    health: Value,
    phases: Value,
    events: Counts,
    ids: usize,
    calls: usize,
    count: u64,
    failures: u64,
    busy: bool,
    duration: u128,
    max: u128,
    serialization: u128,
    size: usize,
}
impl Metrics {
    pub fn new() -> Self {
        Self {
            started_at: output::now(),
            start: Instant::now(),
            last: None,
            last_at: None,
            health: json!({"runtime_ok":false,"runtime_error":null}),
            phases: json!({}),
            events: Counts::default(),
            ids: 0,
            calls: 0,
            count: 0,
            failures: 0,
            busy: false,
            duration: 0,
            max: 0,
            serialization: 0,
            size: 0,
        }
    }
    pub fn status(&self) -> Value {
        json!({"status":"ok","version":VERSION,"pid":std::process::id(),"started_at":self.started_at,"uptime_ms":self.start.elapsed().as_millis()})
    }
    pub fn sent(&mut self, duration: Duration, size: usize) {
        self.serialization = duration.as_millis();
        self.size = size
    }
    pub fn metrics(&self) -> Value {
        let mut result = json!({
          "status":"ok","started_at":self.started_at,"uptime_ms":self.start.elapsed().as_millis(),
          "cache_updated_at":self.last_at,"cache_age_ms":self.last.map(|v|v.elapsed().as_millis()),
          "last_refresh_at":self.last_at,"refresh_count":self.count,"refresh_requests":self.count+u64::from(self.busy)+self.events.coalesced,
          "refresh_requests_coalesced":self.events.coalesced,"refresh_failures":self.failures,"refresh_in_flight":self.busy,
          "last_refresh_phases_ms":self.phases,"last_projects_serialization_ms":self.serialization,
          "last_projects_response_bytes":self.size,"last_refresh_duration_ms":self.duration,
          "max_refresh_duration_ms":self.max,"last_event_at":self.events.last,"events_seen":self.events.seen,"events_relevant":self.events.relevant,"events_ignored":self.events.seen-self.events.relevant,
          "inspect_calls":self.calls,"inspect_ids":self.ids,"inspect_cache_hits":0,"inspect_cache_misses":self.ids,"inspect_full_refreshes":self.count,
          "streams_active":0
        });
        if let (Some(doc), Some(health)) = (result.as_object_mut(), self.health.as_object()) {
            doc.extend(health.clone())
        }
        result
    }
    pub(super) fn successful_refreshes(&self) -> u64 {
        self.count - self.failures
    }
    fn refreshed(&mut self, began: Instant, snapshot: Option<&Snapshot>) {
        self.last = Some(Instant::now());
        self.last_at = Some(output::now());
        self.duration = began.elapsed().as_millis();
        self.max = self.duration.max(self.max);
        self.count += 1;
        self.busy = false;
        self.health = snapshot
            .map(Snapshot::health)
            .unwrap_or_else(|| json!({"runtime_ok":false,"runtime_error":"inventory_unavailable"}));
        if let Some(s) = snapshot {
            self.ids += s.inspect_ids;
            self.calls += s.inspect_calls;
        }
        self.phases = snapshot.map(Snapshot::phases).cloned().unwrap_or_default();
        if self.health["runtime_ok"] != true {
            self.failures += 1;
        }
    }
}

fn project(job: &Job, snapshot: &Snapshot, signal: &AtomicUsize) -> Option<Value> {
    match &job.request {
        Request::Projects(query, _) => {
            let mut data = snapshot.projects(query, signal)?;
            data["state_token"] = Value::String(token(&data)?);
            Some(data)
        }
        Request::Ps {
            compose,
            project,
            branch,
        } => Some(snapshot.ps(compose, project, branch.as_deref())),
        _ => None,
    }
}

fn answer(job: Job, snapshot: Option<&Snapshot>, signal: &AtomicUsize, pending: &mut Vec<Job>) {
    let doc = snapshot.and_then(|scan| project(&job, scan, signal));
    if pending.len() < 16
        && let Request::Projects(_, Some(wait)) = &job.request
        && Instant::now() < wait.until
        && doc.as_ref().is_some_and(|d| d["state_token"] == wait.token)
    {
        pending.push(job);
        return;
    }
    let _ = job.result.try_send(doc);
}

// Only this worker holds the non-Send inventory. Coalescing waiters here
// avoids spawning a Docker scan or a timer thread per long poll.
pub(super) fn run(rx: mpsc::Receiver<Job>, metrics: &Mutex<Metrics>, signal: &AtomicUsize) {
    let mut watcher = Watcher::new();
    let mut counts = Counts::default();
    let mut pending = Vec::new();
    let mut snapshot = None;
    let mut refresh = Instant::now();
    while signal.load(Ordering::Relaxed) == 0 {
        let seen = counts.seen;
        let event = watcher.as_mut().is_some_and(|w| w.poll(&mut counts));
        if counts.seen != seen
            && let Ok(mut m) = metrics.lock()
        {
            m.events = counts.clone();
        }
        if event || Instant::now() >= refresh {
            let began = Instant::now();
            if let Ok(mut m) = metrics.lock() {
                m.busy = true
            }
            snapshot = Snapshot::refresh(signal);
            if let Ok(mut m) = metrics.lock() {
                m.refreshed(began, snapshot.as_ref())
            }
            refresh = Instant::now() + Duration::from_secs(30);
            for request in std::mem::take(&mut pending) {
                answer(request, snapshot.as_ref(), signal, &mut pending);
            }
        }
        let now = Instant::now();
        let mut i = 0;
        while i < pending.len() {
            if matches!(&pending[i].request,Request::Projects(_,Some(w)) if w.until<=now) {
                let request = pending.swap_remove(i);
                answer(request, snapshot.as_ref(), signal, &mut pending);
            } else {
                i += 1
            }
        }
        match rx.recv_timeout(Duration::from_millis(75)) {
            Ok(job) => answer(job, snapshot.as_ref(), signal, &mut pending),
            Err(mpsc::RecvTimeoutError::Timeout) => (),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}
