//! The launch agent belongs to the active GUI user. Compare both the
//! installed template and the loaded job before managing it. The test
//! transport never invokes launchctl or opens a host service.
mod definition;
mod job;
#[cfg(test)]
mod tests;
use super::{Api, Paths, Plan, Trace, state::State};
use crate::{
    cli::Invocation,
    inputs::{self, update::Update},
    process::interrupted_exit,
    project::registration,
    projects::autostart::TrustedTree,
};
use definition::{Program, Settings};
use job::Job;
use std::{
    path::Path,
    sync::atomic::AtomicUsize,
    thread,
    time::{Duration, Instant},
};

const CHANGED: &str =
    "The launch agent or its owner changed. Inspect hack daemon status and the launchd job.";
const LABEL: &str = "dance.hack.hackd";
type Outcome = Result<String, String>;
type Call<'a> = dyn Fn(&[&str]) -> (i32, String, String) + 'a;

struct Manager<'a> {
    paths: &'a Paths,
    file: &'a Path,
    program: Program,
    ctl: &'a Call<'a>,
    domain: String,
    target: String,
    signal: &'a AtomicUsize,
}

#[cfg(target_os = "macos")]
pub(super) fn configure(
    plan: &Plan,
    cmd: &Invocation,
    paths: &Paths,
    trace: &mut Trace,
    signal: &AtomicUsize,
) -> Option<Outcome> {
    let exe = std::env::current_exe().ok()?;
    let user = crate::settings::absolute(Path::new(&crate::settings::var("HOME")?))?;
    let program = Program::new(user, exe)?;
    let ctl = |args: &[&str]| crate::daemon::service::read("/bin/launchctl", args, signal);
    let manager = Manager::new(plan, paths, program, &ctl, signal);
    manager.trusted()?;
    manager.run(cmd, trace)
}

impl<'a> Manager<'a> {
    fn new(
        plan: &'a Plan,
        paths: &'a Paths,
        program: Program,
        ctl: &'a Call<'a>,
        signal: &'a AtomicUsize,
    ) -> Self {
        // SAFETY: getuid takes no arguments and cannot fail.
        let domain = format!("gui/{}", unsafe { libc::getuid() });
        let target = format!("{domain}/{LABEL}");
        Self {
            paths,
            file: &plan.path,
            program,
            ctl,
            signal,
            domain,
            target,
        }
    }

    fn trusted(&self) -> Option<()> {
        let mut tree = TrustedTree::new(self.signal, true);
        tree.executable(&self.program.exe)?;
        tree.programs(&self.program.search)?;
        let file = tree.path(self.file)?;
        if file.complete && (!file.info.is_file() || file.path != self.file) {
            return None;
        }
        let parent = tree.path(self.file.parent()?)?;
        if !parent.info.is_dir() || !tree.tight(&parent.info) {
            return None;
        }
        tree.finish()
    }

    fn print(&self) -> Option<Job> {
        let (code, text, err) = (self.ctl)(&["print", &self.target]);
        if code == 0 {
            return Job::read(&text, &self.target, self.file, &self.program);
        }
        (code == 113
            || err.contains("Could not find service")
            || err.contains("Could not find specified service"))
        .then_some(Job::Absent)
    }
    fn bound(&self, doc: &str) -> Option<()> {
        (inputs::document(self.file)?? == doc && interrupted_exit(self.signal).is_none())
            .then_some(())
    }
    fn check(&self, job: Job) -> Option<()> {
        let state = State::read(self.paths).ok()?;
        if let Job::Running(pid) = job {
            if state.pid != Some(pid.into())
                || !self.paths.can_probe()
                || !Api::owned(self.paths, pid.try_into().ok()?, self.signal).compatible()
                || !state.listeners().ok()?.contains(&pid)
            {
                return None;
            }
        } else if state.pid.is_some() || !state.listeners().ok()?.is_empty() {
            return None;
        }
        state.check(false).ok()
    }

    fn call(&self, args: &[&str]) -> Result<(), String> {
        if interrupted_exit(self.signal).is_some() {
            return Err(CHANGED.into());
        }
        let (code, _, _) = (self.ctl)(args);
        if code != 0 {
            return Err(format!("launchctl {} failed (exit code {code})", args[0]));
        }
        Ok(())
    }
    fn verify(&self, text: &str, job: Job) -> Result<(), String> {
        self.trusted().ok_or(CHANGED)?;
        self.bound(text).ok_or(CHANGED)?;
        if self.print() != Some(job) {
            return Err(CHANGED.into());
        }
        self.check(job).ok_or(CHANGED)?;
        self.trusted().ok_or(CHANGED)?;
        self.bound(text).ok_or(CHANGED)?;
        Ok(())
    }
    fn wait(&self, doc: &str, ready: bool) -> Result<Job, String> {
        let end = Instant::now() + Duration::from_secs(8);
        while Instant::now() < end {
            self.bound(doc).ok_or(CHANGED)?;
            if let Some(job) = self.print()
                && matches!(job, Job::Running(_)) == ready
                && self.check(job).is_some()
            {
                return Ok(job);
            }
            thread::sleep(Duration::from_millis(100))
        }
        Err(CHANGED.into())
    }
    fn unload(&self, text: &str, job: Job) -> Result<(), String> {
        self.verify(text, job)?;
        if job != Job::Absent {
            self.call(&["bootout", &self.target])?;
            if self.wait(text, false)? != Job::Absent {
                return Err(CHANGED.into());
            }
        }
        Ok(())
    }

    fn activate(&self, text: &str, mut job: Job) -> Result<(), String> {
        if job == Job::Absent {
            self.verify(text, job)?;
            self.call(&[
                "bootstrap",
                &self.domain,
                self.file.to_str().ok_or(CHANGED)?,
            ])?;
            job = self.print().ok_or(CHANGED)?;
        }
        self.bound(text).ok_or(CHANGED)?;
        if job == Job::Idle {
            self.verify(text, job)?;
            self.call(&["kickstart", &self.target])?;
        }
        let running = self.wait(text, true)?;
        self.verify(text, running)?;
        Ok(())
    }

    fn service(&self, action: &str, text: &str, mut job: Job, trace: &mut Trace) -> Outcome {
        trace.manager = "launchd";
        if matches!(action, "stop" | "restart") && matches!(job, Job::Running(_)) {
            self.verify(text, job)?;
            self.call(&["kill", "SIGTERM", &self.target])?;
            job = self.wait(text, false)?;
            trace.action = "stopped";
        }
        if action == "stop" {
            return Ok("hackd stopped (launchd)".into());
        }
        if !matches!(job, Job::Running(_)) {
            self.activate(text, job)?;
            trace.action = if action == "restart" {
                "restarted"
            } else {
                "started"
            };
        } else {
            self.verify(text, job)?;
        }
        Ok("hackd running under launchd".into())
    }

    fn run(&self, cmd: &Invocation, trace: &mut Trace) -> Option<Outcome> {
        let root = self.paths.root.parent()?;
        if root != self.program.home.join(".hack")
            || self.file
                != self
                    .program
                    .home
                    .join("Library/LaunchAgents/dance.hack.hackd.plist")
        {
            return None;
        }
        let action = cmd.path.strip_prefix("daemon ")?;
        let existing = if inputs::absent(self.file) {
            None
        } else {
            Some(inputs::document(self.file)??)
        };
        if let Some(prior) = &existing {
            self.program.identify(prior)?;
        }
        let job = if existing.is_none() && action == "uninstall" {
            Job::Absent
        } else {
            self.print()?
        };
        if existing.is_none() && job != Job::Absent {
            return None;
        }
        if existing.is_some() || action != "uninstall" {
            self.check(job)?;
        }
        if !matches!(action, "install" | "uninstall") {
            return Some(self.service(action, existing.as_deref()?, job, trace));
        }
        let mut settings = Settings::read(&root.join("hack.config.json"), cmd)?;
        let install = action == "install";
        let next = settings.encode(install)?;
        let desired = self.program.render(settings.options)?;
        if install {
            trace.manager = "launchd";
        }
        Some((|| {
            let result = if install {
                self.install(existing.as_deref(), &desired, job, trace)?
            } else {
                if let Some(doc) = &existing {
                    let file = Update::read(self.file).ok_or(CHANGED)?;
                    self.unload(doc, job)?;
                    self.bound(doc).ok_or(CHANGED)?;
                    file.remove(self.signal).map_err(|_| CHANGED)?;
                    "hackd launchd service uninstalled"
                } else {
                    "hackd launchd service was not installed"
                }
            };
            let parent = settings.edit.file.path.parent().ok_or(CHANGED)?;
            if install
                && settings.edit.file.previous().is_none()
                && !inputs::absent(parent)
                && inputs::absent(&settings.edit.file.path)
            {
                settings.edit.file = Update::read(&settings.edit.file.path).ok_or(CHANGED)?;
            }
            settings
                .edit
                .file
                .publish(&next, self.signal, || {
                    if install {
                        self.bound(&desired)
                    } else {
                        inputs::absent(self.file).then_some(())
                    }
                })
                .map_err(|_| CHANGED)?;
            Ok(result.to_owned())
        })())
    }

    fn install(
        &self,
        prior: Option<&str>,
        next: &str,
        job: Job,
        trace: &mut Trace,
    ) -> Result<&'static str, String> {
        let root = self.paths.root.parent().ok_or(CHANGED)?;
        let file = Update::read(self.file).ok_or(CHANGED)?;
        if file.previous() != prior {
            return Err(CHANGED.into());
        }
        registration::directory(root, true).ok_or(CHANGED)?;
        registration::directory(&self.paths.root, true).ok_or(CHANGED)?;
        if prior != Some(next) {
            if let Some(old) = prior {
                self.unload(old, job)?;
            }
            file.publish(next, self.signal, || self.trusted())
                .map_err(|_| CHANGED)?;
            trace.action = "installed";
            self.activate(next, Job::Absent)?;
            Ok("hackd launchd service installed")
        } else {
            self.activate(next, job)?;
            Ok("hackd launchd service already installed (config unchanged)")
        }
    }
}
