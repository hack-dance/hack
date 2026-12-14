//! Durable graph enrollment survives coordinator rollover and blocks unsafe retention.
use super::*;
use std::path::{Component, Path};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Pending,
    Confirmed,
    Dormant,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelayCleanup {
    pub(crate) version: u8,
    pub(crate) runtime: [u8; 16],
    pub(crate) boot: [u8; 16],
    pub(crate) operation: [u8; 16],
    pub(crate) effect: [u8; 32],
    pub(crate) control_root: PathBuf,
    pub(crate) phase: Phase,
}
impl RelayCleanup {
    pub fn phase(&self) -> Phase {
        self.phase
    }
    pub fn control_root(&self) -> &Path {
        &self.control_root
    }
    pub(crate) fn valid(&self) -> bool {
        self.version == 1
            && self.runtime != [0; 16]
            && self.boot != [0; 16]
            && self.operation != [0; 16]
            && self.effect != [0; 32]
            && self.control_root.is_absolute()
            && self.control_root.as_os_str().len() <= 4096
            && self
                .control_root
                .components()
                .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
    }
    #[cfg(target_os = "macos")]
    pub(crate) fn new(
        control_root: &Path,
        selection: &super::super::relay_owner::lifecycle_intent::Selection,
    ) -> Result<Self, CandidateError> {
        let marker = Self {
            version: 1,
            runtime: selection.context.runtime,
            boot: selection.context.boot,
            operation: selection.operation,
            effect: selection.effect,
            control_root: control_root.into(),
            phase: Phase::Pending,
        };
        if !marker.valid() {
            return Err(refused());
        }
        Ok(marker)
    }
    /// Recovery selection only; callers must use the enrolled API, which revalidates
    /// the durable graph and coordinator before any effect can be admitted.
    #[cfg(target_os = "macos")]
    pub fn selection(&self) -> super::super::relay_owner::lifecycle_intent::Selection {
        super::super::relay_owner::lifecycle_intent::Selection {
            context: super::super::relay_owner::Context {
                runtime: self.runtime,
                boot: self.boot,
            },
            operation: self.operation,
            effect: self.effect,
        }
    }
    #[cfg(target_os = "macos")]
    pub(crate) fn matches(
        &self,
        control_root: &Path,
        selection: &super::super::relay_owner::lifecycle_intent::Selection,
    ) -> bool {
        self.valid()
            && self.control_root == control_root
            && self.runtime == selection.context.runtime
            && self.boot == selection.context.boot
            && self.operation == selection.operation
            && self.effect == selection.effect
    }
}
fn refused() -> CandidateError {
    error(
        "graph_relay_enrollment",
        "Graph relay enrollment requires explicit recovery or confirmed acknowledgement before this operation.",
    )
}
#[cfg(any(target_os = "macos", test))]
pub(super) fn immutable(receipt: &Receipt) -> Result<Value, CandidateError> {
    let mut value = serde_json::to_value(receipt).map_err(|_| refused())?;
    {
        // `started_from` is part of the phase (`Receipt::set_phase`).
        let value = value.as_object_mut().ok_or_else(refused)?;
        value.remove("phase");
        value.remove("started_from");
        value.remove("extending");
    }
    for group in ["resources", "probes"] {
        if let Some(items) = value.get_mut(group).and_then(Value::as_object_mut) {
            for item in items.values_mut() {
                item.as_object_mut().ok_or_else(refused)?.remove("phase");
            }
        }
    }
    Ok(value)
}

#[cfg(any(target_os = "macos", test))]
fn owned_container_id(receipt: &Receipt, id: &str) -> bool {
    receipt
        .resources
        .values()
        .any(|resource| resource.kind == Kind::Container && resource.id.as_deref() == Some(id))
}

#[cfg(any(target_os = "macos", test))]
fn sleep_pending_progress_allowed(original: &Receipt, current: &Receipt) -> bool {
    if current.sleep_pending == original.sleep_pending {
        return true;
    }
    if !current.sleep_pending.is_subset(&original.sleep_pending) {
        return false;
    }
    match current.phase.as_str() {
        "sleep-intent" | "wake-intent" | "reconciled-cleanup-only" | "cleanup-intent" => true,
        "stopped-data-retained" | "removed" => current.sleep_pending.is_empty(),
        _ => false,
    }
}

#[cfg(any(target_os = "macos", test))]
fn wake_pending_progress_allowed(original: &Receipt, current: &Receipt) -> bool {
    if current.wake_pending == original.wake_pending {
        return true;
    }
    match current.phase.as_str() {
        "sleep-intent" => current.wake_pending.is_subset(&original.wake_pending),
        "wake-intent" | "reconciled-cleanup-only" | "cleanup-intent" => current
            .wake_pending
            .iter()
            .all(|id| original.wake_pending.contains(id) || owned_container_id(original, id)),
        "stopped-data-retained" | "removed" => current.wake_pending.is_empty(),
        _ => false,
    }
}

#[cfg(any(target_os = "macos", test))]
fn normalize_pending_field(
    selected: &mut serde_json::Map<String, Value>,
    field: &str,
    original: &BTreeSet<String>,
) -> Result<(), CandidateError> {
    if original.is_empty() {
        selected.remove(field);
    } else {
        selected.insert(
            field.into(),
            serde_json::to_value(original).map_err(|_| refused())?,
        );
    }
    Ok(())
}

/// An existing cleanup may advance an unacknowledged create to its observed
/// ID, or settle/clear `sleep_pending` and `wake_pending` entries during
/// cleanup/recovery progress. Keep every already-selected ID and immutable
/// field in the comparison; foreign or newly forged pending entries are refused.
#[cfg(any(target_os = "macos", test))]
pub(super) fn matches_cleanup_progress(
    original: &Receipt,
    current: &Receipt,
) -> Result<bool, CandidateError> {
    let mut selected = immutable(current)?;
    for (key, resource) in &current.resources {
        if original.resources.get(key).is_some_and(|previous| {
            previous.id != resource.id && previous.matches_cleanup_id(resource, &current.phase)
        }) {
            let item = selected["resources"][key]
                .as_object_mut()
                .ok_or_else(refused)?;
            item.insert("id".into(), Value::Null);
            item.remove("cleanup_observed_create");
        }
    }
    if current.sleep_pending != original.sleep_pending {
        if !sleep_pending_progress_allowed(original, current) {
            return Ok(false);
        }
        let object = selected.as_object_mut().ok_or_else(refused)?;
        normalize_pending_field(object, "sleep_pending", &original.sleep_pending)?;
    }
    if current.wake_pending != original.wake_pending {
        if !wake_pending_progress_allowed(original, current) {
            return Ok(false);
        }
        let object = selected.as_object_mut().ok_or_else(refused)?;
        normalize_pending_field(object, "wake_pending", &original.wake_pending)?;
    }
    Ok(immutable(original)? == selected)
}

fn exists(path: &Path) -> Result<bool, CandidateError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(state::io(e)),
    }
}
fn legacy(root: &Path) -> Result<bool, CandidateError> {
    state::check_private_directory(root)?;
    if exists(&root.join("state.pending"))? {
        return Err(refused());
    }
    Ok(exists(&root.join("relay-cleanup-bridges.json"))?
        || exists(&root.join("relay-cleanup-bridges.pending"))?)
}
pub(super) fn ordinary_mutation(root: &Path, receipt: &Receipt) -> Result<(), CandidateError> {
    let legacy = legacy(root)?;
    if receipt.relay_cleanup.is_some() || receipt.relay_startup.is_some() || legacy {
        return Err(refused());
    }
    Ok(())
}
pub(super) fn retention(root: &Path, receipt: &Receipt) -> Result<(), CandidateError> {
    #[cfg(target_os = "macos")]
    if super::absent_publication_cleanup::retained_current(root, receipt)? {
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    if super::dead_owner_cleanup::current_completed_precedence(root, receipt)? {
        if !super::dead_owner_cleanup::retained(root, receipt)? {
            return Err(refused());
        }
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    if super::live_owner_cleanup::retained(root, receipt)?
        || super::dead_owner_cleanup::retained(root, receipt)?
        || super::absent_publication_cleanup::retained(root, receipt)?
    {
        return Ok(());
    }
    retention_receipt(receipt, legacy(root)?)
}
/// Also used on the bounded exported receipt before resumed prune effects.
pub(super) fn retention_receipt(receipt: &Receipt, legacy: bool) -> Result<(), CandidateError> {
    initializer_cache::require_resolved(receipt)?;
    match &receipt.relay_cleanup {
        None if !legacy && receipt.relay_startup.is_none() => Ok(()),
        Some(marker) if marker.valid() && marker.phase == Phase::Confirmed => {
            #[cfg(target_os = "macos")]
            {
                host_relay::require_acknowledged_enrollment(receipt)
            }
            #[cfg(not(target_os = "macos"))]
            {
                Err(refused())
            }
        }
        _ => Err(refused()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::graph::tests::Fixture;
    use std::os::unix::fs::symlink;
    fn receipt() -> Receipt {
        serde_json::from_value(json!({"version":1,"run":"a".repeat(32),"owner":"b".repeat(32),"namespace":"c".repeat(64),"plan_id":"d".repeat(64),"phase":"removed","readiness":{},"resources":{}})).unwrap()
    }
    fn marker() -> RelayCleanup {
        RelayCleanup {
            version: 1,
            runtime: [1; 16],
            boot: [2; 16],
            operation: [3; 16],
            effect: [4; 32],
            control_root: PathBuf::from("/private/owned/control"),
            phase: Phase::Pending,
        }
    }
    #[test]
    fn legacy_ordinary_graphs_remain_allowed_but_enrollment_blocks_mutations() {
        let fixture = Fixture::new();
        let mut receipt = receipt();
        assert!(ordinary_mutation(&fixture.0, &receipt).is_ok());
        assert!(retention(&fixture.0, &receipt).is_ok());
        assert!(
            serde_json::to_value(&receipt)
                .unwrap()
                .get("relay_cleanup")
                .is_none()
        );
        for phase in [Phase::Pending, Phase::Confirmed, Phase::Dormant] {
            let mut marker = marker();
            marker.phase = phase;
            receipt.relay_cleanup = Some(marker);
            assert_eq!(
                ordinary_mutation(&fixture.0, &receipt).unwrap_err().code,
                "graph_relay_enrollment"
            );
            if phase != Phase::Confirmed {
                assert!(retention(&fixture.0, &receipt).is_err());
            }
        }
    }
    #[test]
    fn legacy_selection_and_uncertain_journals_refuse_without_changing_files() {
        let fixture = Fixture::new();
        let receipt = receipt();
        let selection = fixture.0.join("relay-cleanup-bridges.json");
        fs::write(&selection, b"legacy-selection").unwrap();
        assert!(ordinary_mutation(&fixture.0, &receipt).is_err());
        assert!(retention(&fixture.0, &receipt).is_err());
        assert!(retention_receipt(&receipt, true).is_err());
        assert_eq!(fs::read(&selection).unwrap(), b"legacy-selection");
        fs::remove_file(&selection).unwrap();
        let pending = fixture.0.join("state.pending");
        symlink(fixture.0.join("missing"), &pending).unwrap();
        assert!(ordinary_mutation(&fixture.0, &receipt).is_err());
        assert!(retention(&fixture.0, &receipt).is_err());
        assert!(pending.is_symlink());
    }
    #[test]
    fn marker_validation_is_strict_and_unknown_fields_refuse() {
        let value = marker();
        assert!(value.valid());
        let mut changed = value.clone();
        changed.operation = [0; 16];
        assert!(!changed.valid());
        changed = value.clone();
        changed.control_root = "relative".into();
        assert!(!changed.valid());
        changed = value.clone();
        changed.control_root = "/private/../other".into();
        assert!(!changed.valid());
        let mut encoded = serde_json::to_value(value).unwrap();
        encoded["extra"] = json!(true);
        assert!(serde_json::from_value::<RelayCleanup>(encoded).is_err());
    }
    #[test]
    fn sleep_and_wake_pending_cleanup_progress_checks_proven_removal_only() {
        let web_id = "1".repeat(64);
        let db_id = "2".repeat(64);
        let foreign_id = "9".repeat(64);
        let mut original: Receipt = serde_json::from_value(json!({
            "version": 1,
            "run": "a".repeat(32),
            "owner": "b".repeat(32),
            "namespace": "c".repeat(64),
            "plan_id": "d".repeat(64),
            "phase": "sleep-intent",
            "sleep_pending": [web_id, db_id],
            "readiness": { "web": "started", "db": "started" },
            "resources": {
                "container:web": {
                    "kind": "container",
                    "key": "web",
                    "name": "hkg-web",
                    "phase": "started",
                    "id": web_id
                },
                "container:db": {
                    "kind": "container",
                    "key": "db",
                    "name": "hkg-db",
                    "phase": "started",
                    "id": db_id
                }
            }
        }))
        .unwrap();

        // Cross-boot clearing of old-boot sleep_pending into wake-intent/cleanup-intent/stopped is valid progress.
        for phase in [
            "sleep-intent",
            "wake-intent",
            "cleanup-intent",
            "stopped-data-retained",
            "removed",
        ] {
            let mut cleared = original.clone();
            cleared.phase = phase.into();
            cleared.sleep_pending.clear();
            assert!(
                matches_cleanup_progress(&original, &cleared).unwrap(),
                "cleared sleep_pending in phase {phase} must match cleanup progress"
            );
        }

        // Partial subset removal in transition phases is allowed, but stopped/removed requires empty.
        let mut partial = original.clone();
        partial.phase = "cleanup-intent".into();
        partial.sleep_pending.remove(&db_id);
        assert!(matches_cleanup_progress(&original, &partial).unwrap());
        partial.phase = "stopped-data-retained".into();
        assert!(!matches_cleanup_progress(&original, &partial).unwrap());

        // Adding a new/foreign ID or mutating in ready-observed/sleeping MUST be refused.
        let mut forged = original.clone();
        forged.phase = "cleanup-intent".into();
        forged.sleep_pending.insert(foreign_id.clone());
        assert!(!matches_cleanup_progress(&original, &forged).unwrap());

        let mut wrong_phase = original.clone();
        wrong_phase.phase = "ready-observed".into();
        wrong_phase.sleep_pending.clear();
        assert!(!matches_cleanup_progress(&original, &wrong_phase).unwrap());

        // Thaw-for-cleanup arming an owned container ID in wake_pending is allowed during wake/cleanup-intent,
        // while forging a foreign ID or leaving wake_pending non-empty in stopped-data-retained is refused.
        let mut armed_wake = original.clone();
        armed_wake.phase = "wake-intent".into();
        armed_wake.sleep_pending.clear();
        armed_wake.wake_pending.insert(web_id.clone());
        assert!(matches_cleanup_progress(&original, &armed_wake).unwrap());

        let mut forged_wake = armed_wake.clone();
        forged_wake.wake_pending.insert(foreign_id);
        assert!(!matches_cleanup_progress(&original, &forged_wake).unwrap());

        let mut stopped_with_wake = armed_wake;
        stopped_with_wake.phase = "stopped-data-retained".into();
        assert!(!matches_cleanup_progress(&original, &stopped_with_wake).unwrap());

        // Original with non-empty wake_pending cleared during cross-boot/cleanup is accepted.
        original.wake_pending.insert(web_id);
        let mut cleared_both = original.clone();
        cleared_both.phase = "stopped-data-retained".into();
        cleared_both.sleep_pending.clear();
        cleared_both.wake_pending.clear();
        assert!(matches_cleanup_progress(&original, &cleared_both).unwrap());
    }
}
