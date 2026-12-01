//! Per-stream observations at the application boundary, recorded only by the native watch tests.
use hack_runtime_core::project::watcher::{Change, SourceWatcher};
use std::{
    fmt,
    path::Path,
    sync::{Arc, Mutex},
    thread::ThreadId,
    time::{Duration, Instant},
};

#[derive(Debug, Default)]
struct Events {
    callbacks: u64,
    relevant: u64,
    errors: u64,
    must_scan: u64,
    user_dropped: u64,
    kernel_dropped: u64,
    thread: Option<ThreadId>,
    first_event_elapsed: Option<Duration>,
    last_event_elapsed: Option<Duration>,
}

pub(super) struct WatchProbe {
    watcher: SourceWatcher,
    armed: Instant,
    events: Arc<Mutex<Events>>,
}

impl WatchProbe {
    pub(super) fn arm(name: &str, source: &Path) -> Self {
        #[cfg(target_os = "macos")]
        raw::install();
        let armed = Instant::now();
        let events = Arc::new(Mutex::new(Events::default()));
        let seen = events.clone();
        let watcher = SourceWatcher::with_observer(source, move |event, relevant| {
            let mut seen = seen.lock().unwrap();
            let elapsed = armed.elapsed();
            seen.first_event_elapsed.get_or_insert(elapsed);
            seen.last_event_elapsed = Some(elapsed);
            seen.thread = Some(std::thread::current().id());
            seen.callbacks += 1;
            seen.relevant += u64::from(relevant);
            match event {
                Ok(event) => {
                    seen.must_scan += u64::from(event.need_rescan());
                    match event.info() {
                        Some("rescan: user dropped") => seen.user_dropped += 1,
                        Some("rescan: kernel dropped") => seen.kernel_dropped += 1,
                        _ => {}
                    }
                }
                Err(_) => seen.errors += 1,
            }
        })
        .unwrap_or_else(|error| {
            panic!(
                "{name} registration failed after {:?}: {error:?}",
                armed.elapsed()
            )
        });
        Self {
            watcher,
            armed,
            events,
        }
    }

    pub(super) fn wait(&self, timeout: Duration) -> Option<Change> {
        self.watcher.wait(timeout).unwrap()
    }
}

impl fmt::Debug for WatchProbe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WatchProbe")
            .field("elapsed_since_registration_started", &self.armed.elapsed())
            .field("events", &*self.events.lock().unwrap())
            .finish()
    }
}

// notify traces matched native flags before translation. Ancestor rescans take
// a separate callback path and are counted by Events above. In a focused run
// the two stream threads belong to this test; a silent stream has no thread ID.
#[cfg(target_os = "macos")]
mod raw {
    use std::{
        collections::{BTreeMap, HashMap},
        sync::{LazyLock, Mutex, Once},
        thread::ThreadId,
    };

    #[derive(Default)]
    struct NativeFlags(Mutex<HashMap<ThreadId, BTreeMap<String, u64>>>);
    static FLAGS: LazyLock<NativeFlags> = LazyLock::new(NativeFlags::default);

    impl log::Log for NativeFlags {
        fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
            metadata.target() == "notify::fsevent" && metadata.level() == log::Level::Trace
        }

        fn log(&self, record: &log::Record<'_>) {
            if self.enabled(record.metadata()) {
                let message = record.args().to_string();
                // Keep only the bitset, never the event path.
                let flags = if let Some((_, flags)) = message.rsplit_once(", flag = ") {
                    flags
                } else if let Some(bits) =
                    message.strip_prefix("unknown FSEventStreamEventFlags bits: ")
                {
                    bits
                } else {
                    return;
                };
                let mut streams = self.0.lock().unwrap();
                let counts = streams.entry(std::thread::current().id()).or_default();
                *counts.entry(flags.to_owned()).or_default() += 1;
            }
        }

        fn flush(&self) {}
    }

    pub(super) fn install() {
        static INSTALL: Once = Once::new();
        INSTALL.call_once(|| {
            log::set_logger(&*FLAGS).expect("project contract FSEvents trace logger");
            log::set_max_level(log::LevelFilter::Trace);
        });
    }

    pub(super) fn summary() -> String {
        format!(
            "FSEvents flags by backend thread (this process): {:?}",
            FLAGS.0.lock().unwrap()
        )
    }
}

pub(super) fn backend_summary() -> String {
    #[cfg(target_os = "macos")]
    return raw::summary();
    #[cfg(not(target_os = "macos"))]
    format!(
        "backend={:?}",
        <notify::RecommendedWatcher as notify::Watcher>::kind()
    )
}

// Replace only the native callback in a fresh copy of the contract runner. The
// real backend still schedules and starts its stream, and the normal burst test
// checks the reviewed inventory and every surviving file through SourceWatcher.
#[cfg(target_os = "macos")]
#[test]
fn registered_silent_fsevents_stream_delivers_burst_inventory() {
    use std::{env, process::Command};

    let fixture = super::Fixture::new(super::BASIC);
    let library = fixture.root.join("fsevents-probe.dylib");
    let source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/project_contract/fsevents_probe.c");
    let build = Command::new("/usr/bin/clang")
        .args([
            "-dynamiclib",
            "-framework",
            "CoreServices",
            "-framework",
            "CoreFoundation",
            "-o",
        ])
        .arg(&library)
        .arg(source)
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );

    let run = Command::new(env::current_exe().unwrap())
        .env("DYLD_INSERT_LIBRARIES", library)
        .env("HACK_TEST_SILENT_FSEVENTS", "1")
        .args([
            "--exact",
            "native_watcher_coalesces_a_burst_into_a_complete_inventory",
            "--nocapture",
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&run.stderr);
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(
        run.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{stderr}"
    );
    // Each of the control and subject must have used the interposed functions.
    for evidence in [
        "callback=suppressed",
        "current=1 default_mode=1",
        "FSEventStreamStart=1",
    ] {
        assert_eq!(
            stderr
                .lines()
                .filter(|line| line.contains(evidence))
                .count(),
            2,
            "{stderr}"
        );
    }
    assert!(stderr.contains("silent-stream reconcile"), "{stderr}");
}
