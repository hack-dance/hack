#[cfg(direct_stream)]
pub(super) mod stream;
use super::{
    Client,
    input::{Input, Values},
    status::service_name,
};
use crate::{
    cli::Invocation,
    output,
    project::Project,
    saved::direct::{Phase, Run, Store},
};
use serde::{Deserialize, Serialize};
use std::{io, path::Path, process::ExitCode, sync::atomic::AtomicUsize};

const EXEC_SELECTION: &str = "Native exec does not support --env or --profile changes; it uses the running service environment.";
const EMPTY_RUN: &str = "Native `hack run` does not accept an empty --env or --profile value. Omit the option to use the running selection, or pass the env or profiles `hack up` started with. No command ran.";
pub(super) const UNSUPPORTED: &str =
    "Expected a service and command with supported options. No command ran.";
const CHANGED: &str = "Native fresh exec selection changed since startup: the service, environment or overlay this run started with is no longer selected. Restart the project to apply the current configuration; no command was requested. Values omitted.";
const UNAVAILABLE: &str = "Native fresh exec environment could not be resolved; no command was requested. Values omitted.";

pub(super) fn command_options(cmd: &Invocation) -> bool {
    matches!(cmd.path.as_str(), "exec" | "run")
        && cmd.only(&[
            "path",
            "project",
            "branch",
            "no-interactive",
            "workdir",
            "@service",
            "@cmd",
            "env",
            "profile",
        ])
}

pub(crate) fn empty_selection(cmd: &Invocation) -> Option<&'static str> {
    let empty = cmd
        .value("env")
        .is_some_and(|v| crate::settings::trim(v).is_empty())
        || cmd
            .value("profile")
            .is_some_and(|v| v.split(',').all(|p| crate::settings::trim(p).is_empty()));
    match cmd.path.as_str() {
        "run" if empty => Some(EMPTY_RUN),
        "exec" if empty => Some(EXEC_SELECTION),
        _ => None,
    }
}

pub(super) fn selection_refusal(cmd: &Invocation) -> Option<&'static str> {
    let env = cmd.value("env");
    let profile = cmd.value("profile");
    match cmd.path.as_str() {
        "exec" if (env.is_some() || profile.is_some()) && command_options(cmd) => {
            Some(EXEC_SELECTION)
        }
        "run" => empty_selection(cmd),
        _ => None,
    }
}

// stack_exec_from_stdin reserves frame overhead and one byte of lookahead per stream.
const MAX_OUTPUT: usize = (61_440 - 1_024) / 2 - 1;

#[derive(Debug, PartialEq, Serialize)]
pub(super) struct Command<'a> {
    service: &'a str,
    argv: Vec<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workdir: Option<&'a str>,
}
#[derive(Serialize)]
struct Payload<'a> {
    #[serde(flatten)]
    command: &'a Command<'a>,
    environment: &'a Values,
}
#[derive(Deserialize)]
pub(super) struct Completion {
    service: String,
    exit_code: i16,
    stdout_bytes: Vec<u8>,
    stderr_bytes: Vec<u8>,
    truncated: bool,
    #[serde(skip)]
    pub(super) warning: Option<String>,
}

/// Bounded exec, attached exec and one-offs share the same captured
/// service inputs. Keep source keys for fingerprints and destination
/// keys for the private guest request.
#[cfg(direct_authored)]
struct AuthoredValues {
    plan: crate::config::ServicePlan,
    source: Values,
    destination: Values,
}

#[cfg(direct_authored)]
impl AuthoredValues {
    fn resolve(client: &Client<'_>, run: &Run, service: &str) -> Option<Result<Self, String>> {
        let plan = crate::config::ServicePlan::prepare(
            client.project,
            client.branch,
            &run.profiles,
            Some(run.effective_env_name.clone()),
            service,
            client.signal,
        )?;
        if let Some(issue) = plan.external_issue() {
            plan.check(client.signal)?;
            return Some(Err(issue.to_owned()));
        }
        let source = plan.source_values()?;
        let destination = plan.destinations(&source)?;
        plan.check(client.signal)?;
        Some(Ok(Self {
            plan,
            source,
            destination,
        }))
    }

    fn current(&self, client: &Client<'_>, run: &Run, service: &str) -> Option<()> {
        self.plan.check(client.signal)?;
        let fresh = Self::resolve(client, run, service)?.ok()?;
        (self.source == fresh.source && self.destination == fresh.destination).then_some(())
    }
}

impl<'a> Command<'a> {
    pub fn parse(cmd: &'a Invocation) -> Option<Self> {
        if !command_options(cmd) || selection_refusal(cmd).is_some() {
            return None;
        }
        let crate::native::Arguments {
            service,
            argv,
            workdir,
        } = crate::native::Arguments::parse(cmd)?;
        if !service_name(service) || argv.len() > 128 {
            return None;
        }
        Some(Self {
            service,
            workdir,
            argv,
        })
    }
    // Distinguish a missing service from unreadable values before submitting
    // anything. A later transport or identity failure cannot make that claim.
    pub fn prepare(
        &self,
        project: &Project,
        home: &Path,
        run: &Run,
        signal: &AtomicUsize,
    ) -> Result<Input, &'static str> {
        let (version, doc) = super::input::document(project).ok_or(UNAVAILABLE)?;
        let services = doc
            .get("services")
            .and_then(|s| s.as_mapping())
            .ok_or(UNAVAILABLE)?;
        let config = services
            .get(self.service)
            .ok_or(CHANGED)?
            .as_mapping()
            .ok_or(UNAVAILABLE)?;
        if !super::input::active(config, &run.profiles).ok_or(UNAVAILABLE)? {
            return Err(CHANGED);
        }
        let input = self.read(project, home, run, signal).ok_or(UNAVAILABLE)?;
        if input.compose().ok_or(UNAVAILABLE)?.original != version || !input.selected(run) {
            return Err(CHANGED);
        }
        Ok(input)
    }
    pub fn read(
        &self,
        project: &Project,
        home: &Path,
        run: &Run,
        signal: &AtomicUsize,
    ) -> Option<Input> {
        Input::read(
            project,
            home,
            Some(run.effective_env_name.clone()),
            &run.profiles,
            super::input::Target::Service(self.service),
            signal,
        )
    }
    #[cfg(direct_authored)]
    pub fn authored(&self, client: &Client<'_>, store: &Store, run: &Run) -> Option<super::Reply> {
        if run.direct.phase != Phase::Running {
            return None;
        }
        let values = match AuthoredValues::resolve(client, run, self.service) {
            Some(Ok(values)) => values,
            Some(Err(message)) => return Some(super::Reply::ExternalInput(message)),
            None => return Some(super::Reply::InvalidSelection(UNAVAILABLE)),
        };
        let payload = Payload {
            command: self,
            environment: &values.destination,
        };
        let mut reply: Completion =
            client.request_checked(store, run, "exec", payload, None, || {
                values.current(client, run, self.service)
            })?;
        reply.valid(self.service).then_some(())?;
        reply.warning = super::environment::warning_for(store, run, self.service, &values.source);
        Some(super::Reply::Exec(reply))
    }

    pub fn execute(
        &self,
        client: &Client<'_>,
        store: &Store,
        run: &Run,
        input: &Input,
        home: &Path,
    ) -> Option<Completion> {
        if run.direct.phase != Phase::Running
            || !input.selected(run)
            || !input.services.contains(self.service)
        {
            return None;
        }
        let empty = Values::new();
        let payload = Payload {
            command: self,
            environment: input
                .compose()?
                .environment
                .get(self.service)
                .unwrap_or(&empty),
        };
        let mut reply: Completion =
            client.request_checked(store, run, "exec", payload, None, || {
                let current = self.read(client.project, home, run, client.signal)?;
                (current == *input).then_some(())
            })?;
        reply.valid(self.service).then_some(())?;
        reply.warning = super::environment::warning(store, run, self.service, input);
        Some(reply)
    }
}
impl Completion {
    fn valid(&self, service: &str) -> bool {
        self.service == service
            && (-127..=255).contains(&self.exit_code)
            && self.stdout_bytes.len() <= MAX_OUTPUT
            && self.stderr_bytes.len() <= MAX_OUTPUT
    }
    pub fn status(&self) -> ExitCode {
        ExitCode::from(if self.exit_code < 0 {
            (128 - self.exit_code) as u8
        } else {
            self.exit_code as u8
        })
    }
    pub(super) fn stderr(&self) -> Vec<u8> {
        let mut bytes = self.stderr_bytes.clone();
        if self.truncated {
            bytes.extend_from_slice(b"hack exec output is incomplete. The direct VM returned at most 30,207 bytes per stream.\n");
        }
        bytes
    }
    pub fn print(&self, signal: &AtomicUsize) -> io::Result<ExitCode> {
        if let Some(text) = &self.warning {
            output::stream::Writer::open(io::stderr(), signal)?.write(text.as_bytes().to_vec())?;
        }
        if !self.stdout_bytes.is_empty() {
            output::stream::Writer::stdout(signal)?.write(self.stdout_bytes.clone())?;
        }
        if !self.stderr_bytes.is_empty() || self.truncated {
            output::stream::Writer::open(io::stderr(), signal)?.write(self.stderr())?;
        }
        Ok(self.status())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn direct_exec_cannot_select_an_environment_or_profile_even_when_empty() {
        use crate::cli::CLI;
        for (option, value) in [
            ("--env", "dev"),
            ("--env", ""),
            ("--env", "\u{feff}"),
            ("--profile", ", "),
            ("--profile", " ,\u{feff}"),
            ("--profile", "web,"),
        ] {
            let exec = CLI
                .parse(&["exec", option, value, "web", "--", "true"].map(Into::into))
                .unwrap();
            assert_eq!(selection_refusal(&exec), Some(EXEC_SELECTION));
            let run = CLI
                .parse(&["run", option, value, "web", "--", "true"].map(Into::into))
                .unwrap();
            assert_eq!(
                selection_refusal(&run),
                matches!(value, "" | ", " | "\u{feff}" | " ,\u{feff}").then_some(EMPTY_RUN)
            );
        }
        let exec = CLI
            .parse(&["exec", "web", "--", "cmd", "--env", "dev"].map(Into::into))
            .unwrap();
        assert!(selection_refusal(&exec).is_none());
    }
    #[test]
    fn graph_and_direct_commands_keep_their_respective_limits() {
        use crate::{cli::CLI, native::Arguments};
        for op in ["exec", "run"] {
            let mut words = vec![op, "web", "--"];
            for count in 0..=257 {
                if matches!(count, 0 | 1 | 128 | 129 | 256 | 257) {
                    let args = CLI
                        .parse(&words.iter().map(Into::into).collect::<Vec<_>>())
                        .unwrap();
                    assert_eq!(
                        Arguments::with_service_default(&args).is_some(),
                        (count > 0 || op == "run") && count <= 256
                    );
                    assert_eq!(
                        Arguments::parse(&args).is_some(),
                        (1..=256).contains(&count)
                    );
                    assert_eq!(Command::parse(&args).is_some(), (1..=128).contains(&count));
                }
                words.push("x");
            }
            let args = CLI
                .parse(&[op, "web.api", "--", "true"].map(Into::into))
                .unwrap();
            assert!(Arguments::parse(&args).is_some());
            assert!(Command::parse(&args).is_none());
        }
    }

    #[test]
    fn raw_bytes_and_signals_preserve_the_direct_limit() {
        let mut reply = Completion {
            service: "web".into(),
            exit_code: -9,
            stdout_bytes: vec![0, 255],
            stderr_bytes: vec![254],
            truncated: true,
            warning: None,
        };
        assert_eq!(reply.status(), ExitCode::from(137));
        assert_eq!(reply.stderr()[0], 254);
        assert!(reply.stderr().ends_with(b"30,207 bytes per stream.\n"));
        reply.truncated = false;
        reply.stdout_bytes = vec![0; MAX_OUTPUT];
        assert!(reply.valid("web"));
        assert!(!reply.truncated);
        reply.stdout_bytes.push(0);
        assert!(!reply.valid("web"));
        assert_eq!(reply.stderr(), [254]);
    }
}
