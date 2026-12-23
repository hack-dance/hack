//! Only stop logging containers that Compose identifies with this home.
//! Multiple Hack homes can share one Docker daemon and project label.
use super::*;
use std::path::Path;
pub(super) struct Choice {
    pub(super) enabled: bool,
    persist: bool,
    inferred: bool,
    pub(super) pending: Option<install::assets::Files>,
    file: Prior,
    directory: bool,
}

fn logging_file(home: &Path) -> Option<Prior> {
    if inputs::absent(&home.join("logging")) {
        return Some(Prior {
            text: None,
            meta: None,
        });
    }
    Prior::read(&home.join("logging/docker-compose.yml"))
}

impl Choice {
    pub(super) fn read(
        cmd: &Invocation,
        stack: &Stack,
        doc: &Value,
        installed: bool,
    ) -> Option<Self> {
        let directory = stack.home.join("logging").try_exists().ok()?;
        let file = logging_file(&stack.home)?;
        let explicit = cmd.flag("logging") || cmd.flag("no-logging");
        let inferred = !explicit && doc.pointer("/logging/enabled").is_none() && directory;
        let enabled = if explicit {
            cmd.flag("logging")
        } else {
            observe::logging_enabled(&stack.home)?
        };
        let pending = if enabled && installed && file.text.is_none() {
            Some(install::assets::Files::logging(&stack.home)?)
        } else {
            None
        };
        Some(Self {
            enabled,
            pending,
            persist: explicit || inferred,
            inferred,
            file,
            directory,
        })
    }

    pub(super) fn materialize(
        &mut self,
        stack: &Stack,
        signal: &AtomicUsize,
        valid: &dyn Fn() -> bool,
    ) -> Result<Option<install::assets::Files>, Problem> {
        let Some(mut files) = self.pending.take() else {
            return Ok(None);
        };
        if !valid() || !self.current(stack) || !files.current() {
            return Err(Problem::changed());
        }
        if super::super::probe(
            stack.command().args(["compose", "version", "--short"]),
            signal,
        )
        .is_none()
        {
            return Err(Problem::new(
                "E_DOCKER_UNAVAILABLE",
                crate::compose::NO_COMPOSE,
            ));
        }
        let fast = install::networks::fast(stack, signal);
        if !valid() {
            return Err(Problem::changed());
        }
        files
            .ensure(signal)
            .and_then(|()| files.write(false, fast, valid))
            .map_err(|_| Problem::changed())?;
        self.file = logging_file(&stack.home).ok_or_else(Problem::changed)?;
        self.directory = true;
        if self.file.text.is_none() || !files.current() {
            return Err(Problem::changed());
        }
        Ok(Some(files))
    }

    pub(super) fn current(&self, stack: &Stack) -> bool {
        stack.home.join("logging").try_exists().ok() == Some(self.directory)
            && logging_file(&stack.home).as_ref() == Some(&self.file)
    }
}

impl Runner<'_> {
    pub(super) fn save_logging(&self) -> Result<Prior, Problem> {
        let choice = &self.plan.logging;
        let enabled = choice.enabled;
        let current = || {
            self.check()
                .ok()
                .filter(|_| Prior::read(&self.plan.config).as_ref() == Some(&self.plan.original))
        };
        if current().is_none() {
            return Err(Problem::changed());
        }
        let saved = if choice.persist {
            crate::config::save_logging(&self.plan.config, enabled, self.signal, current)
        } else {
            None
        };
        if choice.persist && saved.is_none() {
            if current().is_none() {
                return Err(Problem::changed());
            }
            self.log("WARN",&format!("logging.enabled={enabled} was not saved. This run uses it. Later runs follow the saved setting."));
        } else if choice.inferred {
            self.log("INFO","This home already ran the logging stack, so it stays on: saved logging.enabled=true. Turn it off with: hack global up --no-logging")
        }
        let after = Prior::read(&self.plan.config).ok_or_else(Problem::changed)?;
        if match saved {
            Some(s) => after.text.as_ref() != Some(&s),
            None => after != self.plan.original,
        } {
            return Err(Problem::changed());
        }
        Ok(after)
    }

    pub(super) fn logging(&self) -> Result<(), Problem> {
        self.check()?;
        if self.plan.logging.enabled {
            self.start(Service::Logging)?;
            return self.wait(Service::Logging);
        }
        let ids=self.logging_ids().ok_or_else(||Problem::failed("Logging is off, but Docker could not be asked for its containers, so none were stopped.\nThey may still be running. Retry: hack global up --no-logging"))?;
        if !ids.is_empty() {
            if self.logging_ids().as_ref() != Some(&ids) {
                return Err(Problem::changed());
            }
            let status = self.run(self.stack.command().arg("stop").args(&ids))?;
            if status != 0 {
                return Err(Problem::child(
                    status,
                    &format!(
                        "Logging is off, but its containers could not be stopped (docker stop exited {status}).\nThey may still be running. Retry: hack global up --no-logging"
                    ),
                ));
            }
        }
        self.log("INFO","Logging stack (Loki, Alloy, Grafana) is off; `hack logs` reads container logs. Turn it on with: hack global up --logging");
        Ok(())
    }

    fn logging_ids(&self) -> Option<Vec<String>> {
        let out = self.read(self.stack.command().args([
            "ps",
            "--filter",
            "label=com.docker.compose.project=hack-logging",
            "--format",
            "{{.ID}}\t{{.Label \"com.docker.compose.project.working_dir\"}}",
        ]))?;
        let dir = self.stack.home.join("logging");
        let real = dir.canonicalize().ok();
        let mut ids = Vec::new();
        for line in std::str::from_utf8(&out)
            .ok()?
            .lines()
            .filter(|s| !s.is_empty())
        {
            let (id, label) = line.split_once('\t')?;
            let path = Path::new(label);
            if path != dir && real.as_deref() != Some(path) {
                continue;
            }
            if !(12..=64).contains(&id.len()) || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
                return None;
            }
            ids.push(id.to_owned())
        }
        ids.sort_unstable();
        ids.dedup();
        Some(ids)
    }
}
