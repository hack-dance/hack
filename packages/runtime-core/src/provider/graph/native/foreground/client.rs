//! In-process finite command client. Never expose the wire reply or derive
//! authority from untrusted child output. An error after sending is final.
use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};

#[derive(Clone, Copy)]
pub enum Kind {
    Exec,
    OneOff,
}

/// The caller retains the saved project and its input handles for the entire
/// operation. Recheck them during lease contention and just before sending.
pub struct Command<'a> {
    pub saved: &'a Receipt,
    pub kind: Kind,
    pub service: &'a str,
    pub argv: &'a [String],
    pub workdir: Option<&'a str>,
    /// The saved review, run and service must agree with the private frame.
    pub environment: Option<&'a crate::provider::managed_environment::ServiceInput>,
    pub fresh: &'a dyn Fn() -> bool,
}

/// Only emitted on confirmed completion, including reaping a one-off.
pub struct Output {
    pub exit_code: u8,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub truncated: bool,
    pub stdout_dropped: u64,
    pub stderr_dropped: u64,
}

pub fn execute(candidate: &Candidate, command: Command<'_>) -> Result<Output, CandidateError> {
    use crate::provider::lifecycle::{
        COMMAND_REQUEST_LEASE_WAIT, await_free_command_lease_checked,
    };
    let Command {
        saved,
        kind,
        service,
        argv,
        workdir,
        environment,
        fresh,
    } = command;
    let run = saved
        .ready_run(saved.review.scope().namespace)
        .map_err(command_not_sent)?;
    if !saved
        .resources
        .contains_key(&format!("container:{service}"))
        || !fresh()
    {
        return Err(command_not_sent(refused()));
    }
    let (action, exec, one_off) = match kind {
        Kind::Exec => {
            let selected = runtime::ExecSelection {
                service: service.to_owned(),
                argv: argv.to_vec(),
                workdir: workdir.map(str::to_owned),
            };
            if !selected.valid() {
                return Err(command_not_sent(refused()));
            }
            (Action::Exec, Some(selected), None)
        }
        Kind::OneOff => {
            let selected = runtime::RunSelection {
                service: service.to_owned(),
                argv: argv.to_vec(),
                workdir: workdir.map(str::to_owned),
            };
            if !selected.valid() {
                return Err(command_not_sent(refused()));
            }
            (Action::Run, None, Some(selected))
        }
    };
    let review = saved.review.review_id();
    let managed = environment
        .map(|input| input.open(review, run, service))
        .transpose()
        .map_err(command_not_sent)?;
    await_free_command_lease_checked(
        candidate,
        Instant::now() + COMMAND_REQUEST_LEASE_WAIT,
        &|| {
            if fresh() {
                Ok(())
            } else {
                Err(command_not_sent(refused()))
            }
        },
    )?;
    let environment = forwarded(
        candidate,
        run,
        managed.as_ref().map(|input| (review, input)),
    )?;
    let reply = exchange(
        candidate,
        Target {
            run,
            guard: Some((saved, fresh)),
        },
        action,
        None,
        exec,
        one_off,
        environment,
    )?;
    // exchange has already checked the exact selection, canonical encoding,
    // bounded stream sizes and (for run) the independent container identity.
    let (receipt, code, stdout, stderr, truncated, stdout_dropped, stderr_dropped) =
        match reply.result {
            Outcome::Exec { exec } => (
                exec.receipt,
                exec.exit_code,
                exec.stdout_base64,
                exec.stderr_base64,
                exec.truncated,
                exec.stdout_dropped,
                exec.stderr_dropped,
            ),
            Outcome::OneOff { one_off } => (
                one_off.receipt,
                one_off.exit_code,
                one_off.stdout_base64,
                one_off.stderr_base64,
                one_off.truncated,
                one_off.stdout_dropped,
                one_off.stderr_dropped,
            ),
            _ => return Err(refused()),
        };
    receipt.verify_observation(saved)?;
    Ok(Output {
        exit_code: code.try_into().map_err(|_| refused())?,
        stdout: STANDARD.decode(stdout).map_err(|_| refused())?,
        stderr: STANDARD.decode(stderr).map_err(|_| refused())?,
        truncated,
        stdout_dropped,
        stderr_dropped,
    })
}
