//! Apply the upgrade report's policy to the shared proxy observations.
use super::{Finding, Status};
use crate::proxy::{
    LEGACY_NAME, SKIPPED, UNPUBLISHED, UNVERIFIED, endpoints, failures, message, reachable, witness,
};
use std::{path::Path, sync::atomic::AtomicUsize};

pub(super) fn inspect(file: &Path, signal: &AtomicUsize) -> Finding {
    let warning = |text: &str| Finding::new("proxy-ports", Status::Warn, text).args(&["doctor"]);
    let Some((trust, meta)) = witness(file, signal) else {
        return warning(UNVERIFIED);
    };
    let Some(targets) = endpoints(&meta, None) else {
        return warning(UNPUBLISHED);
    };
    if targets.is_empty() {
        return Finding::new("proxy-ports", Status::Ok, SKIPPED);
    }
    let failed = failures(&targets, LEGACY_NAME, &trust, signal);
    if failed.is_empty() {
        return Finding::new("proxy-ports", Status::Ok, reachable(&targets));
    }
    warning(&message(&failed, &[]))
}
