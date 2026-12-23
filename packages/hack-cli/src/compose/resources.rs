//! Docker cleanup is a two-step operation. Confirmation binds the original
//! daemon, resource and checkout evidence. Rebuild the plan while holding
//! the same Compose name lock as startup, then issue exactly one non-force rm.
use super::{client::Client, lifecycle::locks, resource};
use crate::{
    cli::Invocation,
    output,
    process::{QuitSignals, interrupted_exit},
    prompt,
};
pub(super) use engine::Engine;
use proof::{Detachment, Proof};
use references::{Problem, References};
use serde_json::json;
use std::{io, process::ExitCode, sync::atomic::AtomicUsize};

mod engine;
mod list;
pub use list::list as list_resources;
mod proof;
mod references;

fn refused(code: &'static str, reason: &str) -> Problem {
    Problem(code, reason.into())
}
fn stale() -> Problem {
    refused(
        "confirmation_stale",
        "The confirmed resource changed. Preview removal again.",
    )
}
fn changed() -> Problem {
    refused(
        "resource_changed",
        "Resource identity changed before removal.",
    )
}
fn stopped(state: &str) -> bool {
    matches!(state, "exited" | "dead")
}

struct Plan {
    proof: Proof,
    detachment: Detachment,
    daemon: String,
    token: String,
}

impl Plan {
    fn read(engine: &Engine<'_>, kind: &str, id: &str) -> Result<Self, Problem> {
        let daemon = engine.daemon().ok_or_else(|| {
            refused(
                "engine_unknown",
                "The Docker engine identity could not be verified.",
            )
        })?;
        let row = engine.inspect(kind, id);
        let proof = row
            .as_ref()
            .and_then(|row| Proof::load(&daemon, kind, id, row))
            .ok_or_else(|| {
                refused(
                    "receipt_mismatch",
                    "The current resource does not match a Hack launch receipt on this engine.",
                )
            })?;
        if kind == "container"
            && !row
                .as_ref()
                .and_then(|v| v["state"].as_str())
                .is_some_and(stopped)
        {
            return Err(refused(
                "container_active",
                "The container is running or its stopped state could not be verified.",
            ));
        }
        let detachment = proof.detachment(&References::read(engine.signal));
        let eligible = if kind == "volume" {
            let raw = engine.read(&[
                "ps",
                "-aq",
                "--no-trunc",
                "--filter",
                &format!("volume={id}"),
            ]);
            let refs = raw
                .as_deref()
                .and_then(|s| engine::names(s, resource::container_id))
                .ok_or_else(|| {
                    refused(
                        "volume_references_unknown",
                        "Volume references could not be verified.",
                    )
                })?;
            if !refs.is_empty() {
                return Err(refused(
                    "volume_referenced",
                    "A container still references this volume.",
                ));
            }
            detachment.detached
        } else {
            let label = format!(
                "label={}={}",
                resource::PROJECT,
                proof.receipt.compose_project
            );
            let states = engine.read(&["ps", "-a", "--filter", &label, "--format", "{{.State}}"]);
            if !states.is_some_and(|s| s.split('\n').all(stopped)) {
                return Err(refused(
                    "project_not_down",
                    "The Compose project has an active container or its stopped state is unverified.",
                ));
            }
            matches!(
                detachment.code,
                "detached" | "registry_reference" | "checkout_present"
            )
        };
        if !eligible {
            return Err(Problem(detachment.code, detachment.reason));
        }
        if engine.daemon().as_ref() != Some(&daemon) {
            return Err(refused(
                "engine_changed",
                "The Docker engine identity changed.",
            ));
        }
        let token = resource::digest(&(&daemon, kind, id, &proof.receipt, &detachment))
            .ok_or_else(changed)?;
        proof.current().ok_or_else(changed)?;
        Ok(Self {
            proof,
            detachment,
            daemon,
            token,
        })
    }
    fn describe(&self, engine: &Engine<'_>, kind: &str, id: &str) -> String {
        let size = (kind == "volume")
            .then(|| engine.volume_size(id))
            .flatten()
            .map_or_else(|| "unknown".into(), |n| format!("{n} bytes"));
        let paths = self
            .detachment
            .paths
            .iter()
            .map(|s| json!(s).to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let reason = if self.detachment.detached {
            format!(
                "{} Hack has not seen this project at any other path.",
                self.detachment.reason
            )
        } else {
            "Every observed container in this Compose project is stopped.".into()
        };
        format!(
            "Delete {kind} {id} permanently? This cannot be undone.\nSize: {size}.\nCheckouts: {paths}.\n{reason}"
        )
    }
    fn apply(&self, engine: &Engine<'_>, kind: &str, id: &str, token: &str) -> Result<(), Problem> {
        let project = &self.proof.receipt.compose_project;
        locks::with_project(project,engine.signal,|valid|{
            let after=Self::read(engine,kind,id)?;
            if after.token!=token || self.token!=token || &after.proof.receipt.compose_project!=project {return Err(stale());}
            let row=engine.inspect(kind,id).ok_or_else(changed)?;
            if resource::fingerprint(kind,&row).as_ref()!=Some(&after.proof.receipt.fingerprint)
                ||(kind=="container"&&!row["state"].as_str().is_some_and(stopped)){return Err(changed());}
            if after.proof.detachment(&References::read(engine.signal))!=after.detachment{return Err(stale());}
            if engine.daemon().as_ref()!=Some(&after.daemon){return Err(refused("engine_changed","The Docker engine identity changed."));}
            after.proof.current().ok_or_else(changed)?;
            if !valid(){return Err(stale());}
            engine.read(&[kind,"rm",id]).ok_or_else(||refused("engine_refused","Docker refused removal. The resource may have become active, referenced, or unavailable."))?;
            after.proof.retire();
            Ok(())
        }).ok_or_else(||refused("lock_unavailable","Could not lock the Compose project for removal."))?
    }
}

pub fn remove(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    let name = cmd.value("@id")?;
    let signals = QuitSignals::listen().ok()?;
    Some(execute(cmd, name, &signals.status))
}
fn execute(cmd: &Invocation, name: &str, signal: &AtomicUsize) -> io::Result<ExitCode> {
    let machine = cmd.flag("json");
    let dry = cmd.flag("dry-run");
    let token = cmd.value("confirm");
    let error = |Problem(code, reason): Problem| {
        if let Some(exit) = interrupted_exit(signal) {
            return Ok(exit);
        }
        output::with_detail(machine, "E_PLAN_REFUSED", &reason, json!({"reason":code}))
    };
    if dry && token.is_some() {
        return output::failure(
            machine,
            "E_USAGE",
            "Use --dry-run to review, then --confirm to remove.",
        );
    }
    let Some((kind, id)) = name
        .split_once(':')
        .filter(|(k, v)| matches!(*k, "container" | "volume") && !v.is_empty() && !v.contains(':'))
    else {
        return output::failure(
            machine,
            "E_USAGE",
            "Choose a container:<id> or volume:<name> from resources list.",
        );
    };
    let Some(engine) = Engine::new(signal).and_then(|mut engine| {
        engine.pin()?;
        Some(engine)
    }) else {
        return error(refused(
            "engine_context_unknown",
            "The Docker context could not be pinned.",
        ));
    };
    let plan = match Plan::read(&engine, kind, id) {
        Ok(p) => p,
        Err(e) => return error(e),
    };
    let message = plan.describe(&engine, kind, id);
    if let Some(exit) = interrupted_exit(signal) {
        return Ok(exit);
    }
    if !dry {
        if token.is_none() {
            if machine || !prompt::available(cmd).unwrap_or(false) {
                return output::with_detail(
                    machine,
                    "E_INTERACTIVE_REQUIRED",
                    "Review resources remove --dry-run, then pass its token with --confirm.",
                    json!({"reason":"confirmation_required"}),
                );
            }
            if !matches!(
                prompt::ask(signal, |p| p.confirm(&message, false)),
                Ok(true)
            ) {
                return Ok(interrupted_exit(signal).unwrap_or(ExitCode::FAILURE));
            }
        }
        if let Err(e) = plan.apply(&engine, kind, id, token.unwrap_or(&plan.token)) {
            return error(e);
        }
    }
    if machine {
        output::result(
            json!({"schema":"hack.resource-remove.v1","id":name,"message":message,"token":plan.token,"removed":!dry}),
        )?;
    } else if dry {
        output::text(&format!("{message}\nConfirmation token: {}", plan.token))?;
    } else {
        output::text(&format!("Removed {name}."))?;
    }
    Ok(ExitCode::SUCCESS)
}
