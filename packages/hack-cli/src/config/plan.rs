//! Build the public, value-free binding report with the linked compiler.
//! Reuse the exact local and routing inputs selected by validation. Never
//! infer that a project has no managed values from an unreadable document.
mod metadata;
mod missing;
pub(super) mod service;
use super::*;
use hack_config_compiler::{
    environment::{self, EnvPlanRequest, PlanResult},
    local::ResolveDiagnostic,
};
use std::sync::atomic::AtomicUsize;

const INVALID_METADATA: &str =
    "Native environment metadata is invalid or exceeds its budget; values omitted.";

fn compile_plan(
    selected: resolve::Selection,
    profiles: &[String],
    signal: &AtomicUsize,
) -> Option<Result<PlanResult, &'static str>> {
    if let ResolveResult::Failure { diagnostics, .. } = selected.result {
        return Some(Ok(PlanResult::Failure {
            transport_version: 1,
            ok: false,
            diagnostics,
        }));
    }
    let (env_metadata, layers) = metadata::acquire(&selected, signal)?;
    if !layers.admits_metadata(&env_metadata) {
        return Some(Err(INVALID_METADATA));
    }
    plan_with_metadata(selected, profiles, env_metadata).map(Ok)
}

fn plan_with_metadata(
    selected: resolve::Selection,
    profiles: &[String],
    env_metadata: environment::EnvMetadata,
) -> Option<PlanResult> {
    let r = selected.request?;
    let request = EnvPlanRequest {
        request_version: 1,
        project: r.project,
        primary_local: r.primary_local,
        checkout_local: r.checkout_local,
        explicit_overlay: r.explicit_overlay,
        global_domain: r.global_domain,
        explicit_domain: r.explicit_domain,
        branch: r.branch,
        env_metadata,
    };
    let bytes = serde_json::to_vec(&request).ok()?;
    if bytes.len() > hack_config_compiler::local::MAX_REQUEST_BYTES {
        return None;
    }
    let result = environment::plan(&bytes, profiles);
    // Recomputing with metadata must not change the selected project, overlay
    // or routes. Never emit an inconsistent report.
    if let (
        ResolveResult::Success {
            semantic_hash,
            local_resolution,
            routing_resolution,
            host_binding_resolution,
            ..
        },
        PlanResult::Success {
            semantic_hash: hash,
            local_resolution: local,
            routing_resolution: routing,
            host_binding_resolution: bindings,
            ..
        },
    ) = (&selected.result, &result)
        && (hash != semantic_hash
            || local.resolution_hash != local_resolution.resolution_hash
            || serde_json::to_vec(&(routing, bindings)).ok()?
                != serde_json::to_vec(&(routing_resolution, host_binding_resolution)).ok()?)
    {
        return None;
    }
    Some(result)
}

pub(super) fn run(
    selected: resolve::Selection,
    machine: bool,
    exe: &Path,
    profiles: &[String],
    signal: &AtomicUsize,
) -> Option<io::Result<ExitCode>> {
    let result = compile_plan(selected, profiles, signal);
    if let Some(exit) = bundle::interrupted(signal) {
        return Some(Ok(exit));
    }
    let result = result?;
    if let Some(failure) = bundle::check(exe, machine, signal) {
        return Some(failure);
    }
    Some(match result {
        Ok(result) => render(&result, machine),
        Err(why) => error(machine, "E_CONFIG_METADATA", why, &[]),
    })
}

fn issue(d: &ResolveDiagnostic) -> io::Result<()> {
    diagnostic(&d.diagnostic, &format!("{} ", symbol(d.document)?))
}

fn completeness(complete: bool) -> &'static str {
    if complete { "complete" } else { "incomplete" }
}

fn render(result: &PlanResult, machine: bool) -> io::Result<ExitCode> {
    let (plan, hash, local, routing, env, files) = match result {
        PlanResult::Failure { diagnostics, .. } => {
            if machine {
                output::json(result)?;
            } else {
                diagnostics.iter().try_for_each(issue)?;
            }
            return Ok(ExitCode::FAILURE);
        }
        PlanResult::Success {
            plan,
            semantic_hash,
            local_resolution,
            routing_resolution,
            environment_plan,
            file_plan,
            ..
        } => (
            plan,
            semantic_hash,
            local_resolution,
            routing_resolution,
            environment_plan,
            file_plan,
        ),
    };
    let missing = missing::describe(plan, &env.diagnostics)?;
    if machine {
        #[derive(Serialize)]
        struct Report<'a> {
            #[serde(flatten)]
            result: &'a PlanResult,
            missing_env_references: Vec<missing::Reference<'a>>,
        }
        output::json(Report {
            result,
            missing_env_references: missing,
        })?;
    } else {
        if let Some(files) = files {
            output::text(&format!(
                "Native file bindings are {}. File material is not read by this report.",
                completeness(files.complete)
            ))?;
        }
        output::text(&format!(
            "Native environment bindings are {}. Semantic hash: {hash}",
            completeness(env.complete)
        ))?;
        output::text(&format!(
            "Selected env: {} ({}). This report does not establish runtime admission.",
            env.overlay.as_deref().unwrap_or("base"),
            symbol(&local.origin)?
        ))?;
        routing_preview(plan, routing.as_deref())?;
        env.warnings
            .iter()
            .chain(&env.diagnostics)
            .chain(files.iter().flat_map(|f| f.diagnostics.iter()))
            .try_for_each(issue)?;
        for item in missing {
            output::text(&item.line())?;
        }
    }
    Ok(if result.complete() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}
