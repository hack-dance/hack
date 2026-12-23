//! OS keychain commands. A prompt, backend call or signal always ends
//! native dispatch. Values never enter an argument or a child process.
mod keychain;
pub(crate) mod store;
use crate::{
    cli::Invocation,
    output,
    process::{QuitSignals, interrupted_exit},
    prompt, settings,
};
use keychain::{Operation, Reply};
use std::{
    io::{self, Write},
    process::ExitCode,
    sync::atomic::AtomicUsize,
};
use zeroize::Zeroizing;

fn required(what: &str, hint: &str) -> io::Result<ExitCode> {
    output::failure(
        false,
        "E_INTERACTIVE_REQUIRED",
        &format!(
            "Interactive input required: {what}. Non-interactive run detected (no TTY, HACK_NO_INTERACTIVE, or --no-interactive). {hint}"
        ),
    )
}
fn canceled(err: prompt::Error, signal: &AtomicUsize) -> io::Result<ExitCode> {
    if let Some(exit) = interrupted_exit(signal) {
        return Ok(exit);
    }
    match err {
        prompt::Error::Canceled => Ok(ExitCode::FAILURE),
        prompt::Error::TooLong => output::closed(false, "The input exceeds 64 KiB."),
        prompt::Error::Terminal => output::closed(false, "Could not confirm the input terminal."),
    }
}

fn execute(cmd: &Invocation, interactive: bool, signals: &QuitSignals) -> io::Result<ExitCode> {
    let signal = &signals.status;
    let service = cmd.value("service").unwrap_or("hack-cli");
    let supplied = cmd.value("@name").map(settings::trim).unwrap_or_default();
    let entered;
    let name = if !supplied.is_empty() {
        supplied
    } else if !interactive {
        return required(
            "a secret name is required",
            "Pass the name as an argument (e.g. `hack secrets get <name>`).",
        );
    } else {
        entered = match prompt::ask(signal, |p| {
            p.text("Secret name:", false, |t| {
                settings::trim(t).is_empty().then_some("Required")
            })
        }) {
            Ok(name) => name,
            Err(err) => return canceled(err, signal),
        };
        settings::trim(&entered)
    };
    let display = output::label(name);
    let service_label = output::label(service);
    let label = format!("\"{display}\" ({service_label})");
    let operation = match cmd.path.as_str() {
        "secrets get" => Operation::Get,
        "secrets set" => {
            if !interactive {
                return required(
                    &format!("a value for secret \"{display}\" is required"),
                    "Run `hack secrets set <name>` in a terminal; the value is read from a hidden prompt and never from an argument.",
                );
            }
            let value = prompt::ask(signal, |p| {
                p.text(&format!("Value for {label}:"), true, |v| {
                    v.is_empty().then_some("Required")
                })
            });
            match value {
                Ok(value) => Operation::Set(Zeroizing::new(value)),
                Err(err) => return canceled(err, signal),
            }
        }
        "secrets delete" => {
            if !cmd.flag("yes") {
                let question = format!("Delete secret {label}?");
                if !interactive {
                    return required(
                        &question,
                        "Pass --yes to confirm the deletion (`hack secrets delete <name> --yes`), or run it in a terminal.",
                    );
                }
                match prompt::ask(signal, |p| p.confirm(&question, false)) {
                    Ok(true) => (),
                    Ok(false) => return Ok(ExitCode::SUCCESS),
                    Err(err) => return canceled(err, signal),
                }
            }
            Operation::Delete
        }
        _ => return Ok(ExitCode::FAILURE),
    };
    let response = keychain::access(service, name, operation, signal);
    if let Some(status) = interrupted_exit(signal) {
        return Ok(status);
    }
    match response {
        Ok(Reply::Value(bytes)) => {
            let mut stdout = io::stdout().lock();
            stdout.write_all(&bytes)?;
            stdout.write_all(b"\n")?;
            stdout.flush()?;
        }
        Ok(Reply::Stored) => output::text(&format!(
            "Stored secret \"{display}\" under service \"{service_label}\""
        ))?,
        Ok(Reply::Deleted) => output::text(&format!("Deleted secret {label}"))?,
        Ok(Reply::Missing) => {
            let suffix = if cmd.path == "secrets delete" {
                " to delete"
            } else {
                ""
            };
            output::diagnostic(&format!("WARN: No secret found{suffix} for {label}"));
            return Ok(ExitCode::FAILURE);
        }
        Err(err) => return err.report(&cmd.path, false),
    }
    Ok(ExitCode::SUCCESS)
}
pub fn run(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    let retire = cmd.path == "secrets retire-store";
    let options = if retire {
        ["path", "allow-unchecked", "yes", "no-interactive"]
    } else {
        ["@name", "service", "yes", "no-interactive"]
    };
    if !cmd.only(&options) {
        return None;
    }
    let interactive = prompt::available(cmd)?;
    let signals = QuitSignals::listen().ok()?;
    Some(if retire {
        store::retire::run(cmd, interactive, &signals)
    } else {
        execute(cmd, interactive, &signals)
    })
}

/// A read of an existing service never provisions an entry. The caller
/// owns the cancellation signal and must not retry a provider failure.
pub(crate) fn lookup(
    service: &str,
    key: &str,
    signal: &std::sync::Arc<AtomicUsize>,
) -> Result<Option<Zeroizing<String>>, &'static str> {
    match keychain::access(service, key, Operation::Get, signal) {
        Ok(Reply::Missing) => Ok(None),
        Ok(Reply::Value(bytes)) => std::str::from_utf8(&bytes)
            .map(|s| Some(Zeroizing::new(s.to_owned())))
            .map_err(|_| "The selected keychain entry is not valid UTF-8."),
        Err(keychain::Failure::Disabled) => {
            Err("Keychain access is disabled by HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK.")
        }
        _ => Err(
            "The OS keychain could not complete the request. Check the keychain and its desktop session.",
        ),
    }
}
