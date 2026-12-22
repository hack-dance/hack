//! The pool's pre-boot refusal is the one runtime failure that establishes
//! it never started a VM. Only its closed diagnostic can cross the private
//! worker connection. Never relay the runtime's message, command or stderr.
use hack_runtime_core::{AdmissionDiagnostic, AdmissionReason as Reason};
use serde_json::{Value, json};
use std::{collections::HashSet, process::Output};

const VERSION: u8 = 1;
pub(crate) const CODE: &str = "admission_rejected";
pub(crate) const LIMIT: usize = 4096;
pub(crate) const NEW: &str = "new-pool-storage-overlay-host-reserve";
pub(crate) const LIVE: &str = "verified-live-owned-pool-host-reserve";
pub(crate) const STOPPED: &str = "verified-stopped-owned-pool-host-reserve";
const FLOOR: &str = "research-floor";
const RAW: &str = "raw-free-pages";
const AVAILABLE: &str = "free-plus-file-cache-estimate";

pub(crate) fn bytes(v: &Value) -> Option<u64> {
    v.as_u64().filter(|n| *n < 1 << 53)
}
fn reason(input: &Value) -> Option<Reason> {
    let basis = |names: &[&'static str]| {
        let s = input["basis"].as_str()?;
        names.iter().copied().find(|&name| name == s)
    };
    let r = match input["kind"].as_str()? {
        "host" => Reason::Host,
        "load" => Reason::Load,
        "thermal" => Reason::Thermal,
        "swap" => Reason::Swap,
        "memory_pressure" => Reason::MemoryPressure {
            state: ["critical", "warning", "unknown"]
                .into_iter()
                .find(|&v| input["state"] == v)?,
        },
        "memory" => {
            let available_bytes = bytes(&input["available_bytes"])?;
            let required_bytes = bytes(&input["required_bytes"])?;
            if available_bytes >= required_bytes {
                return None;
            }
            Reason::Memory {
                available_bytes,
                required_bytes,
                basis: basis(&[RAW, AVAILABLE])?,
            }
        }
        "disk" => {
            let free_bytes = bytes(&input["free_bytes"])?;
            let required_bytes = bytes(&input["required_bytes"])?;
            let basis = basis(&[NEW, LIVE, STOPPED, FLOOR])?;
            let existing_pool_required_bytes = match input.get("existing_pool_required_bytes") {
                None => None,
                Some(n) if basis == NEW => {
                    Some(bytes(n).filter(|n| (1..required_bytes).contains(n))?)
                }
                _ => return None,
            };
            if free_bytes >= required_bytes {
                return None;
            }
            Reason::Disk {
                free_bytes,
                required_bytes,
                basis,
                existing_pool_required_bytes,
            }
        }
        _ => return None,
    };
    Some(r)
}

pub(crate) fn checked(v: &Value) -> Option<AdmissionDiagnostic> {
    let list = v["reasons"].as_array()?;
    if !(1..=7).contains(&list.len()) {
        return None;
    }
    let mut seen = HashSet::new();
    let mut reasons = Vec::with_capacity(list.len());
    for item in list {
        let r = reason(item)?;
        if !seen.insert(std::mem::discriminant(&r)) {
            return None;
        }
        reasons.push(r);
    }
    // Reject extra fields, unknown versions and partial reports as one unit.
    let diagnostic = AdmissionDiagnostic {
        version: VERSION,
        reasons,
    };
    (serde_json::to_value(&diagnostic).ok()? == *v).then_some(diagnostic)
}

pub(crate) struct Refused(Option<AdmissionDiagnostic>);

impl Refused {
    pub(crate) fn from_boot(output: &Output) -> Option<Self> {
        if output.status.code() != Some(2)
            || !output.stdout.is_empty()
            || output.stderr.len() > 64 * 1024
        {
            return None;
        }
        serde_json::from_slice::<crate::inputs::Unique>(&output.stderr).ok()?;
        let v: Value = serde_json::from_slice(&output.stderr).ok()?;
        (v["code"] == CODE).then(|| Self(checked(&v["admission"])))
    }

    pub(crate) fn encode(&self) -> Option<Vec<u8>> {
        serde_json::to_vec(&self.0).ok()
    }
    pub(crate) fn decode(input: &[u8]) -> Option<Self> {
        if input.len() > LIMIT {
            return None;
        }
        serde_json::from_slice::<crate::inputs::Unique>(input).ok()?;
        let v: Value = serde_json::from_slice(input).ok()?;
        if v.is_null() {
            return Some(Self(None));
        }
        Some(Self(Some(checked(&v)?)))
    }

    pub(crate) fn detail(&self) -> Value {
        let mut detail = json!({"outcome":"not-started", "canceled":false, "stage":"runtime-start", "nativeCode":CODE});
        if let Some(diagnostic) = &self.0 {
            detail["admission"] = json!({"reasons":public_reasons(diagnostic)});
        }
        detail
    }

    pub(crate) fn message(&self, launcher: &str) -> String {
        let why = match &self.0 {
            None => format!(
                "The runtime did not name its reasons in a form this version reads. Run {launcher} doctor for the native start capacity check."
            ),
            Some(diagnostic) => format!("{}, then run the command again.", explanation(diagnostic)),
        };
        format!("Native start refused ({CODE}): the native VM was not started. {why}")
    }
}

pub(crate) fn public_reasons(diagnostic: &AdmissionDiagnostic) -> Vec<Value> {
    diagnostic
        .reasons
        .iter()
        .map(|r| {
            let mut value = json!(r);
            let object = value.as_object_mut().expect("tagged runtime reason");
            for (wire, public) in [
                ("available_bytes", "availableBytes"),
                ("required_bytes", "requiredBytes"),
                ("free_bytes", "freeBytes"),
                ("existing_pool_required_bytes", "existingPoolRequiredBytes"),
            ] {
                if let Some(n) = object.remove(wire) {
                    object.insert(public.into(), n);
                }
            }
            value
        })
        .collect()
}

fn gib(tenths: u64) -> String {
    if tenths.is_multiple_of(10) {
        format!("{} GiB", tenths / 10)
    } else {
        format!("{}.{} GiB", tenths / 10, tenths % 10)
    }
}
pub(crate) fn observed(n: u64) -> String {
    gib((n * 10) / (1 << 30))
}
pub(crate) fn required(n: u64) -> String {
    gib((n * 10).div_ceil(1 << 30))
}

fn sentence(r: Reason) -> String {
    match r {
        Reason::Host => "The native engine needs an Apple Silicon Mac.".into(),
        Reason::Load => "The one-minute load is at or above this profile's ceiling.".into(),
        Reason::Thermal => "macOS reports a thermal or performance warning.".into(),
        Reason::Swap => "macOS swapped memory out during the startup check.".into(),
        Reason::MemoryPressure { state } => match state {
            "critical" => "macOS reports critical memory pressure.",
            "warning" => {
                "macOS reports elevated memory pressure. This profile requires normal pressure."
            }
            _ => "Hack could not read the memory pressure level required by this profile.",
        }
        .into(),
        Reason::Memory {
            available_bytes,
            required_bytes,
            basis,
        } => {
            let available = observed(available_bytes);
            let need = required(required_bytes);
            if basis == RAW {
                format!("Free memory is {available}; the research profile needs {need}.")
            } else {
                format!(
                    "Available memory is {available} (free plus file cache). The pool needs {need}."
                )
            }
        }
        Reason::Disk {
            free_bytes,
            required_bytes,
            basis,
            existing_pool_required_bytes,
        } => {
            let free = observed(free_bytes);
            let need = required(required_bytes);
            if basis == FLOOR {
                return format!("Free disk is {free}; the research profile needs {need} free.");
            }
            if basis != NEW {
                return format!(
                    "Free disk is {free}. Starting the existing pool needs {need} free."
                );
            }
            let first = format!("Free disk is {free}. The first pool start needs {need} free");
            if let Some(later) = existing_pool_required_bytes {
                let storage = required(required_bytes - later);
                let reserve = required(later);
                format!(
                    "{first} ({storage} for the VM's disks plus a {reserve} reserve), and later starts with the VM in place need {reserve}."
                )
            } else {
                format!("{first}.")
            }
        }
    }
}
fn remedy(reasons: &[Reason]) -> String {
    if reasons.contains(&Reason::Host) {
        return "Switch this project to the Compose engine".into();
    }
    let mut steps = Vec::new();
    if reasons.iter().any(|r| matches!(r, Reason::Disk { .. })) {
        steps.push("free disk space");
    }
    if reasons.iter().any(|r| {
        matches!(
            r,
            Reason::Memory { .. } | Reason::MemoryPressure { .. } | Reason::Swap
        )
    }) {
        steps.push("close applications to free memory");
    }
    if reasons
        .iter()
        .any(|r| matches!(r, Reason::Load | Reason::Thermal))
    {
        steps.push("let the machine settle");
    }
    let last = steps.pop().expect("at least one refusal");
    let mut text = if steps.is_empty() {
        last.to_owned()
    } else {
        format!("{} and {last}", steps.join(", "))
    };
    text[..1].make_ascii_uppercase();
    text
}
pub(crate) fn explanation(diagnostic: &AdmissionDiagnostic) -> String {
    let reasons = &diagnostic.reasons;
    let why = reasons
        .iter()
        .copied()
        .map(sentence)
        .collect::<Vec<_>>()
        .join(" ");
    format!("{why} {}", remedy(reasons))
}
#[cfg(test)]
mod tests;
