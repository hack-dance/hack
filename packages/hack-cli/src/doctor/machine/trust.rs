//! Read-only inspection of the current shared Caddy owner on macOS.
//! Subject names only group older roots. They never establish trust.
use super::*;
use crate::mac_trust::{Keychain, certificates};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use x509_cert::ext::pkix::BasicConstraints;
const MISSING: &str =
    "macOS System keychain is missing the current Caddy Local CA (it may contain an older root)";
const UNTRUSTED: &str = "Current Caddy Local CA does not pass macOS TLS trust verification";

fn family(subject: &str) -> String {
    let mut normalized = String::with_capacity(subject.len());
    let mut word = String::new();
    for ch in subject.chars().chain(['\0']) {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            word.push(ch);
        } else {
            if word.len() == 4 && word.bytes().all(|b| b.is_ascii_digit()) {
                normalized.push_str("YYYY");
            } else {
                normalized.push_str(&word);
            }
            if ch != '\0' {
                normalized.push(ch)
            }
            word.clear();
        }
    }
    normalized
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Inventory {
    count: usize,
    expired: usize,
    not_yet_valid: usize,
    sha256: Vec<String>,
}
impl Inventory {
    fn record(self, audit: &mut Audit) {
        let n = self.count;
        let (level, detail) = if n == 0 {
            (
                "ok",
                "0 superseded Caddy roots remain in the macOS System keychain.".into(),
            )
        } else {
            let mut validity = format!("{} expired", self.expired);
            if self.not_yet_valid > 0 {
                validity.push_str(&format!(", {} not yet valid", self.not_yet_valid));
            }
            let noun = if n == 1 {
                "root remains"
            } else {
                "roots remain"
            };
            let listed = self.sha256[..n.min(8)].join(", ");
            let extra = if n > 8 {
                format!(" (+{} more)", n - 8)
            } else {
                String::new()
            };
            (
                "warn",
                format!(
                    "{n} superseded Caddy {noun} in the macOS System keychain ({validity}). SHA-256: {listed}{extra}. Hack does not remove them; see docs/guides/macos-certificate-trust.md to remove one by exact fingerprint."
                ),
            )
        };
        Observation {
            level,
            detail,
            field: "supersededRoots",
            report: json!(self),
        }
        .record(audit, "superseded caddy roots", Instant::now());
    }
}

fn inventory(current: &[u8], list: &[u8], now: Duration) -> Option<(bool, Inventory)> {
    let (expected, cert) = certificates(current).next()?;
    let name = family(&cert.tbs_certificate.subject.to_string());
    let mut present = false;
    let mut others = BTreeMap::new();
    for (der, cert) in certificates(list) {
        if der == expected {
            present = true;
            continue;
        }
        let tbs = cert.tbs_certificate;
        if tbs.issuer != tbs.subject
            || family(&tbs.subject.to_string()) != name
            || !tbs
                .get::<BasicConstraints>()
                .ok()
                .flatten()
                .is_some_and(|(_, bc)| bc.ca)
        {
            continue;
        }
        let fingerprint =
            format!("{:x}", hack_runtime_core::Hex(Sha256::digest(&der))).to_ascii_uppercase();
        others.insert(fingerprint, tbs.validity);
    }
    Some((
        present,
        Inventory {
            count: others.len(),
            expired: others
                .values()
                .filter(|v| now > v.not_after.to_unix_duration())
                .count(),
            not_yet_valid: others
                .values()
                .filter(|v| now < v.not_before.to_unix_duration())
                .count(),
            sha256: others.into_keys().take(32).collect(),
        },
    ))
}

fn inspect(
    path: &Path,
    pem: &[u8],
    signal: &AtomicUsize,
) -> Option<(Option<&'static str>, Inventory)> {
    let keychain = Keychain {
        signal,
        deadline: Duration::from_secs(5),
    };
    let result = keychain.listing()?;
    let list = result.status.success().then_some(result.stdout)?;
    let (present, others) = inventory(
        pem,
        &list,
        SystemTime::now().duration_since(UNIX_EPOCH).ok()?,
    )?;
    let issue = if !present {
        Some(MISSING)
    } else if keychain.trusted(path) != Some(true) {
        Some(UNTRUSTED)
    } else {
        None
    };
    Some((issue, others))
}

pub(super) fn observe(audit: &mut Audit, runtime: &Runtime<'_>) {
    let start = Instant::now();
    let enabled = cfg!(target_os = "macos")
        && settings::var("HACK_HOST_PROBES_DISABLE").as_deref() != Some("1");
    let checked = enabled
        .then(|| {
            native::https::inspect_root(&runtime.home, &runtime.binary, |path, pem| {
                inspect(path, pem, runtime.signal)
            })
        })
        .flatten();
    if let Some(check) = checked {
        audit.record(
            "native https owner",
            start,
            "ok",
            "Active Caddy listener and exact current root verified.",
        );
        let (issue, roots) = match check {
            Some((issue, roots)) => (issue, Some(roots)),
            None => (Some(MISSING), None),
        };
        audit.record(
            "native root trust",
            Instant::now(),
            if issue.is_none() { "ok" } else { "error" },
            issue.unwrap_or("Exact live root passes macOS System-keychain TLS trust."),
        );
        if let Some(roots) = roots {
            roots.record(audit)
        } else {
            audit.record("superseded caddy roots",Instant::now(),"warn","Not inventoried: the current Caddy root or the System keychain listing is unavailable.");
        }
    } else {
        audit.record("native https owner",start,"warn","No verified active native Caddy listener/root. Trust cannot be inferred from a retained certificate or similarly named keychain entry.");
        audit.record(
            "native root trust",
            Instant::now(),
            "warn",
            "Skipped until the active Caddy owner and root are verified.",
        );
    }
    let start = Instant::now();
    if enabled
        && interrupted_exit(runtime.signal).is_none()
        && let Some(result) =
            crate::compose::global::doctor_route(&runtime.home, &runtime.binary, runtime.signal)
    {
        let id = "native hack.local route";
        match result {
            Ok((report, detail)) => Observation {
                level: if report["status"] == "current" {
                    "ok"
                } else {
                    "warn"
                },
                field: "hackLocalRoute",
                detail,
                report,
            }
            .record(audit, id, start),
            Err(err) => {
                audit.record(
                    id,
                    start,
                    "warn",
                    format!("Unable to inspect the hack.local route: {err}"),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests;
