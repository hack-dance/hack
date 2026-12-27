//! Add a previously granted checkout to the next boot of an existing pool.
//! The provider, under its lease, decides if the live pool is idle. A status
//! sample here never authorizes stopping a busy pool or changing its mounts.
use super::*;
use crate::output::closed as refusal;
use crate::{compose::Compose, inputs, launcher, project::Project};
use hack_runtime_core::{Candidate, provider};
use serde_json::Value;

const DENIED: &str = "Sharing this checkout includes ignored files. Grant sharedSource in its native machine settings or set HACK_NATIVE_SHARED_SOURCE=1 for this command.";

pub(super) fn granted(root: &Path, name: &str, home: &Path) -> Option<bool> {
    selected(root, name, home, false)
}

/// Direct VM startup separately validates the full HTTPS selection.
pub(super) fn direct(root: &Path, name: &str, home: &Path) -> Option<bool> {
    selected(root, name, home, true)
}
fn selected(root: &Path, name: &str, home: &Path, https: bool) -> Option<bool> {
    if !https
        && [
            "HACK_NATIVE_CADDY_BINARY",
            "HACK_NATIVE_CADDY_SHA256",
            "HACK_NATIVE_HTTPS_PORT",
        ]
        .iter()
        .any(|key| env::var_os(key).is_some())
    {
        return None;
    }
    // Other host settings have their own validation and refusal contracts.
    // Resolve them there before any status, stop, or share request.
    if !default_vmm() || boot::PoolBoot::read().ok()?.needs_pool(https) {
        return None;
    }
    let shared = settings(root, name, https)?;
    // Match setup's HTTPS discovery even on a denial. An unreadable store
    // belongs to the settings diagnostic path.
    let pins: Value =
        serde_json::from_str(include_str!("../../../runtime-core/provider-pins.json")).ok()?;
    let caddy = home
        .join(".hack-local/providers")
        .join(format!("caddy-{}", pins["caddy"]["version"].as_str()?));
    if !inputs::absent(&caddy) {
        caddy.symlink_metadata().ok()?;
    }
    Some(shared)
}

/// A pull needs no checkout grant. It must still respect the same host
/// restrictions as a start, including changes during image acquisition.
pub(super) fn pull(root: &Path, name: &str) -> Option<()> {
    settings(root, name, true).map(|_| ())
}

fn settings(root: &Path, name: &str, https: bool) -> Option<bool> {
    if ["HACK_NATIVE_AWS_PROFILE", "HACK_NATIVE_GCLOUD_ADC"]
        .iter()
        .any(|key| env::var_os(key).is_some_and(|s| !s.is_empty()))
    {
        return None;
    }
    let doc = machine::record(root, name)?.unwrap_or_else(|| serde_json::json!({}));
    if doc.as_object()?.keys().any(|k| {
        !(matches!(
            k.as_str(),
            "version" | "projectRoots" | "sharedSource" | "allowHosts" | "preparedBase"
        ) || https && k == "https")
    }) {
        return None;
    }
    let choice = boot::Creation::read(&doc)?;
    choice.approved.is_empty().then_some(choice.shared)
}

fn busy(launcher: &str, reason: &str) -> String {
    format!(
        "The running native pool does not share this project root, and {reason}, so it was not restarted to add it: a running pool's mounts never change. Run `{launcher} down` in each running project, then `{launcher} up -d` here to add this root. Run `{launcher} up -d` in the first project again; the pool now shares both folders. To prepare several folders before starting any, run `{launcher} native prepare-share` in each additional project after the running projects are down. Startup hooks were not run."
    )
}

fn live_pool(launcher: &str, phase: &str, alive: Option<bool>) -> Result<bool, String> {
    if phase == "uninitialized" {
        return Err(format!(
            "This native home has no project pool yet. Start the first project with {launcher} up -d, run {launcher} down there, then prepare the additional folders."
        ));
    }
    let running = phase == "running";
    if running != (alive == Some(true)) {
        return Err(busy(
            launcher,
            "it is still starting or stopping, or its provider has exited",
        ));
    }
    Ok(running)
}

fn prepare(
    root: &Path,
    running: bool,
    add: impl FnOnce() -> Result<Value, String>,
    confirm: impl FnOnce() -> Result<Value, String>,
) -> Result<bool, String> {
    let receipt = add()?;
    if receipt["kind"] != "project_share_added"
        || receipt["project"].as_str() != root.to_str()
        || receipt["restarted"] != false
        || receipt["disks_preserved"] != true
        || (running && !receipt["stopped_idle_pool"].is_boolean())
    {
        return Err(
            "Native project share update returned an invalid receipt; startup hooks were not run."
                .into(),
        );
    }
    let result = confirm()?;
    if result["source_admitted"] != true || !result["pool_initialized"].is_boolean() {
        return Err(
            "Native source admission returned an invalid receipt; startup hooks were not run."
                .into(),
        );
    }
    if result["pool_initialized"] != true {
        return Err(
            "The native pool disappeared before its project share could be confirmed.".into(),
        );
    }
    Ok(receipt["stopped_idle_pool"] == true)
}

fn apply(
    candidate: &Candidate,
    root: &Path,
    running: bool,
    launcher: &str,
) -> Result<bool, String> {
    prepare(
        root,
        running,
        || {
            let updated = if running {
                provider::add_project_share_stopping_idle_pool(candidate, root)
            } else {
                provider::add_project_share(candidate, root, true)
            };
            updated.map_err(|e| match e.code {
            "project_share_pool_in_use" | "project_share_extension_required" => {
                let live = provider::status(candidate).ok().and_then(|s| s.live_runs);
                let reason = match live {
                    None => "it is in use, and its live runs could not be read".to_owned(),
                    Some(runs) if runs.is_empty() => "it is in use (an open interactive session, which `hack exec-sessions --reconcile` clears once finished, or a pending recovery)".to_owned(),
                    Some(runs) => format!("it is in use by {} live project run{}", runs.len(), if runs.len() == 1 { "" } else { "s" }),
                };
                busy(launcher, &reason)
            }
            "provider_busy" => busy(launcher, "a native image build is running"),
            _ => failed(e),
        })
        },
        || {
            // A pending journal can record a different inode at the same path.
            // Build a fresh intent so a replay can never confirm the wrong root.
            let requested = provider::ProjectShareIntent::approve(root, true).map_err(failed)?;
            provider::check_project_share(candidate, &requested).map_err(failed)
        },
    )
}

fn report(root: &Path, stopped: bool, machine: bool) -> io::Result<ExitCode> {
    if machine {
        #[derive(Serialize)]
        struct Prepared<'a> {
            project_root: &'a Path,
            share_prepared: bool,
            stopped_idle_pool: bool,
            schema: &'static str,
        }
        output::result(Prepared {
            project_root: root,
            share_prepared: true,
            stopped_idle_pool: stopped,
            schema: "hack.native.prepare-share.v1",
        })?;
    } else {
        if stopped {
            output::text("Stopped the idle native pool to add this folder.")?;
        }
        output::text("This project's folder is in the native pool's share set.")?;
    }
    Ok(ExitCode::SUCCESS)
}

pub(super) fn run(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&["json", "path", "no-interactive"]) {
        return None;
    }
    let json = cmd.flag("json");
    if let Err(message) = settings::activated_cli_home() {
        return Some(output::failure(json, "E_CONFIG_INVALID", message));
    }
    let project = Project::select(cmd).ok()?;
    let start = Path::new(cmd.value("path").unwrap_or("."));
    if crate::inputs::Authored::select(&project, start).is_some() {
        return Some(crate::inputs::legacy_only(json));
    }
    let inputs = Compose::read(&project, start)?;
    if let Some(message) = platform_refusal() {
        return Some(output::failure(json, "E_UNSUPPORTED_PLATFORM", &message));
    }
    if let Err(message) = runtime_settings().and_then(|_| boot::PoolBoot::read().map(|_| ())) {
        return Some(output::failure(json, "E_CONFIG_INVALID", message));
    }
    let home = selected_home()?;
    let root = &project.root;
    root.to_str()?;
    if !granted(root, &inputs.name, &home)? {
        return Some(output::failure(json, "E_PERMISSION", DENIED));
    }
    if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        return None;
    }
    let launcher = launcher::display_name(exe)?;
    let path = bundled(exe)?;
    let binary = RuntimeFile::open(&path)?;
    let mut candidate = Candidate::discover_installed(&home).ok()?;
    candidate.executable = path;
    let status = match provider::status(&candidate) {
        Ok(status) => status,
        Err(error) => return Some(refusal(json, &failed(error))),
    };
    let running = match live_pool(&launcher, &status.phase, status.process_alive) {
        Ok(running) => running,
        Err(message) => return Some(refusal(json, &message)),
    };
    // Once status has run the request has a single owner. Revalidate before
    // mutation, and never dispatch through another executable on any outcome.
    if Compose::read(&project, start).as_ref() != Some(&inputs)
        || granted(root, &inputs.name, &home) != Some(true)
        || !project.unchanged()
        || binary.check(&candidate.executable).is_none()
    {
        return Some(refusal(
            json,
            "The project or its share grant changed. No share was added.",
        ));
    }
    Some(match apply(&candidate, root, running, &launcher) {
        Ok(stopped) => report(root, stopped, json),
        Err(message) => refusal(json, &message),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_live_provider_may_be_asked_to_stop_if_idle() {
        for (phase, alive) in [
            ("running", None),
            ("running", Some(false)),
            ("starting", Some(true)),
            ("stopping", Some(true)),
        ] {
            let error = live_pool("hack-next", phase, alive).unwrap_err();
            assert!(error.contains("mounts never change") && error.contains("hack-next down"));
        }
        assert!(
            live_pool("hack", "uninitialized", None)
                .unwrap_err()
                .contains("no project pool")
        );
        assert!(live_pool("hack", "running", Some(true)).unwrap());
        assert!(!live_pool("hack", "stopped", Some(false)).unwrap());
    }

    #[test]
    fn a_share_update_requires_an_exact_receipt_then_fresh_admission() {
        let target = Path::new("/a/project");
        let receipt = json!({"kind":"project_share_added","project":target,"restarted":false,
            "disks_preserved":true,"stopped_idle_pool":true});
        let admitted = || Ok(json!({"source_admitted":true,"pool_initialized":true}));
        assert_eq!(
            prepare(target, true, || Ok(receipt.clone()), admitted),
            Ok(true)
        );
        let mut stopped = receipt.clone();
        stopped.as_object_mut().unwrap().remove("stopped_idle_pool");
        assert_eq!(
            prepare(target, false, || Ok(stopped.clone()), admitted),
            Ok(false)
        );
        for (field, bad) in [
            ("project", json!("/a/other")),
            ("kind", json!("project_share_removed")),
            ("restarted", json!(true)),
            ("disks_preserved", json!(false)),
            ("stopped_idle_pool", Value::Null),
        ] {
            let mut changed = receipt.clone();
            changed[field] = bad;
            let error =
                prepare(target, true, || Ok(changed), || panic!("invalid receipt")).unwrap_err();
            assert!(error.contains("invalid receipt") && !error.contains("/a/"));
        }
        assert!(
            prepare(
                target,
                true,
                || Ok(receipt.clone()),
                || Ok(json!({"source_admitted":true,"pool_initialized":false}))
            )
            .unwrap_err()
            .contains("disappeared")
        );
        assert!(
            prepare(
                target,
                true,
                || Ok(receipt.clone()),
                || Ok(json!({"source_admitted":false,"pool_initialized":true}))
            )
            .is_err()
        );
        let error =
            prepare(target, true, || Ok(receipt), || Err("changed inode".into())).unwrap_err();
        assert_eq!(error, "changed inode");
    }

    #[test]
    fn runtime_refusals_omit_non_literal_diagnostics() {
        let text = String::from("private-input-sentinel");
        let refusal = failed(CandidateError::new("project_share", text));
        assert!(refusal.contains("project_share") && !refusal.contains("sentinel"));
    }
}
