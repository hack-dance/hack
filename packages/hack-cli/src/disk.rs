//! Native disk usage uses the very same bounded, inode-aware runtime scan as
//! hack-native. It never opens a VM, a credentials store or a file for writing.
use crate::output;
use hack_runtime_core::{Candidate, provider::storage_usage};
use serde::Serialize;
use std::{io, path::Path, process::ExitCode};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Category {
    label: &'static str,
    allocated_bytes: u64,
    logical_bytes: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Report {
    scope: &'static str,
    pub(crate) complete: bool,
    allocated_bytes: u64,
    logical_bytes: u64,
    reclaimable_bytes: Option<u64>,
    categories: Vec<Category>,
}

fn measure(c: &Candidate) -> Option<Report> {
    let report = storage_usage::inspect_args(c, &[]).ok()?;
    let (allocated_bytes, logical_bytes) = report.file_bytes();
    // Match the safe integer range on the JSON boundary.
    if allocated_bytes.max(logical_bytes) > (1 << 53) - 1 {
        return None;
    }
    let categories = [
        ("directory/artifacts", "Artifacts"),
        ("directory/run", "Runtime state and VM disks"),
        ("directory/setup", "Setup"),
        ("shared_hardlinks", "Shared hard links"),
    ]
    .into_iter()
    .filter_map(|(key, label)| {
        let (allocated_bytes, logical_bytes) = report.category_file_bytes(key)?;
        Some(Category {
            label,
            allocated_bytes,
            logical_bytes,
        })
    })
    .collect();
    Some(Report {
        scope: "native-home-host-files",
        complete: report.is_complete(),
        allocated_bytes,
        logical_bytes,
        reclaimable_bytes: None,
        categories,
    })
}

pub(crate) fn bytes(value: u64) -> String {
    for (unit, power) in [("GiB", 30), ("MiB", 20), ("KiB", 10)] {
        let divisor = 1u128 << power;
        if u128::from(value) >= divisor {
            let tenths = (u128::from(value) * 10 + divisor / 2) / divisor;
            let rest = tenths % 10;
            return if rest == 0 {
                format!("{} {unit}", tenths / 10)
            } else {
                format!("{}.{rest} {unit}", tenths / 10)
            };
        }
    }
    format!("{value} B")
}

fn show(report: Report, json: bool) -> io::Result<ExitCode> {
    if json {
        output::result(report)?;
    } else {
        let line = |label: &str, a, l| {
            output::text(&format!(
                "{label} · {} allocated · {} logical",
                bytes(a),
                bytes(l)
            ))
        };
        line(
            "Native home total",
            report.allocated_bytes,
            report.logical_bytes,
        )?;
        for c in report.categories {
            line(c.label, c.allocated_bytes, c.logical_bytes)?;
        }
        if !report.complete {
            output::text("Disk usage scan was incomplete.")?;
        }
        output::text("Reclaimable bytes: unknown")?;
    }
    Ok(ExitCode::SUCCESS)
}

impl Report {
    pub(crate) fn detail(&self) -> String {
        format!(
            "{} allocated · {} logical{}",
            bytes(self.allocated_bytes),
            bytes(self.logical_bytes),
            if self.complete {
                ""
            } else {
                " · incomplete scan"
            }
        )
    }
}

pub fn run(home: &Path, json: bool) -> Option<io::Result<ExitCode>> {
    inspect(home, json, |report| show(report, json))
}

pub(crate) fn inspect(
    home: &Path,
    json: bool,
    emit: impl FnOnce(Report) -> io::Result<ExitCode>,
) -> Option<io::Result<ExitCode>> {
    // Report the same fixed, value-free error as the selected runtime.
    // An audit must never provision or repair a missing home.
    let candidate = match Candidate::discover_installed(home) {
        Ok(candidate) => candidate,
        Err(error) => return Some(output::closed(json, &crate::native::failed(error))),
    };
    Some(match measure(&candidate) {
        Some(report) => emit(report),
        None => output::failure(
            json,
            "E_UNEXPECTED",
            "Cannot safely inspect native disk usage.",
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn byte_labels_match_the_public_output_including_half_tenths() {
        for (n, s) in [
            (12, "12 B"),
            (1024, "1 KiB"),
            (1280, "1.3 KiB"),
            (3 << 20, "3 MiB"),
            (7 << 29, "3.5 GiB"),
        ] {
            assert_eq!(bytes(n), s);
        }
    }
}
