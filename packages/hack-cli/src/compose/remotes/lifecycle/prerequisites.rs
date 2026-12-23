//! Only prerequisites attached to selected targets are active. Run
//! literal argv outside the writer lock, with the caller's environment.
//! Never pipe check output to the terminal, activity log or error document.
use super::{CHANGED, Error, Invocation, Selection, Targets};
use crate::{
    host::Program,
    launcher,
    output::stream,
    process::{
        self, Inherited,
        check::{self, Failure},
    },
    prompt,
};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    io::{self, IsTerminal},
    os::unix::process::ExitStatusExt,
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
    time::Duration,
};

const MISSING: &str = "E_PREREQUISITE_TOOL_MISSING";
const FAILED: &str = "E_PREREQUISITE_CHECK_FAILED";
const TIMEOUT: &str = "E_PREREQUISITE_CHECK_TIMEOUT";

fn words(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}
fn preset<'a>(item: &'a Value, field: &str) -> Result<Vec<&'a str>, Error> {
    let login = field == "login";
    Ok(match item["kind"].as_str() {
        Some("aws-sso") => {
            let profile = item["profile"].as_str().ok_or(CHANGED)?;
            if login {
                vec!["aws", "sso", "login", "--profile", profile]
            } else {
                vec!["aws", "sts", "get-caller-identity", "--profile", profile]
            }
        }
        Some("gcloud-adc") => vec![
            "gcloud",
            "auth",
            "application-default",
            if login { "login" } else { "print-access-token" },
        ],
        None => words(&item[field]),
        _ => return Err(CHANGED),
    })
}
fn signame(s: i32) -> String {
    signal_hook::low_level::signal_name(s)
        .map(str::to_owned)
        .unwrap_or_else(|| s.to_string())
}
fn refuse(code: &'static str, message: String) -> Error {
    Error::Prerequisite {
        code,
        message,
        detail: None,
    }
}
fn inside(root: &Path, path: &Path) -> bool {
    path.starts_with(root)
        || path
            .canonicalize()
            .ok()
            .zip(root.canonicalize().ok())
            .is_some_and(|(exe, project)| exe.starts_with(project))
}

struct Request<'a> {
    cmd: &'a Invocation,
    sel: &'a Selection,
    targets: &'a Targets,
    signal: &'a AtomicUsize,
    notified: bool,
}
impl Request<'_> {
    fn report(&self, text: &str) -> Result<(), Error> {
        stream::line(io::stderr(), text, self.signal).map_err(|_| CHANGED)?;
        process::interrupted_exit(self.signal)
            .is_none()
            .then_some(())
            .ok_or(CHANGED)
    }
    fn verify(&self) -> Result<(), Error> {
        self.sel
            .recheck_inputs(self.cmd, self.signal)
            .ok_or(CHANGED)?;
        self.sel
            .launch
            .recheck(&self.sel.project.dir)
            .ok_or(CHANGED)?;
        self.targets.valid(self.sel).ok_or(CHANGED)
    }
    fn command(&mut self, argv: &[&str], path: PathBuf) -> Result<std::process::Command, Error> {
        let bin = argv.first().ok_or(CHANGED)?;
        let root = &self.sel.project.root;
        if !self.notified && inside(root, &path) {
            self.report(&format!(
                "Prerequisite executable {bin}: {} · PATH · in project",
                path.display()
            ))?;
            self.notified = true;
        }
        let mut cmd = process::tool(path.to_str().ok_or(CHANGED)?);
        cmd.args(&argv[1..]).current_dir(root);
        self.verify()?;
        Ok(cmd)
    }
    fn tools(&self, item: &Value, consumer: &str) -> Result<(), Error> {
        for tool in words(&item["tools"]) {
            let value = &self.sel.compose.settings["tools"][tool];
            let platform = &value["os"][if cfg!(target_os = "macos") {
                "darwin"
            } else {
                "linux"
            }];
            for bin in words(platform.get("bins").unwrap_or(&value["bins"])) {
                if Program::on_path(bin).is_none() {
                    let hint = platform
                        .get("install")
                        .unwrap_or(&value["install"])
                        .as_str()
                        .map(|s| format!(" run:\n  {s}"))
                        .unwrap_or_default();
                    return Err(refuse(
                        MISSING,
                        format!("! {bin}  not found ({tool})\n  {consumer} needs it.{hint}"),
                    ));
                }
            }
        }
        Ok(())
    }
    fn allow(&mut self, name: &str, item: &Value, consumer: &str) -> Result<(), Error> {
        let argv = preset(item, "check")?;
        let login = preset(item, "login")?;
        let bin = *argv.first().ok_or(CHANGED)?;
        let display = login
            .iter()
            .map(|w| launcher::quote(w))
            .collect::<Vec<_>>()
            .join(" ");
        let label = match item["kind"].as_str() {
            Some("aws-sso") => format!(" (aws-sso, {})", item["profile"].as_str().ok_or(CHANGED)?),
            Some("gcloud-adc") => " (gcloud-adc)".into(),
            _ => String::new(),
        };
        let mut attempted = false;
        loop {
            self.tools(item, consumer)?;
            let path = Program::on_path(bin).ok_or_else(|| {
                refuse(
                    MISSING,
                    format!("! {bin}  not found ({bin})\n  {consumer} needs it."),
                )
            })?;
            let mut cmd = self.command(&argv, path)?;
            cmd.env("AWS_CLI_AUTO_PROMPT", "off");
            let message = |reason: &str| {
                format!("! {name}  {reason}{label}\n  {consumer} needs it. run:\n  {display}")
            };
            let status = match check::quiet(&cmd, self.signal, Duration::from_secs(10)) {
                Ok(ok) if ok.success() => return Ok(()),
                Ok(status) => status,
                Err(Failure::Interrupted(sig, stopped)) => {
                    let note = if stopped {
                        ""
                    } else {
                        "\n  Could not confirm that the check process group stopped."
                    };
                    return Err(refuse(
                        "E_CANCELLED",
                        format!(
                            "! {name}  sign-in check cancelled by {}{note}",
                            signame(sig)
                        ),
                    ));
                }
                Err(Failure::Timeout) => {
                    return Err(refuse(TIMEOUT, message("sign-in check timed out")));
                }
                Err(Failure::Pending) => {
                    return Err(refuse(
                        FAILED,
                        format!(
                            "! {name}  could not confirm that the check process group stopped\n  {consumer} needs it. Retry the command."
                        ),
                    ));
                }
                Err(Failure::Spawn) => {
                    return Err(refuse(FAILED, message("could not start sign-in check")));
                }
            };
            let mut detail = json!({"exitCode":status.code().unwrap_or_else(||128+status.signal().unwrap_or(0))});
            let reason = if let Some(signal) = status.signal() {
                let label = signame(signal);
                detail["signal"] = json!(label);
                format!("sign-in check ended by {label}")
            } else {
                "sign-in expired".to_owned()
            };
            let message = message(&reason);
            if attempted
                || status.signal().is_some()
                || self.cmd.flag("json")
                || !io::stderr().is_terminal()
                || prompt::available(self.cmd) != Some(true)
            {
                return Err(Error::Prerequisite {
                    code: FAILED,
                    message,
                    detail: Some(detail),
                });
            }
            self.report(&message)?;
            if !matches!(
                prompt::ask(self.signal, |p| p.confirm("  run it now?", false)),
                Ok(true)
            ) {
                return Err(refuse(FAILED, String::new()));
            }
            let failed = |reason: String| {
                refuse(
                    FAILED,
                    format!("! {name}  {reason} ({FAILED}). Retry: {display}"),
                )
            };
            let bin = *login.first().ok_or(CHANGED)?;
            let executable = Program::on_path(bin)
                .ok_or_else(|| failed(format!("login executable {bin} not found")))?;
            let command = self.command(&login, executable)?;
            let listener = Inherited::listen().map_err(|_| CHANGED)?;
            let mut cmd = Program::prepare(&command).ok_or(CHANGED)?.into_command();
            if process::interrupted_exit(self.signal).is_some() {
                return Err(CHANGED);
            }
            let child = cmd
                .spawn()
                .map_err(|_| failed("could not start login".into()))?;
            let code = listener.wait(child).map_err(|_| CHANGED)?;
            if code != 0 {
                return Err(failed(format!("login failed (exit {code})")));
            }
            attempted = true;
            self.verify()?;
        }
    }
}

impl Targets {
    pub fn checks(&self) -> bool {
        self.choices
            .iter()
            .any(|c| c.spec["requires"].as_array().is_some_and(|a| !a.is_empty()))
    }
    pub fn enforce(
        &self,
        cmd: &Invocation,
        sel: &Selection,
        signal: &AtomicUsize,
    ) -> Result<(), Error> {
        let mut request = Request {
            cmd,
            sel,
            signal,
            targets: self,
            notified: false,
        };
        let mut passed = HashSet::new();
        for c in &self.choices {
            for name in words(&c.spec["requires"]) {
                if passed.insert(name) {
                    let item = sel.compose.settings["requires"].get(name).ok_or(CHANGED)?;
                    request.allow(name, item, &format!("{} ({})", c.remote, c.target))?;
                }
            }
        }
        Ok(())
    }
}
