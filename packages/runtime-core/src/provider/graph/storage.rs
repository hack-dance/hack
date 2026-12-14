//! Graph intent complements engine reference counts; neither grants deletion authority.
use super::{Kind, Receipt};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) fn references(
    receipt: &Receipt,
    journal_incomplete: bool,
    observations: &BTreeMap<String, Value>,
) -> Value {
    let volumes: Vec<Value> = receipt
        .resources
        .iter()
        .filter(|(_, resource)| resource.kind == Kind::Volume)
        .map(|(key, resource)| {
            let observed = observations.get(key).and_then(|v| v["state"].as_str());
            let classification = if resource.cache.is_some() {
                classify_cache(&receipt.phase, &resource.phase, journal_incomplete, observed)
            } else { classify(
                &receipt.phase,
                &resource.phase,
                journal_incomplete,
                observed,
            ) };
            json!({
                "name":resource.name,
                "resource":resource.key,
                "kind":if resource.cache.is_some() {"shared_dependency_cache"} else {"persistent_data"},
                "classification":classification,
                "observed_state":observed,
                "automatic_collection_allowed":false
            })
        })
        .collect();
    json!({
        "scope":"single_graph_persistent_volume_intent",
        "run":receipt.run,
        "owner":receipt.owner,
        "graph_phase":receipt.phase,
        "journal_incomplete":journal_incomplete,
        "cross_graph_references_checked":false,
        "cleanup_authorized":false,
        "volumes":volumes
    })
}

fn classify_cache(
    graph: &str,
    resource: &str,
    pending: bool,
    observed: Option<&str>,
) -> &'static str {
    if pending {
        return "recovery_required";
    }
    if graph == "removed"
        && resource == "released"
        && matches!(observed, Some("present" | "absent"))
    {
        return "released_shared_cache_reference";
    }
    classify(graph, resource, pending, observed)
}

fn classify(graph: &str, resource: &str, pending: bool, observed: Option<&str>) -> &'static str {
    if pending {
        return "recovery_required";
    }
    match (graph, resource, observed) {
        ("removed", "absent", Some("absent")) => "confirmed_removed",
        ("stopped-data-retained", "created", Some("present")) => "retained_for_restore",
        ("ready-observed" | "sleeping", "created", Some("present")) => "referenced_by_graph",
        ("stopped-data-retained" | "ready-observed" | "sleeping", "created", Some("absent")) => {
            "expected_data_missing"
        }
        _ => "recovery_required",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn released_cache_reference_does_not_claim_volume_deletion() {
        for observed in [Some("present"), Some("absent")] {
            assert_eq!(
                classify_cache("removed", "released", false, observed),
                "released_shared_cache_reference"
            );
            assert_eq!(
                classify_cache("removed", "released", true, observed),
                "recovery_required"
            );
        }
        assert_eq!(
            classify_cache("stopped-data-retained", "created", false, Some("present")),
            "retained_for_restore"
        );
        assert_eq!(
            classify_cache("ready-observed", "created", false, Some("absent")),
            "expected_data_missing"
        );
    }
    #[test]
    fn ordinary_cleanup_retains_intent_even_without_containers() {
        assert_eq!(
            classify("stopped-data-retained", "created", false, Some("present")),
            "retained_for_restore"
        );
        assert_eq!(
            classify("ready-observed", "created", false, Some("present")),
            "referenced_by_graph"
        );
        assert_eq!(
            classify("sleeping", "created", false, Some("present")),
            "referenced_by_graph"
        );
        assert_eq!(
            classify("removed", "absent", false, Some("absent")),
            "confirmed_removed"
        );
    }

    #[test]
    fn missing_data_and_interrupted_operations_never_become_disposable() {
        for phase in ["ready-observed", "sleeping", "stopped-data-retained"] {
            assert_eq!(
                classify(phase, "created", false, Some("absent")),
                "expected_data_missing"
            );
            assert_eq!(
                classify(phase, "created", true, Some("present")),
                "recovery_required"
            );
        }
        for phase in [
            "preparing",
            "cleanup-intent",
            "restoring",
            "failed-retained",
            "sleep-intent",
            "wake-intent",
        ] {
            for observed in [None, Some("present"), Some("absent")] {
                assert_eq!(
                    classify(phase, "created", false, observed),
                    "recovery_required"
                );
            }
        }
        assert_eq!(
            classify("removed", "absent", false, Some("present")),
            "recovery_required"
        );
        assert_eq!(
            classify("removed", "absent", true, Some("absent")),
            "recovery_required"
        );
    }
}
