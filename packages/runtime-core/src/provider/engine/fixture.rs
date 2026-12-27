//! Test-only provider effects for graph tests without a VM.
use super::*;
#[cfg(target_os = "macos")]
use std::cell::RefCell;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
};

#[cfg(target_os = "macos")]
type Request = dyn FnMut(Method, &str, Option<&Value>) -> Result<Value, CandidateError>;
#[cfg(target_os = "macos")]
type Execute = dyn FnMut(&str, &[&str], Option<&str>) -> String;

#[cfg(target_os = "macos")]
struct Fixture {
    state_root: PathBuf,
    request: Box<Request>,
    execute: Box<Execute>,
    journal: PathBuf,
    writes: Vec<Vec<u8>>,
}

#[cfg(target_os = "macos")]
thread_local! {
    static FIXTURE: RefCell<Option<Fixture>> = const { RefCell::new(None) };
}

type ConcurrentRequest =
    dyn FnMut(Method, &str, Option<&Value>) -> Result<Value, CandidateError> + Send;
type ConcurrentExecute =
    dyn FnMut(&str, &[&str], Option<&str>) -> Result<String, CandidateError> + Send;

struct ConcurrentFixture {
    request: Box<ConcurrentRequest>,
    execute: Box<ConcurrentExecute>,
}

fn concurrent_fixtures() -> &'static Mutex<HashMap<PathBuf, Arc<Mutex<ConcurrentFixture>>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<ConcurrentFixture>>>>> =
        OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(target_os = "macos")]
pub(in crate::provider) fn with_provider<T>(
    candidate: &Candidate,
    journal: PathBuf,
    request: impl FnMut(Method, &str, Option<&Value>) -> Result<Value, CandidateError> + 'static,
    execute: impl FnMut(&str, &[&str], Option<&str>) -> String + 'static,
    test: impl FnOnce() -> T,
) -> (T, Vec<Vec<u8>>) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            FIXTURE.with(|fixture| fixture.borrow_mut().take());
        }
    }

    FIXTURE.with(|fixture| {
        let mut fixture = fixture.borrow_mut();
        assert!(fixture.is_none());
        *fixture = Some(Fixture {
            state_root: candidate.state_root.clone(),
            request: Box::new(request),
            execute: Box::new(execute),
            journal,
            writes: Vec::new(),
        });
    });
    let _reset = Reset;
    let result = test();
    let writes =
        FIXTURE.with(|fixture| std::mem::take(&mut fixture.borrow_mut().as_mut().unwrap().writes));
    (result, writes)
}

/// Cross-thread provider fixture keyed by `candidate.state_root` so multi-threaded
/// wave/shutdown/cleanup tests run identically on macOS and Linux.
pub(in crate::provider) fn with_concurrent_provider<T>(
    candidate: &Candidate,
    request: impl FnMut(Method, &str, Option<&Value>) -> Result<Value, CandidateError> + Send + 'static,
    execute: impl FnMut(&str, &[&str], Option<&str>) -> Result<String, CandidateError> + Send + 'static,
    test: impl FnOnce() -> T,
) -> T {
    struct Reset(PathBuf);
    impl Drop for Reset {
        fn drop(&mut self) {
            concurrent_fixtures()
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&self.0);
        }
    }
    let key = candidate.state_root.clone();
    let entry = Arc::new(Mutex::new(ConcurrentFixture {
        request: Box::new(request),
        execute: Box::new(execute),
    }));
    {
        let mut map = concurrent_fixtures()
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        assert!(
            map.insert(key.clone(), entry).is_none(),
            "duplicate concurrent fixture for {}",
            key.display()
        );
    }
    let _reset = Reset(key);
    test()
}

/// Candidates whose free-space readings reach their fixture, with the trims scheduled.
fn storage_observers() -> &'static Mutex<HashMap<PathBuf, usize>> {
    static OBSERVERS: OnceLock<Mutex<HashMap<PathBuf, usize>>> = OnceLock::new();
    OBSERVERS.get_or_init(Default::default)
}

/// Sends one candidate's free-space readings and trims to its fixture until dropped. Other
/// fixtures do not see them, so their scripted guests answer only what they test.
pub(in crate::provider) struct StorageObserver(PathBuf);

impl StorageObserver {
    pub(in crate::provider) fn new(candidate: &Candidate) -> Self {
        let key = candidate.state_root.clone();
        let mut observers = storage_observers()
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        assert!(observers.insert(key.clone(), 0).is_none());
        Self(key)
    }

    /// How many times a closing connection scheduled the trim worker.
    pub(in crate::provider) fn scheduled(&self) -> usize {
        storage_observers()
            .lock()
            .unwrap_or_else(|p| p.into_inner())[&self.0]
    }
}

impl Drop for StorageObserver {
    fn drop(&mut self) {
        storage_observers()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&self.0);
    }
}

pub(in crate::provider) fn storage_observed(candidate: &Candidate) -> bool {
    storage_observers()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .contains_key(&candidate.state_root)
}

pub(in crate::provider) fn trim_worker_started(candidate: &Candidate) {
    if let Some(count) = storage_observers()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get_mut(&candidate.state_root)
    {
        *count += 1;
    }
}

pub(in crate::provider) fn thread_local_active(candidate: &Candidate) -> bool {
    #[cfg(target_os = "macos")]
    {
        FIXTURE.with(|fixture| {
            fixture
                .borrow()
                .as_ref()
                .is_some_and(|fixture| fixture.state_root == candidate.state_root)
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = candidate;
        false
    }
}

pub(in crate::provider) fn active(candidate: &Candidate) -> bool {
    if thread_local_active(candidate) {
        return true;
    }
    concurrent_fixtures()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .contains_key(&candidate.state_root)
}

pub(super) fn request(
    candidate: &Candidate,
    method: Method,
    path: &str,
    body: Option<&Value>,
) -> Result<Value, CandidateError> {
    #[cfg(target_os = "macos")]
    {
        let local = FIXTURE.with(|fixture| {
            fixture
                .borrow()
                .as_ref()
                .is_some_and(|f| f.state_root == candidate.state_root)
        });
        if local {
            return FIXTURE.with(|fixture| {
                (fixture.borrow_mut().as_mut().unwrap().request)(method, path, body)
            });
        }
    }
    let entry = concurrent_fixtures()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&candidate.state_root)
        .cloned()
        .expect("active concurrent fixture");
    let mut guard = entry.lock().unwrap_or_else(|p| p.into_inner());
    (guard.request)(method, path, body)
}

pub(in crate::provider) fn execute(
    candidate: &Candidate,
    script: &str,
    arguments: &[&str],
    input: Option<&str>,
) -> Result<String, CandidateError> {
    #[cfg(target_os = "macos")]
    {
        let local = FIXTURE.with(|fixture| {
            fixture
                .borrow()
                .as_ref()
                .is_some_and(|f| f.state_root == candidate.state_root)
        });
        if local {
            return Ok(FIXTURE.with(|fixture| {
                (fixture.borrow_mut().as_mut().unwrap().execute)(script, arguments, input)
            }));
        }
    }
    let entry = concurrent_fixtures()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&candidate.state_root)
        .cloned()
        .expect("active concurrent fixture");
    let mut guard = entry.lock().unwrap_or_else(|p| p.into_inner());
    (guard.execute)(script, arguments, input)
}

#[cfg(target_os = "macos")]
pub(in crate::provider) fn record_write(path: &Path, bytes: Vec<u8>) {
    FIXTURE.with(|fixture| {
        if let Some(fixture) = fixture.borrow_mut().as_mut()
            && fixture.journal == path
        {
            fixture.writes.push(bytes);
        }
    });
}
