//! Pure image admission. Values outside the public printable grammar are
//! omitted, and no credential is read or sent to a registry.
use super::*;
use hack_runtime_core::provider::{image_policy::ImagePolicy, registry_image};
use std::collections::{BTreeMap, BTreeSet};

const REFERENCE: &str = "native_image_reference";
const INVALID: &str = "is not an image reference the native engine accepts; use name:tag, registry-host/name:tag, name@sha256:<digest> or a sha256:<image ID>";
const NOT_PULLABLE: &str = "is not an image reference the native engine can pull; use name:tag, registry-host/name:tag, name@sha256:<digest> or a sha256:<image ID> (a local registry needs HACK_NATIVE_LOCAL_REGISTRIES)";

#[derive(Serialize, Debug)]
pub(super) struct Refusal<'a> {
    workloads: Vec<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reference: Option<&'a str>,
    pub(super) code: &'static str,
    reason: &'static str,
}

fn policy() -> Option<ImagePolicy> {
    let args = flags()?;
    ImagePolicy::from_flags(&args.iter().map(String::as_str).collect::<Vec<_>>()).ok()
}

pub(crate) fn flags() -> Option<Vec<String>> {
    let mut args = vec![];
    for (key, flag) in [
        ("HACK_NATIVE_IMAGE_BUDGET_MIB", "--image-budget-mib"),
        ("HACK_NATIVE_IMAGE_CACHE_MIB", "--image-cache-mib"),
        (
            "HACK_NATIVE_IMAGE_TAG_TTL_SECONDS",
            "--image-tag-ttl-seconds",
        ),
        ("DOCKER_CONFIG", "--docker-config"),
    ] {
        let raw = settings::var(key)?;
        let value = settings::trim(&raw).to_owned();
        if (key == "DOCKER_CONFIG" && value.len() > 1024)
            || (key.ends_with("_MIB") && value.len() > 8)
        {
            return None;
        }
        if !value.is_empty() {
            args.extend([flag.to_owned(), value]);
        }
    }
    let local = settings::var("HACK_NATIVE_LOCAL_REGISTRIES")?;
    for entry in local
        .split(',')
        .map(settings::trim)
        .filter(|v| !v.is_empty())
    {
        args.extend(["--allow-local-registry".to_owned(), entry.to_owned()]);
    }
    Some(args)
}

/// Pure acquisition plan. Content IDs have no lookup and cannot be retagged.
#[derive(PartialEq, Eq, Serialize)]
pub(crate) struct Acquisitions {
    pub(crate) flags: Vec<String>,
    pub(crate) references: BTreeMap<String, String>,
}
pub(crate) fn acquisitions(plan: &Plan) -> Option<Acquisitions> {
    if !inspect(plan, false).is_empty() {
        return None;
    }
    let mut references = BTreeMap::new();
    let mut flags = Vec::new();
    for workload in plan.services.values().chain(plan.jobs.values()) {
        let image = workload.image.as_deref()?;
        if content_id(image) || references.contains_key(image) {
            continue;
        }
        if references.is_empty() {
            flags = self::flags()?;
        }
        let policy =
            ImagePolicy::from_flags(&flags.iter().map(String::as_str).collect::<Vec<_>>()).ok()?;
        let entry = registry_image::admit(image, &policy).ok()?;
        references.insert(image.to_owned(), entry.reference);
    }
    Some(Acquisitions { flags, references })
}

pub(crate) fn content_id(image: &str) -> bool {
    image.strip_prefix("sha256:").is_some_and(|digest| {
        digest.len() == 64
            && digest
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    })
}

fn valid_name(image: &str) -> bool {
    !image.starts_with("sha256:")
        && (1..=512).contains(&image.len())
        && image
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:/@-".contains(&b))
}

pub(super) fn inspect(plan: &Plan, admit: bool) -> Vec<Refusal<'_>> {
    let mut refused = vec![];
    let mut policies = vec![];
    let mut images: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (name, service) in plan.services.iter().chain(plan.jobs.iter()) {
        if let Some(image) = &service.image {
            if service.pull_policy.is_some() {
                policies.push(name.as_str());
            }
            if !content_id(image) {
                images.entry(image).or_default().push(name);
            }
        }
    }
    if !policies.is_empty() {
        policies.sort_unstable();
        refused.push(Refusal{workloads:policies,reference:None,code:"native_image_pull_policy",
            reason:"has a pull_policy, which the native engine does not apply; remove the field (a missing image is pulled, a present one is used as it is)"});
    }
    for (&reference, workloads) in &mut images {
        workloads.sort_unstable();
        if !valid_name(reference) {
            let visible = (1..=128).contains(&reference.len())
                && reference.bytes().all(|b| b.is_ascii_graphic());
            refused.push(Refusal {
                workloads: workloads.clone(),
                reference: visible.then_some(reference),
                code: REFERENCE,
                reason: INVALID,
            });
        }
    }
    images.retain(|name, _| valid_name(name));
    if images.len() > 256 {
        let names = images.values().flatten().copied().collect::<BTreeSet<_>>();
        refused.push(Refusal{workloads:names.into_iter().take(8).collect(),reference:None,code:"native_image_reference_limit",reason:"are among more than 256 distinct image references, the most one native-format project may resolve"});
    }
    // Invalid machine settings are not findings about an authored document.
    if admit
        && refused.is_empty()
        && let Some(policy) = policy()
    {
        for (reference, workloads) in images {
            if let Err(e) = registry_image::admit(reference, &policy)
                && e.code == "registry_image"
            {
                refused.push(Refusal {
                    workloads,
                    reference: Some(reference),
                    code: REFERENCE,
                    reason: NOT_PULLABLE,
                });
            }
        }
    }
    refused
}

pub(super) fn sentences(images: &[Refusal<'_>]) -> Vec<String> {
    let mut lines = vec![];
    for refusal in images {
        let one = refusal.workloads.len() == 1;
        let subject = if one { "Service" } else { "Services" };
        let image = match refusal.reference {
            Some(r) => format!("image {r}"),
            None if one => "its image".to_owned(),
            None => "the image of each".to_owned(),
        };
        lines.push(format!(
            "{subject} {}: {image} {} ({}).",
            refusal.workloads.join(", "),
            refusal.reason,
            refusal.code
        ));
    }
    lines
}

pub(super) fn message(images: &[Refusal<'_>]) -> String {
    let mut lines = sentences(images);
    if let Some(first) = images.first() {
        lines.push(format!(
            "hack up refuses this project with E_NATIVE_PROJECT_UNSUPPORTED ({}).",
            first.code
        ));
    }
    lines.join("\n")
}
