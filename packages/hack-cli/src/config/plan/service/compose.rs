//! Reproduce the private revision used by the authored Compose generation
//! store. The compiler supplies the resolved public inputs. Environment
//! values are checked separately and never go into this digest.
use super::*;
use hack_config_compiler::local::LocalResolution;
use hack_runtime_core::Hex;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::Path;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Selection<'a> {
    project_root: &'a Path,
    profiles: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    explicit_overlay: &'a Option<Option<String>>,
    routing: Routing<'a>,
    result: Resolution<'a>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Routing<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    global_domain: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    branch: Option<&'a str>,
}
#[derive(Serialize)]
struct Resolution<'a> {
    semantic: &'a str,
    local: &'a LocalResolution,
    #[serde(skip_serializing_if = "Option::is_none")]
    routing: Option<&'a hack_config_compiler::routing::RoutingResolution>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hosts: Option<&'a hack_config_compiler::endpoint::HostBindingResolution>,
}
pub(super) fn revision(selected: &resolve::Selection, profiles: &[String]) -> Option<String> {
    let req = selected.request.as_ref()?;
    let ResolveResult::Success {
        semantic_hash,
        local_resolution,
        routing_resolution,
        host_binding_resolution,
        ..
    } = &selected.result
    else {
        return None;
    };
    let mut digest = Sha256::new();
    for (label, body) in [
        ("project", Some(&req.project)),
        ("primary-local", req.primary_local.as_ref()),
        ("checkout-local", req.checkout_local.as_ref()),
    ] {
        digest.update(label);
        if let Some(bytes) = body {
            digest.update(format!("{}:", bytes.len()));
            digest.update(bytes.as_bytes());
        } else {
            digest.update("absent");
        }
    }
    digest.update(
        serde_json::to_vec(&Selection {
            project_root: &selected.root,
            profiles,
            explicit_overlay: &req.explicit_overlay,
            routing: Routing {
                global_domain: req.global_domain.as_deref(),
                branch: req.branch.as_deref(),
            },
            result: Resolution {
                semantic: semantic_hash,
                local: local_resolution,
                routing: routing_resolution.as_deref(),
                hosts: host_binding_resolution.as_deref(),
            },
        })
        .ok()?,
    );
    Some(format!("{:x}", Hex(digest.finalize())))
}
pub(super) type Runtime<'a> = &'a dyn Fn(
    &hack_config_compiler::model::Plan,
    Option<&hack_config_compiler::routing::RoutingResolution>,
    &mut hack_config_compiler::environment::EnvMetadata,
) -> Option<()>;
impl GraphPlan {
    pub(crate) fn for_compose(
        project: &Project,
        profiles: &[String],
        overlay: Option<Option<String>>,
        signal: &AtomicUsize,
        runtime: Runtime<'_>,
    ) -> Option<Result<Self, GraphError>> {
        Self::compile(project, None, profiles, overlay, signal, Some(runtime))
    }
    pub(crate) fn environment(&self) -> &hack_config_compiler::environment::EnvironmentPlan {
        &self.environment
    }
}

/// This check covers the authored document, including unselected builds.
/// It precedes reading private metadata. The compiler has already validated
/// the document, but grants can have a narrower execution policy.
pub(super) fn file_subset(input: &Value) -> bool {
    ["services", "jobs"]
        .into_iter()
        .filter_map(|key| input[key].as_object())
        .flat_map(|workloads| workloads.values())
        .all(|work| {
            work.get("build").is_none()
                && work["mounts"].as_array().is_none_or(|mounts| {
                    mounts.iter().all(|mount| {
                        if mount.get("config").is_none() && mount.get("secret").is_none() {
                            return true;
                        }
                        mount["access"] == "read-only"
                            && mount.get("mode").is_none_or(|value| {
                                matches!(value.as_str(), Some("0400" | "0444" | "0600"))
                            })
                            && ["uid", "gid"].iter().all(|key| {
                                mount.get(*key).is_none_or(|value| {
                                    value.as_u64().is_some_and(|n| n < u64::from(u32::MAX))
                                })
                            })
                    })
                })
        })
}
