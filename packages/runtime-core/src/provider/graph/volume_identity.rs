//! Volume incarnation shared by retained-data workflows and cache quarantine.
//! Docker local volume `CreatedAt` is directory mtime, so it is evidence only.
use super::*;

pub(super) fn stable_fields(inspected: &Value) -> Value {
    let mut stable = inspected.clone();
    if let Some(fields) = stable.as_object_mut() {
        fields.remove("CreatedAt");
    }
    stable
}

pub(super) fn same(
    admitted: &Value,
    admitted_root: &str,
    current: &Value,
    current_root: &str,
) -> bool {
    admitted.is_object()
        && volume_subpaths::valid_identity(admitted_root)
        && admitted_root == current_root
        && stable_fields(admitted) == stable_fields(current)
}

/// Capture stable inspection and a guest-observed `_data` dev:ino. A second
/// inspection fences metadata changes during observation; callers retain their
/// provider lease and re-observe this identity at the effect boundary.
///
/// `Ok(None)` means the first inspection found no volume. Each caller maps it
/// to its own absence contract: missing retained data, a closed recovery
/// refusal, or the removal-recovery absent branch. A volume that disappears
/// after the first inspection is an identity failure, not absence.
pub(super) fn observe(
    engine: &Engine<'_>,
    receipt: &Receipt,
    resource: &Resource,
) -> Result<Option<Value>, CandidateError> {
    observe_with(
        resource,
        || inspect_resource(engine, receipt, resource),
        // Observation must also work under cleanup-only recovery admission.
        // This retains the guest lease/boot checks without allocation admission.
        |program, arguments| engine.guest().execute_cleanup(program, arguments),
    )
}

pub(super) fn observe_with(
    resource: &Resource,
    mut inspect: impl FnMut() -> Result<Option<Value>, CandidateError>,
    execute: impl FnOnce(&str, &[&str]) -> Result<String, CandidateError>,
) -> Result<Option<Value>, CandidateError> {
    let Some(before) = inspect()? else {
        return Ok(None);
    };
    let directory = volume_subpaths::directory_identity_with(execute, resource, &before)?;
    let after = inspect()?
        .ok_or_else(|| error("graph_volume_identity", "Volume identity is unavailable."))?;
    if stable_fields(&before) != stable_fields(&after) {
        return Err(error(
            "graph_volume_identity",
            "Volume changed during observation.",
        ));
    }
    Ok(Some(projection(&before, &directory)))
}

/// Observe multiple retained volumes with one batched guest `_data` identity check,
/// preserving per-volume before/after Docker inspection fencing.
pub(super) fn observe_retained_batch(
    engine: &Engine<'_>,
    receipt: &Receipt,
    resources: &[&Resource],
) -> Result<Vec<Value>, CandidateError> {
    observe_retained_batch_with(
        resources,
        |resource| inspect_resource(engine, receipt, resource),
        |program, arguments| engine.guest().execute_cleanup(program, arguments),
    )
}

pub(super) fn observe_retained_batch_with(
    resources: &[&Resource],
    mut inspect: impl FnMut(&Resource) -> Result<Option<Value>, CandidateError>,
    execute: impl FnOnce(&str, &[&str]) -> Result<String, CandidateError>,
) -> Result<Vec<Value>, CandidateError> {
    if resources.is_empty() {
        return Ok(Vec::new());
    }
    let mut before = Vec::with_capacity(resources.len());
    for resource in resources {
        let inspected = inspect(resource)?
            .ok_or_else(|| error("graph_data_missing", "Retained volume is missing."))?;
        before.push(inspected);
    }
    let pairs = resources
        .iter()
        .copied()
        .zip(before.iter())
        .collect::<Vec<_>>();
    let directories = volume_subpaths::directory_identities_with(execute, &pairs)?;
    let mut projections = Vec::with_capacity(resources.len());
    for ((resource, first), directory) in resources.iter().zip(before).zip(directories) {
        let after = inspect(resource)?
            .ok_or_else(|| error("graph_volume_identity", "Volume identity is unavailable."))?;
        if stable_fields(&first) != stable_fields(&after) {
            return Err(error(
                "graph_volume_identity",
                "Volume changed during observation.",
            ));
        }
        projections.push(projection(&first, &directory));
    }
    Ok(projections)
}

/// Recovery selections keep their closed refusal, as before the stable
/// projection: absence and identity refusals from this module or the `_data`
/// identity check become `refused`, while provider inspection and guest
/// transport failures propagate unchanged.
#[cfg(any(test, target_os = "macos"))]
pub(super) fn recovery(
    observed: Result<Option<Value>, CandidateError>,
    refused: impl FnOnce() -> CandidateError,
) -> Result<Value, CandidateError> {
    match observed {
        Ok(Some(value)) => Ok(value),
        Ok(None) => Err(refused()),
        Err(failure)
            if matches!(
                failure.code,
                "graph_volume_identity" | "graph_volume_subpath"
            ) =>
        {
            Err(refused())
        }
        Err(failure) => Err(failure),
    }
}

pub(super) fn projection(inspected: &Value, directory: &str) -> Value {
    json!({"inspected": stable_fields(inspected), "directory": directory})
}

/// Select exactly the graph's retained volumes. Both host-pin and absent-publisher
/// recovery persist this projection, with no timestamp-based fallback.
#[cfg(any(test, target_os = "macos"))]
pub(super) fn select_with(
    receipt: &Receipt,
    mut observe: impl FnMut(&Resource) -> Result<Value, CandidateError>,
) -> Result<BTreeMap<String, Value>, CandidateError> {
    receipt
        .resources
        .iter()
        .filter(|(_, resource)| resource.kind == Kind::Volume)
        .map(|(key, resource)| Ok((key.clone(), observe(resource)?)))
        .collect()
}

#[cfg(any(test, target_os = "macos"))]
pub(super) fn verify_with(
    receipt: &Receipt,
    selected: &BTreeMap<String, Value>,
    observe: impl FnMut(&Resource) -> Result<Value, CandidateError>,
) -> Result<(), CandidateError> {
    if &select_with(receipt, observe)? != selected {
        return Err(error(
            "graph_volume_identity",
            "Retained volume identity changed.",
        ));
    }
    Ok(())
}

/// An already removed volume is allowed only during explicit removal recovery.
/// Callers supply projections containing the freshly observed `_data` inode.
#[cfg(any(test, target_os = "macos"))]
pub(super) fn retained_matches(
    expected: Option<&Value>,
    observed: Option<&Value>,
    recovering: bool,
) -> bool {
    match (expected, observed) {
        (Some(a), Some(b)) => a == b,
        (Some(_), None) => recovering,
        (None, None) => true,
        _ => false,
    }
}

#[cfg(test)]
mod batch_tests {
    use super::*;

    fn volume(name: &str) -> Resource {
        Resource {
            routing: None,
            loopback_ports: Vec::new(),
            networks: None,
            outbound: false,
            cache: None,
            cache_provenance: None,
            disposable_caches: Vec::new(),
            restart_policy: None,
            kind: Kind::Volume,
            key: name.to_owned(),
            name: name.to_owned(),
            id: None,
            cleanup_observed_create: false,
            image: None,
            phase: "present".to_owned(),
            amd64_emulation: None,
        }
    }

    fn inspected(name: &str, created: &str) -> Value {
        json!({
            "Name": name,
            "Mountpoint": format!("/var/lib/docker/volumes/{name}/_data"),
            "CreatedAt": created,
            "Labels": {"hack.owner": "o"},
        })
    }

    #[test]
    fn observe_retained_batch_matches_single_and_uses_one_guest_exec() {
        let a = volume("vol-a");
        let b = volume("vol-b");
        let mut exec_calls = 0usize;
        let batched = observe_retained_batch_with(
            &[&a, &b],
            |r| Ok(Some(inspected(&r.name, "2026-01-01T00:00:00Z"))),
            |_script, args| {
                exec_calls += 1;
                assert_eq!(
                    args,
                    &[
                        "/var/lib/docker/volumes/vol-a/_data",
                        "/var/lib/docker/volumes/vol-b/_data",
                    ]
                );
                Ok("10:101\n10:202\n".to_owned())
            },
        )
        .unwrap();
        assert_eq!(exec_calls, 1);

        let single_a = observe_with(
            &a,
            || Ok(Some(inspected("vol-a", "2026-01-01T00:00:00Z"))),
            |_, _| Ok("10:101\n".to_owned()),
        )
        .unwrap()
        .unwrap();
        let single_b = observe_with(
            &b,
            || Ok(Some(inspected("vol-b", "2026-01-01T00:00:00Z"))),
            |_, _| Ok("10:202\n".to_owned()),
        )
        .unwrap()
        .unwrap();
        assert_eq!(batched, vec![single_a, single_b]);
    }

    #[test]
    fn observe_retained_batch_refuses_missing_mismatch_and_drift() {
        let a = volume("vol-a");
        let b = volume("vol-b");

        let mut exec_calls = 0usize;
        let missing = observe_retained_batch_with(
            &[&a, &b],
            |r| Ok((r.name == "vol-a").then(|| inspected(&r.name, "t"))),
            |_, _| {
                exec_calls += 1;
                Ok("10:1\n10:2\n".to_owned())
            },
        );
        assert_eq!(missing.unwrap_err().code, "graph_data_missing");
        assert_eq!(exec_calls, 0);

        let short_output = observe_retained_batch_with(
            &[&a, &b],
            |r| Ok(Some(inspected(&r.name, "t"))),
            |_, _| Ok("10:1\n".to_owned()),
        );
        assert_eq!(short_output.unwrap_err().code, "graph_volume_subpath");

        let mut inspect_calls = 0usize;
        let drifted = observe_retained_batch_with(
            &[&a, &b],
            |r| {
                inspect_calls += 1;
                let mut v = inspected(&r.name, "t");
                if inspect_calls == 4 {
                    v["Labels"]["changed"] = json!("yes");
                }
                Ok(Some(v))
            },
            |_, _| Ok("10:1\n10:2\n".to_owned()),
        );
        assert_eq!(drifted.unwrap_err().code, "graph_volume_identity");
    }
}
