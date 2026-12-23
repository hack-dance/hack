//! Interactive Direct exec and disposable runs. Once a Direct mapping is
//! selected every outcome is final, including lost acknowledgement.
mod relay;
use super::{Client, Command, Invocation, Phase, Run, Store, UNAVAILABLE, Values};
use crate::{
    native::direct::{Details, Request, Scope, environment},
    output,
    process::interrupted_exit,
};
use hack_runtime_core::provider::direct_project;
use hack_vmm::stack_runner::attach::{self, Launch};
use std::{
    io::{self, IsTerminal},
    process::ExitCode,
};

const UNCONFIRMED: &str = "The guest did not confirm completion. Hack did not retry the command. Check hack ps and the service logs before deciding whether to retry.";
const NO_GUEST: &str = "The running Direct VM could not accept this command. No command ran. Check hack ps and the installed guest version.";
const SELECTION: &str = "Native run requires the environment and profiles selected at startup. Omit --env and --profile to inherit them. No command ran.";

pub(in crate::native::direct) fn selected(cmd: &Invocation) -> bool {
    cmd.path == "run"
        || (cmd.path == "exec"
            && !cmd.flag("no-interactive")
            && crate::settings::non_interactive() == Some(false)
            && io::stdin().is_terminal()
            && io::stdout().is_terminal())
}

fn matches_selection(cmd: &Invocation, overlay: Option<&str>, saved: &[String]) -> bool {
    // Startup accepts an explicitly selected base environment as well as
    // omitted selectors. A blank run selector remains a usage error.
    if super::selection_refusal(cmd).is_some() {
        return false;
    }
    let Some(selection) = crate::native::direct::prepare::selectors(cmd) else {
        return false;
    };
    if selection
        .overlay
        .as_ref()
        .is_some_and(|choice| choice.as_deref() != overlay)
    {
        return false;
    }
    if let Some(mut profiles) = selection.profiles {
        profiles.sort_unstable_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
        profiles.dedup();
        if profiles != saved {
            return false;
        }
    }
    true
}

pub(in crate::native::direct) fn execute(
    cmd: &Invocation,
    client: &Client<'_>,
    store: &Store,
    run: &Run,
    expected: Option<&str>,
    delivery: Option<&crate::background::direct::Delivery>,
) -> io::Result<ExitCode> {
    let json = cmd.flag("json");
    let Some(command) = Command::parse(cmd) else {
        return output::failure(json, "E_USAGE", super::UNSUPPORTED);
    };
    if !matches_selection(cmd, run.effective_env_name.as_deref(), &run.profiles) {
        return output::failure(json, "E_USAGE", SELECTION);
    }
    if run.direct.phase != Phase::Running || client.check(store).is_none() {
        return output::closed(json, NO_GUEST);
    }
    let one_off = cmd.path == "run";
    let attach = Attachment {
        client,
        store,
        run,
        command,
        one_off,
        expected,
        delivery,
    };
    let result = if store.authored() {
        attach.authored(json)
    } else {
        attach.compose()
    };
    match result {
        Some(status) => status,
        None => output::closed(json, UNAVAILABLE),
    }
}

struct Attachment<'a, 'b> {
    client: &'a Client<'b>,
    store: &'a Store,
    run: &'a Run,
    command: Command<'a>,
    one_off: bool,
    expected: Option<&'a str>,
    delivery: Option<&'a crate::background::direct::Delivery>,
}

impl Attachment<'_, '_> {
    fn authored(&self, json: bool) -> Option<io::Result<ExitCode>> {
        let service = self.command.service;
        let values = match super::AuthoredValues::resolve(self.client, self.run, service)? {
            Ok(values) => values,
            Err(message) => {
                self.client.check(self.store)?;
                return Some(output::failure(json, "E_ENV_SOURCE_UNAVAILABLE", &message));
            }
        };
        let warning = environment::warning_for(self.store, self.run, service, &values.source);
        self.start(&values.destination, warning, || {
            values.current(self.client, self.run, service)
        })
    }

    fn compose(&self) -> Option<io::Result<ExitCode>> {
        let client = self.client;
        // Managed layers and migration records belong to the CLI, even
        // when the VM keeps its data under a separate Native home.
        let home = crate::native::selected_cli_home()?;
        let read = || {
            self.command
                .prepare(client.project, &home, self.run, client.signal)
        };
        let input = match read() {
            Ok(input) => input,
            Err(message) => return Some(output::failure(false, "E_USAGE", message)),
        };
        let values = input
            .compose()?
            .environment
            .get(self.command.service)
            .cloned()
            .unwrap_or_default();
        let warning = environment::warning(self.store, self.run, self.command.service, &input);
        self.start(&values, warning, || (read().ok()? == input).then_some(()))
    }

    fn start(
        &self,
        values: &Values,
        warning: Option<String>,
        fresh: impl FnOnce() -> Option<()>,
    ) -> Option<io::Result<ExitCode>> {
        let client = self.client;
        let run = self.run;
        let signal = client.signal;
        let candidate = client.candidate()?;
        let request = Request {
            scope: Scope {
                project: &client.project.root,
                namespace: &run.namespace,
                branch: client.branch,
                owner: &run.owner,
                run: &run.run,
            },
            boot: run.direct.boot.as_deref(),
            timeout_ms: 30_000,
            details: Details {
                service: Some(self.command.service),
                tail: None,
            },
        };
        let bytes = serde_json::to_vec(&request).ok()?;
        let req = direct_project::Request::read(&bytes[..], "exec").ok()?;
        let lease = direct_project::attach::admit(&candidate, &req).ok()?;
        let Ok(ready) = attach::open(
            lease.path(),
            lease.id(),
            lease.boot(),
            lease.service(),
            self.one_off,
        ) else {
            return Some(output::closed(false, NO_GUEST));
        };
        if let Some(expected) = self.expected
            && super::super::status::container_id(run, self.command.service, ready.service_pid())?
                != expected
        {
            return Some(output::closed(
                false,
                "The selected service changed. No command ran. Refresh the dashboard.",
            ));
        }
        let mut console = relay::Console::prepare(!self.one_off, signal).ok()?;
        let launch = Launch {
            argv: self
                .command
                .argv
                .iter()
                .map(|arg| (*arg).to_owned())
                .collect(),
            env: values
                .iter()
                .map(|(key, value)| format!("{key}={value}"))
                .collect(),
            workdir: self.command.workdir.unwrap_or_default().into(),
            terminal: console.size(),
        };
        let cancelled = || interrupted_exit(signal).is_some();
        let mut confirmed = false;
        let connection = ready.submit(
            launch,
            || {
                confirmed = fresh().is_some()
                    && client.check(self.store).is_some()
                    && self.store.run() == Some(run)
                    && console.activate();
                confirmed
            },
            cancelled,
        );
        drop(lease);
        // Only a submitted launch warrants a stale-environment warning. A
        // blocked or closed diagnostic stream must not lose the live relay.
        if connection.is_ok()
            && let Some(text) = warning
            && let Ok(writer) = output::stream::Writer::open(io::stderr(), signal)
        {
            let end = std::time::Instant::now() + std::time::Duration::from_millis(250);
            let _ = writer.write_until(text.into_bytes(), Some(end));
        }
        let status = connection
            .ok()
            .and_then(|stream| console.relay(stream).ok());
        if status.is_some()
            && let Some(delivery) = self.delivery
        {
            delivery.confirm();
        }
        let restored = console.restore();
        drop(console);
        Some(if !restored {
            output::closed(
                false,
                "Could not restore the terminal after the Direct VM command. Hack did not retry it.",
            )
        } else if let Some(exit) = interrupted_exit(signal).or(status) {
            Ok(exit)
        } else if !confirmed {
            output::closed(
                false,
                "Could not confirm the current Direct VM inputs or terminal. No command ran.",
            )
        } else {
            output::closed(false, UNCONFIRMED)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::matches_selection;
    use crate::cli::CLI;

    #[test]
    fn base_aliases_are_explicit_and_never_match_a_named_overlay() {
        for (value, base) in [
            ("base", true),
            ("DeFaUlt", true),
            (" none ", true),
            ("\u{feff}BASE", true),
            ("", false),
            ("\u{feff}", false),
            (" ", false),
            ("INVALID!", false),
            ("prod", false),
        ] {
            let run = CLI
                .parse(&["run", "--env", value, "web", "--", "true"].map(Into::into))
                .unwrap();
            assert_eq!(matches_selection(&run, None, &[]), base);
            assert!(!matches_selection(&run, Some("qa"), &[]));
        }
    }

    #[test]
    fn run_inherits_omitted_selectors_and_compares_the_stored_utf16_profile_order() {
        // A supplementary character sorts before U+E000 in the stored
        // JavaScript order. UTF-8 byte ordering would reverse them.
        let profiles = vec!["web".into(), "\u{10000}".into(), "\u{e000}".into()];
        for (args, ok) in [
            (&[][..], true),
            (&["--env", " qa "], true),
            (&["--env", "prod"], false),
            (&["--profile", "\u{e000}, web, \u{10000}, web"], true),
            (&["--profile", "web"], false),
            (&["--profile", " , "], false),
            (&["--profile", "web, \u{10000}, \u{e000}, extra"], false),
        ] {
            let args = [&["run"][..], args, &["web", "--", "cmd", "--env", "other"]].concat();
            let cmd = CLI
                .parse(&args.into_iter().map(Into::into).collect::<Vec<_>>())
                .unwrap();
            assert_eq!(matches_selection(&cmd, Some("qa"), &profiles), ok);
        }
    }
}
