//! Apply the upgrade report's policy to the shared proxy observations.
use super::{Finding, Status};
use crate::proxy::{endpoints, failures, message, witness};
use std::{net::SocketAddr, path::Path, sync::atomic::AtomicUsize};

pub(super) fn inspect(file: &Path, signal: &AtomicUsize) -> Finding {
    let warning = |text: &str| Finding::new("proxy-ports", Status::Warn, text).args(&["doctor"]);
    let Some((trust, meta)) = witness(file, signal) else {
        return warning(
            "Cannot verify loopback forwarding: the running Hack proxy's internal CA is unavailable. Check global proxy status and the caddy local ca diagnostic.",
        );
    };
    let Some(targets) = endpoints(&meta, None) else {
        return warning(
            "Cannot verify loopback forwarding: the running proxy's published port bindings are unavailable.",
        );
    };
    if targets.is_empty() {
        return Finding::new(
            "proxy-ports",
            Status::Ok,
            "Loopback check skipped: the proxy does not publish the selected ports on these loopback addresses. Review proxy.bind_address and local DNS overrides if loopback access is needed.",
        );
    }
    let failed = failures(&targets, &trust, signal);
    if failed.is_empty() {
        let text = targets
            .iter()
            .map(SocketAddr::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        return Finding::new(
            "proxy-ports",
            Status::Ok,
            format!(
                "Loopback ports reachable ({text}); HTTPS verifies against the running Hack proxy's internal CA."
            ),
        );
    }
    warning(&message(&failed, &[]))
}
