//! The bridge fence of a native-format run: the current identity of its routed
//! service, read from the native journal instead of a Compose receipt.
use super::super::bridges::NativeTargets;
use super::*;
use crate::provider::engine::inspection::Inspection;

/// `None` when `run` has no native journal, so the caller reads it as a
/// Compose-format run. A native run of another pool owner or boot refuses.
///
/// An endpoint is admitted only for a committed `ready-observed` run with no
/// staging file, for a selected service that carries a route, at the route's
/// port, while [`endpoints::observe`] accepts the container: owned, running,
/// attached to its declared networks and satisfying its readiness goal. Any
/// other state has no endpoint, so every bridge assignment on it reads as
/// stale. Engine GETs only: one per declared network and one per container.
pub(in crate::provider::graph) fn route_targets(
    candidate: &Candidate,
    engine: &impl Inspection,
    run: &str,
    services: &BTreeSet<&str>,
) -> Result<Option<NativeTargets>, CandidateError> {
    let root = journal::directory(candidate, run)?;
    let boot = engine.boot_id()?;
    if fs::symlink_metadata(&root).is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    {
        // A removed run in the bounded history is still this run: it has no
        // endpoint, so any assignment on it reads as stale, and a release of
        // its shared HTTPS lease can still see that it holds no bridge slot.
        if journal::directory_absent(candidate, &super::archive::directory(candidate, run)?)? {
            return Ok(None);
        }
        let (receipt, _) =
            super::archive::load_inspection(candidate, run, engine.incarnation(), boot)?;
        return Ok(Some(NativeTargets {
            resources: receipt.resources,
            endpoints: BTreeMap::new(),
            pids: BTreeMap::new(),
        }));
    }
    let (receipt, root, which) =
        journal::load_any_boot(candidate, run, engine.incarnation(), boot)?;
    if which == journal::ReceiptBoot::Ended {
        // A removed run of an ended boot still answers (HACK-2966): it has no
        // endpoint, so a release of its shared HTTPS lease in the new boot can
        // see that it holds no bridge slot. Any other run of another boot is
        // refused, as before.
        if receipt.phase != Phase::Removed {
            return Err(refused());
        }
        return Ok(Some(NativeTargets {
            resources: receipt.resources,
            endpoints: BTreeMap::new(),
            pids: BTreeMap::new(),
        }));
    }
    let mut targets = NativeTargets {
        resources: receipt.resources.clone(),
        endpoints: BTreeMap::new(),
        pids: BTreeMap::new(),
    };
    if receipt.phase != Phase::ReadyObserved
        || fs::symlink_metadata(root.join("state.pending")).is_ok()
    {
        return Ok(Some(targets));
    }
    let get = |resource: &Resource| -> Result<Option<Value>, CandidateError> {
        let path = format!(
            "/v1.53/{}/{}{}",
            resource.kind.collection(),
            resource.id.as_deref().unwrap_or(&resource.name),
            if resource.kind == Kind::Container {
                "/json"
            } else {
                ""
            }
        );
        match engine.get(&path) {
            Ok(value) => Ok(Some(value)),
            Err(error) if error.code == "engine_not_found" => Ok(None),
            Err(error) => Err(error),
        }
    };
    for service in services {
        let Some((resource, route)) = receipt
            .resources
            .get(&format!("container:{service}"))
            .filter(|resource| resource.kind == Kind::Container && resource.id.is_some())
            .and_then(|resource| resource.routing.as_ref().map(|route| (resource, route)))
        else {
            continue;
        };
        let Some(container) = get(resource)? else {
            continue;
        };
        let mut networks = BTreeMap::new();
        for key in resource.networks.as_deref().unwrap_or_default() {
            let key = format!("network:{key}");
            let Some(network) = receipt.resources.get(&key) else {
                return Err(refused());
            };
            networks.insert(key, get(network)?);
        }
        // A container that is not ready, or whose captured identity differs,
        // simply has no endpoint: the assignment on it is stale, not an error.
        let Ok(endpoint) = endpoints::observe(endpoints::ObserveOptions {
            receipt: &receipt,
            boot,
            service,
            port: route.port,
            container: &container,
            networks: &networks,
        }) else {
            continue;
        };
        targets.endpoints.insert((*service).to_owned(), endpoint);
        if let Some(pid) = container["State"]["Pid"]
            .as_u64()
            .filter(|pid| (2..=i32::MAX as u64).contains(pid))
        {
            targets.pids.insert((*service).to_owned(), pid as u32);
        }
    }
    Ok(Some(targets))
}
