//! Diagnose source selection using the same metadata-only inventory as startup.
mod ignores;
use super::*;
use serde::{Deserialize, Serialize};
use std::time::Duration;

const MIB: u64 = 1024 * 1024;
const MAX_SAFE: u64 = (1 << 53) - 1;
const FAILED: &str = "Native source size could not be measured, so native up refuses before startup when a service bind-mounts project source or declares a dependency cache. ";
const INVALID: &str = "E_UNEXPECTED: Native source size check returned an invalid receipt; no runtime, image or build work was started.";

#[derive(Deserialize, Serialize)]
struct Size {
    path: String,
    bytes: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(serialize = "camelCase"))]
struct Receipt {
    #[serde(skip_serializing)]
    schema_version: u64,
    #[serde(skip_serializing)]
    kind: String,
    total_bytes: u64,
    file_count: u64,
    limit_bytes: u64,
    maximum_limit_bytes: u64,
    limit_origin: String,
    within_limit: bool,
    largest_files: Vec<Size>,
    largest_directories: Vec<Size>,
}

fn sizes_ok(items: &[Size]) -> bool {
    items.len() <= 5
        && items.iter().all(|s| {
            s.bytes <= MAX_SAFE
                && !s.path.is_empty()
                && s.path.encode_utf16().count() <= 4096
                && !s.path.starts_with('/')
                && !s.path.bytes().any(|b| b.is_ascii_control())
        })
}

fn quantity(bytes: u64) -> String {
    for (factor, unit) in [(1024 * MIB, "GiB"), (MIB, "MiB"), (1024, "KiB")] {
        if bytes >= factor {
            // Round exact half tenths upwards, as Number.toFixed(1) does.
            let n = (10 * bytes + factor / 2) / factor;
            return if n.is_multiple_of(10) {
                format!("{} {unit}", n / 10)
            } else {
                format!("{}.{} {unit}", n / 10, n % 10)
            };
        }
    }
    format!("{bytes} B")
}

impl Receipt {
    fn parse(raw: Value) -> Option<Self> {
        let s: Self = serde_json::from_value(raw).ok()?;
        (s.schema_version == 1
            && s.kind == "native_source_size"
            && s.total_bytes <= MAX_SAFE
            && s.file_count <= MAX_SAFE
            && (1..=s.maximum_limit_bytes).contains(&s.limit_bytes)
            && s.maximum_limit_bytes <= MAX_SAFE
            && matches!(s.limit_origin.as_str(), "project" | "default")
            && s.within_limit == (s.total_bytes <= s.limit_bytes)
            && sizes_ok(&s.largest_files)
            && sizes_ok(&s.largest_directories))
        .then_some(s)
    }

    fn message(&self) -> String {
        let origin = if self.limit_origin == "project" {
            "native.sourceLimitMiB in the project file (.hack/hack.project.json or .hack/hack.config.json)"
        } else {
            "default"
        };
        let mut detail = format!(
            "Selected (non-ignored) source is {} in {} files; the native source limit is {} ({origin}).",
            quantity(self.total_bytes),
            self.file_count,
            quantity(self.limit_bytes)
        );
        if self.within_limit {
            return detail;
        }
        detail.push_str(" Native up and restart refuse source over the limit when a service bind-mounts project source or declares a dependency cache; image-only projects are not limited.");
        for (label, items) in [
            ("directories", &self.largest_directories),
            ("files", &self.largest_files),
        ] {
            if !items.is_empty() {
                let paths = items
                    .iter()
                    .map(|item| format!("{} ({})", item.path, quantity(item.bytes)))
                    .collect::<Vec<_>>()
                    .join(", ");
                detail.push_str(&format!(" Largest {label}: {paths}."));
            }
        }
        detail.push_str(" Exclude paths the containers do not need in the project's .gitignore or .ignore file (for example a line such as `assets/video/`)");
        if self.limit_bytes < self.maximum_limit_bytes {
            detail.push_str(&format!(" or raise native.sourceLimitMiB in the project file (.hack/hack.project.json or .hack/hack.config.json) (maximum {})",self.maximum_limit_bytes as f64/MIB as f64));
        }
        detail.push('.');
        detail
    }
}

pub(super) fn observe(audit: &mut Audit, runtime: &Runtime<'_>, root: &Path, pool: &Value) {
    let start = Instant::now();
    let warnings = ignores::inspect(pool, root);
    let mut status = "warn";
    let mut source = None;
    let mut detail = if runtime
        .home
        .symlink_metadata()
        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
    {
        "The native runtime is not set up yet, so native source size was not measured. Run hack native setup, then hack doctor again.".to_owned()
    } else {
        let result = root.to_str().and_then(|path| {
            runtime.read(
                &["project", "source-size", "--project", path, "--json"],
                Some(&runtime.home),
                Duration::from_secs(20),
            )
        });
        match result {
            None => format!("{FAILED}Values omitted."),
            Some(value) => match Receipt::parse(value) {
                None => format!("{FAILED}{INVALID}"),
                Some(size) => {
                    if size.within_limit && warnings.is_empty() {
                        status = "ok";
                    }
                    let msg = size.message();
                    source = Some(size);
                    msg
                }
            },
        }
    };
    for warning in warnings {
        detail.push(' ');
        detail.push_str(&warning);
    }
    let row = audit.record("native source size", start, status, detail);
    if let Some(size) = source {
        row["nativeSource"] = json!(size);
    }
}
