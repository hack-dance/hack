//! Public advisories only name services, never an image or volume value.
use super::*;
use std::collections::BTreeSet;

const HANDOFF: &str = "native_data_owner_handoff_unqualified";
const MUTABLE: &str = "native_retained_data_mutable_image";

fn data(mount: &Value, volumes: &Value, caches: &BTreeSet<&str>) -> bool {
    let source = if let Some(spec) = mount.as_str() {
        let Some((name, _)) = spec.split_once(':') else {
            return spec.starts_with('/');
        };
        name
    } else {
        if mount.get("type").is_some() && mount["type"] != "volume" {
            return false;
        }
        let Some(value) = mount.get("source") else {
            return mount.get("volume").is_none() && mount["target"].is_string();
        };
        let Some(name) = value.as_str().filter(|_| mount["type"] == "volume") else {
            return false;
        };
        name
    };
    !source.is_empty()
        && !source.starts_with(['.', '~'])
        && !source.contains(['/', '$'])
        && volumes.get(source).is_some()
        && !caches.contains(source)
}

fn mutable(image: &Value) -> bool {
    let Some(image) = image.as_str() else {
        return false;
    };
    !image.is_empty()
        && !image.starts_with("sha256:")
        && !image.contains(['$', '@'])
        && image
            .rsplit('/')
            .next()
            .is_some_and(|name| name.rsplit_once(':').is_none_or(|(_, tag)| tag == "latest"))
}
fn capabilities(list: &Value) -> Option<BTreeSet<String>> {
    if list.is_null() {
        return Some(BTreeSet::new());
    }
    list.as_array()?
        .iter()
        .map(|name| {
            let upper = settings::trim(name.as_str()?).to_ascii_uppercase();
            Some(upper.strip_prefix("CAP_").unwrap_or(&upper).to_owned())
        })
        .collect()
}
fn handoff(service: &Value) -> bool {
    let user = &service["user"];
    if !service["entrypoint"].is_null()
        || user.is_number()
        || user.as_str().is_some_and(|u| !settings::trim(u).is_empty())
    {
        return false;
    }
    let (Some(drop), Some(add)) = (
        capabilities(&service["cap_drop"]),
        capabilities(&service["cap_add"]),
    ) else {
        return true;
    };
    ["CHOWN", "DAC_OVERRIDE", "FOWNER", "SETGID", "SETUID"]
        .iter()
        .any(|&c| (drop.contains("ALL") || drop.contains(c)) && !add.contains(c))
}

pub(super) fn observe(audit: &mut Audit, doc: &Value) {
    let start = Instant::now();
    let services = doc["services"].as_object().expect("validated services");
    let caches = services
        .values()
        .filter_map(|s| label(&s["labels"], "hack.dependencies.cache-volume"))
        .collect::<BTreeSet<_>>();
    let mut owners = vec![];
    let mut tags = vec![];
    for (name, service) in services {
        if service.get("build").is_some()
            || !service["volumes"]
                .as_array()
                .is_some_and(|mounts| mounts.iter().any(|m| data(m, &doc["volumes"], &caches)))
        {
            continue;
        }
        if handoff(service) {
            owners.push(name.as_str());
        }
        if mutable(&service["image"]) {
            tags.push(name.as_str());
        }
    }
    let mut lines = vec![];
    let mut advisories = vec![];
    for (code, mut list, advice) in [
        (
            HANDOFF,
            owners,
            "retained data volume with no explicit user: while cap_drop removes CHOWN, DAC_OVERRIDE, FOWNER, SETUID or SETGID (or ALL). An image entrypoint that starts as root and hands the data directory to another user then fails; set user: to the image's numeric data UID:GID, or keep those capabilities",
        ),
        (
            MUTABLE,
            tags,
            "retained data volume on an image tag that can change (latest or no tag). Retained data restores only with the same image, so pin a digest (image@sha256:...) or a fixed version tag",
        ),
    ] {
        if !list.is_empty() {
            list.sort_unstable();
            lines.push(format!("{code} ({}): {advice}", list.join(", ")));
            advisories.push(json!({"code":code,"services":list}));
        }
    }
    let (status, msg) = if lines.is_empty() {
        ("ok","No data-service advisories; native up still reviews images and volumes when it starts.".into())
    } else {
        ("warn", format!("{}.", lines.join(". ")))
    };
    audit.record("native data services", start, status, msg)["nativeData"] =
        json!({"advisories":advisories});
}
