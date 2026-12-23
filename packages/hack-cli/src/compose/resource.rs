//! Launch and inventory must agree on the exact Docker identity that a
//! receipt describes. Inspect only metadata, never commands or environment.
use hack_runtime_core::Hex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::ffi::CString;

pub(super) const CONTAINER: &str = r#"{"id":{{json .Id}},"name":{{json .Name}},"image":{{json .Image}},"state":{{json .State.Status}},"labels":{{json .Config.Labels}},"mounts":{{json .Mounts}},"ports":{{json .NetworkSettings.Ports}},"networks":{{json .NetworkSettings.Networks}}}"#;
pub(super) const VOLUME: &str = r#"{"id":{{json .Name}},"created":{{json .CreatedAt}},"driver":{{json .Driver}},"scope":{{json .Scope}},"options":{{json .Options}},"labels":{{json .Labels}}}"#;
pub(super) const PROJECT: &str = "com.docker.compose.project";
pub(super) const LOGICAL: &str = "com.docker.compose.volume";
pub(super) const SERVICE: &str = "com.docker.compose.service";
pub(super) const WORKING_DIR: &str = "com.docker.compose.project.working_dir";

pub(super) fn container_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
pub(super) fn name(id: &str) -> bool {
    (1..=255).contains(&id.len())
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}
pub(super) fn digest(fields: &impl serde::Serialize) -> Option<String> {
    Some(format!(
        "{:x}",
        Hex(Sha256::digest(serde_json::to_vec(fields).ok()?))
    ))
}
pub(super) fn filename(daemon: &str, kind: &str, id: &str) -> Option<CString> {
    CString::new(format!("{}.json", digest(&[daemon, kind, id])?)).ok()
}
pub(super) fn fingerprint(kind: &str, row: &Value) -> Option<String> {
    fn text(v: &Value) -> Option<&str> {
        v.as_str().filter(|s| !s.is_empty())
    }
    let id = row["id"].as_str()?;
    let labels = &row["labels"];
    let project = labels[PROJECT].as_str().filter(|s| !s.is_empty())?;
    match kind {
        "container" if container_id(id) => {
            let dir = text(&labels[WORKING_DIR])?;
            let service = text(&labels[SERVICE])?;
            digest(&[id, project, dir, service])
        }
        "volume" if name(id) => {
            let logical = text(&labels[LOGICAL])?;
            let created = text(&row["created"])?;
            let options = row.get("options")?;
            if id != format!("{project}_{logical}")
                || row["driver"] != "local"
                || row["scope"] != "local"
                || !(options.is_null() || options.as_object().is_some_and(|o| o.is_empty()))
            {
                return None;
            }
            digest(&[id, project, logical, created])
        }
        _ => None,
    }
}
