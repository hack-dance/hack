use super::*;
use crate::prompt::{self, Error, Prompt};

pub(super) struct Choice {
    pub scope: String,
    pub key: String,
    pub secret: bool,
}

pub(super) fn choose(
    prompt: &Prompt<'_>,
    selection: &Selection,
    start_secret: bool,
) -> Result<Choice, Error> {
    let secret = prompt.choose(
        "Value kind:",
        &["Plaintext", "Secret"],
        usize::from(start_secret),
    )? == 1;
    let mut scopes = selection
        .services
        .iter()
        .map(String::as_str)
        .filter(|s| *s != "global" && layers::scope_name(s))
        .collect::<Vec<_>>();
    scopes.sort_by(|a, b| output::locale_cmp(a, b));
    scopes.insert(0, "global");
    scopes.push("custom scope");
    let index = prompt.choose("Target scope:", &scopes, 0)?;
    let scope = if index + 1 == scopes.len() {
        let value = prompt.text("Custom scope name:", false, |s| {
            (!layers::scope_name(settings::trim(s))).then_some("Invalid env scope")
        })?;
        std::io::Write::write_all(&mut io::stdout(), b"\r\n")?;
        settings::trim(&value).to_owned()
    } else {
        scopes[index].to_owned()
    };
    let key = prompt.text("Env key:", false, |s| {
        (!layers::variable(settings::trim(s))).then_some("Invalid env key")
    })?;
    Ok(Choice {
        scope,
        key: settings::trim(&key).to_owned(),
        secret,
    })
}

pub(super) fn value(
    signal: &AtomicUsize,
    key: &str,
    secret: bool,
    guided: bool,
) -> Result<String, Error> {
    let label = match (guided, secret) {
        (true, true) => "Secret value:".to_owned(),
        (true, false) => "Value:".to_owned(),
        (false, true) => format!("Value for secret \"{key}\":"),
        (false, false) => format!("Value for \"{key}\":"),
    };
    prompt::ask(signal, |p| {
        p.text(&label, secret, |s| {
            (s.is_empty() || guided && settings::trim(s).is_empty()).then_some("Required")
        })
    })
}

pub(super) fn failed(cmd: &Invocation, error: Error, guided: bool) -> io::Result<ExitCode> {
    match error {
        Error::Canceled if guided => output::usage(false, &cmd.path, "Canceled."),
        Error::Canceled => output::closed(false, "Canceled"),
        Error::TooLong => output::closed(
            false,
            "The input exceeds the 65536-byte limit. Nothing was stored.",
        ),
        Error::Terminal => output::closed(
            false,
            "Could not read and restore the terminal. Nothing was stored.",
        ),
    }
}
