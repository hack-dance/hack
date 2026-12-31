//! Frontend answers for authored starts. Check setup first, then
//! prove that a live observation belongs to the selected generation. A saved
//! receipt alone is never proof of a running project. The lifecycle owner
//! retains all consent, launch, repair and restart decisions.
pub(crate) mod fresh;
mod refusal;
mod report;
#[cfg(test)]
mod tests;

use super::*;
use crate::{activity::Lifecycle, inputs, launcher, saved::Diagnostics};
use hack_runtime_core::provider::setup::{self, InstallationState};
use std::sync::atomic::AtomicUsize;
use timings::Timings;

pub(super) struct Up<'a> {
    cmd: &'a Invocation,
    requested: environment::Requested,
}

fn host_timeout() -> bool {
    std::env::var_os("HACK_COMPOSE_STARTUP_TIMEOUT_MS").is_some()
}

fn global() -> Option<Option<String>> {
    let active = settings::activated_cli_home().ok()?;
    let text = inputs::global_document(active.as_deref())?;
    if let Some(raw) = &text {
        // Other settings can require a warning or a configuration refusal.
        let doc = serde_json::from_str::<Value>(raw).ok()?;
        if let Some(containers) = doc.as_object()?.get("containers")
            && let Some(setting) = containers.as_object()?.get("host_ca_bundle")
            && setting != "off"
        {
            return None;
        }
    }
    Some(text)
}

impl<'a> Up<'a> {
    pub(super) fn parse(cmd: &'a Invocation) -> Option<Self> {
        if !matches!(cmd.path.as_str(), "up" | "restart")
            || !cmd.only(&[
                "path",
                "project",
                "branch",
                "detach",
                "json",
                "no-interactive",
                "env",
                "profile",
                "wait",
                "timings",
                "timings-file",
                "refresh-images",
                "offline",
                "@services",
            ])
            || cmd.flag("refresh-images") && cmd.flag("offline")
            || cmd
                .value("branch")
                .is_some_and(|s| s.is_empty() || s.len() > 256 || s.chars().any(char::is_control))
        {
            return None;
        }
        Some(Self {
            cmd,
            requested: environment::Requested::parse(cmd)?,
        })
    }

    pub(super) fn answer(
        self,
        project: &Project,
        home: &Path,
        exe: &Path,
        path: &Path,
        unchanged: impl Fn() -> bool,
    ) -> Option<io::Result<ExitCode>> {
        if let Err(message) = native::boot::PoolBoot::read() {
            return Some(output::failure(
                self.cmd.flag("json"),
                "E_CONFIG_INVALID",
                message,
            ));
        }
        native::standard_transport()?;
        let config = global()?;
        let authored = Authored::from_root(&project.root)?;
        let doc = hack_config_compiler::read_document(authored.text.as_bytes()).ok()?;
        inputs::import_budget(&doc)?;
        let binary = RuntimeFile::open(path)?;
        let destination = timings::Destination::prepare(
            self.cmd.value("timings-file"),
            timings::Timeline::lifecycle(self.cmd),
            home,
        )?;
        let restart = self.cmd.path == "restart";
        if restart && self.cmd.values("@services").next().is_some() {
            return None;
        }
        let mut timings = Timings::start()?;
        let activity = timings.measure("cli.autostart", || Lifecycle::select(self.cmd, project))?;
        let signals = QuitSignals::listen().ok()?;
        let signal = &signals.status;
        // Timing samples can fail after the measured closure. Publish the
        // pause change outside that closure, then keep the result here.
        let (activity, effect) =
            match intent::prepare(activity, self.cmd, project, &authored, signal, true)? {
                Ok(pair) => pair,
                Err(e) => return Some(e.show(self.cmd)),
            };
        let check = || {
            binary.check(path)?;
            (unchanged()
                && authored.unchanged()
                && config::selected_engine(Some((&doc, &project.root)))? == Engine::Native
                && activity.admitted()
                && native::bundled(exe)?.as_path() == path
                && global()? == config)
                .then_some(())
        };
        let mut after_setup = false;
        let mut retirement = None;
        let answer = (|| {
            check()?;
            let root = home.to_owned();
            let inspection = timings.measure("runtime.request", || {
                bounded_read(signal, Duration::from_secs(30), move || {
                    setup::inspect_home(&root)
                })?
                .ok()
            })?;
            check()?;
            if inspection.state != InstallationState::Ready {
                return refusal::setup(inspection, exe, self.cmd);
            }
            after_setup = true;
            if self.cmd.values("@services").next().is_some() {
                return Some(refusal::targeted(self.cmd));
            }
            let start = Instant::now();
            let name = doc["name"].as_str().filter(|s| !s.is_empty())?;
            let mut candidate = Candidate::discover_installed(home).ok()?;
            candidate.executable = path.to_owned();
            let mut saved = Selection::read(project, home, self.cmd.value("branch"), &candidate)?;
            if restart || saved.run.is_none() {
                saved.route_history_clear()?;
            }
            if restart {
                if let Some(answer) = refusal::start_cap(self.cmd, &doc, host_timeout()) {
                    return Some(answer);
                }
                return fresh::Preparation {
                    up: &self,
                    project,
                    candidate: &candidate,
                    doc: &doc,
                    start,
                    signal,
                }
                .restart(exe, &mut saved, check, &mut timings);
            }
            if saved.run.is_none() {
                let Some(refused) = refusal::start_cap(self.cmd, &doc, host_timeout()) else {
                    return fresh::Preparation {
                        up: &self,
                        project,
                        candidate: &candidate,
                        doc: &doc,
                        start,
                        signal,
                    }
                    .launch(
                        exe,
                        || {
                            check()?;
                            saved.check()
                        },
                        &mut timings,
                    );
                };
                // Measure the actual prelaunch work even though the cap
                // prevents a new owner from being started.
                timings.measure("cli.owner.prepare", || {
                    let empty =
                        crate::saved::EmptyStore::select(&project.root, &project.dir, home)?;
                    check()?;
                    empty.check()?;
                    saved.check()
                })?;
                return Some(refused);
            }
            // An attached start cannot silently adopt an existing owner.
            if !self.cmd.flag("detach") && !self.cmd.flag("json") {
                return None;
            }
            let (answer, diagnostics) =
                self.observe(&mut saved, &project.dir, &mut timings, |run| {
                    check()?;
                    bounded_read(signal, Duration::from_secs(15), move || {
                        Request::Status.invoke(&candidate, &run)
                    })?
                    .ok()
                })?;
            check()?;
            if matches!(answer, report::Observed::Running(_)) && !diagnostics.empty() {
                retirement = Some((saved, diagnostics));
            }
            answer.report(self.cmd, name, start, exe)
        })();
        // No notice, log entry or output on a handoff. An interrupt is a
        // terminal result even if it raced a read that would otherwise defer.
        let (result, error) = if let Some(code) = interrupted_exit(signal) {
            (Ok(code), None)
        } else {
            let Some(answer) = answer else {
                return effect.unavailable(self.cmd);
            };
            let error = answer.error();
            if error.is_none()
                && let Some(root) = activity.registry_home()
            {
                let _ = crate::project::registration::authored_up(
                    root, self.cmd, project, &doc, signal, check,
                );
            }
            // Timing failures after dispatch cannot authorize replay.
            let records = timings.complete(error.is_some()).unwrap_or_default();
            let published = destination.publish(records, signal);
            let result =
                interrupted_exit(signal).map_or_else(|| answer.print(&doc, signal, published), Ok);
            if matches!(result, Ok(ExitCode::SUCCESS))
                && let Some((saved, diagnostics)) = retirement
            {
                diagnostics.retire(|| {
                    check().is_some()
                        && saved.check().is_some()
                        && interrupted_exit(signal).is_none()
                });
            }
            (interrupted_exit(signal).map_or(result, Ok), error)
        };
        activity.finish_up(&result, error, after_setup, restart);
        Some(result)
    }

    fn observe(
        &self,
        saved: &mut Selection,
        dir: &Path,
        timings: &mut Timings,
        read: impl FnOnce(String) -> Option<Value>,
    ) -> Option<(report::Observed, Diagnostics)> {
        let diagnostics = Diagnostics::capture(dir)?;
        let run = saved.run.clone()?;
        let matches = self
            .requested
            .matches(saved, dir, self.cmd.value("branch"))?;
        saved.check()?;
        let value = timings.measure("runtime.request", || read(run.clone()))?;
        let ready = saved.receipt.as_ref()?;
        let Report::Status(status) = parsed(&Request::Status, &run, ready, value)? else {
            return None;
        };
        let result = report::classify(&status, ready.readiness(), matches)?;
        saved.check()?;
        diagnostics.check()?;
        Some((result, diagnostics))
    }
}
