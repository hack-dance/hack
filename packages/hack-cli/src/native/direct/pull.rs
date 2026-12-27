//! Refresh registry images in the host cache used by the project VM. No
//! enrollment or guest image load is part of a pull.
use super::{
    Client, Invocation, Store, Task, config::images, definition::Definition, interrupted_exit,
    output, prepare, runtime_command, submit::Start,
};
use crate::{inputs::absent, settings};
use hack_runtime_core::provider::{
    direct_vmm::host::{direct_platform, guest_platform},
    image_platform::ImagePlatform,
    image_policy::ImagePolicy,
    image_reference::{ImageReference, NamedReference, normalize},
    registry_image,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, io, process::ExitCode, time::Duration};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Tag {
    reference: String,
    registry: String,
    source_digest: String,
    resolved_at_unix_seconds: u64,
    source: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Image {
    pinned_reference: String,
    image_id: String,
    archive_sha256: String,
    archive_reused: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    tag_resolution: Option<Tag>,
    phase: String,
    platform: ImagePlatform,
}

impl Image {
    fn verified(&self, request: &NamedReference, guest: ImagePlatform) -> bool {
        if self.phase != "archive-verified"
            || self.platform != guest
            || !images::content_id(&self.image_id)
            || !images::content_id(&format!("sha256:{}", self.archive_sha256))
        {
            return false;
        }
        let digest = match (&request.digest, &self.tag_resolution) {
            (Some(digest), None) => digest,
            (None, Some(tag))
                if tag.source == "registry"
                    && tag.reference == request.canonical()
                    && tag.registry == request.domain
                    && images::content_id(&tag.source_digest) =>
            {
                &tag.source_digest
            }
            _ => return false,
        };
        self.pinned_reference == format!("{}/{}@{digest}", request.domain, request.path)
    }
}

pub(super) fn references(
    project: &super::Project,
    review: &super::review::Review,
    flags: &[String],
) -> Option<Vec<NamedReference>> {
    let policy =
        ImagePolicy::from_flags(&flags.iter().map(String::as_str).collect::<Vec<_>>()).ok()?;
    let mut references = Vec::new();
    let mut seen = BTreeSet::new();
    let mut add = |raw: &str| {
        let admitted = registry_image::admit(raw, &policy).ok()?;
        let ImageReference::Named(mut image) = normalize(&admitted.reference).ok()? else {
            return None;
        };
        if image.digest.is_some() {
            image.tag = None;
        }
        if seen.insert(image.canonical()) {
            references.push(image);
        }
        Some(())
    };
    match &review.input.source {
        super::input::Source::Compose(source) => {
            let doc: serde_yaml_ng::Value = serde_json::from_slice(&source.normalized).ok()?;
            // The static plan uses a non-runnable image for a local build.
            // Never hand that placeholder to the registry. Preserve Compose
            // order for the image pass and then for the Dockerfile pass.
            let mut builds = Vec::new();
            for (name, service) in doc.get("services")?.as_mapping()? {
                let name = name.as_str()?;
                if !review.input.services.contains(name) {
                    continue;
                }
                if service.get("build").is_some()
                    || service
                        .get("platform")
                        .is_some_and(|v| !v.as_str().is_some_and(direct_platform))
                {
                    return None;
                }
                if let Some(build) = source.builds.get(name) {
                    builds.push(build);
                } else {
                    add(service.get("image")?.as_str()?)?;
                }
            }
            if builds.len() != source.builds.len() {
                return None;
            }
            for build in builds {
                for base in build.bases(project)? {
                    add(&base)?;
                }
            }
        }
        #[cfg(direct_authored)]
        super::input::Source::Authored(snapshot) => {
            for name in snapshot.images(project)? {
                add(&name)?;
            }
        }
    }
    // A selected FROM scratch target can legitimately have no bases.
    (!references.is_empty() || review.input.has_builds()).then_some(references)
}

enum Refresh {
    Complete(Vec<Image>),
    RateLimited,
}

// The runtime writes one CandidateError to stderr on exit 2. Only the
// machine codes are public input here. Never render a provider message,
// host, path or arbitrary stderr, even when the reply claims it is safe.
fn rate_limited(output: &std::process::Output) -> bool {
    #[derive(Deserialize)]
    struct Refusal<'a> {
        code: &'a str,
        cause_code: &'a str,
    }
    output.status.code() == Some(2)
        && output.stdout.is_empty()
        && matches!(
            serde_json::from_slice(&output.stderr),
            Ok(Refusal {
                code: "registry_image",
                cause_code: "registry_http_429"
            })
        )
}

fn refresh(
    client: &Client<'_>,
    references: &[NamedReference],
    flags: &[String],
    current: impl Fn() -> Option<()>,
) -> Option<Refresh> {
    let guest = guest_platform().ok()?;
    // The runtime names arm64 its default. An amd64 guest runs amd64 images
    // on its own CPU, so select that archive without a second choice.
    let platform: &[&str] = match guest {
        ImagePlatform::LinuxArm64 => &[],
        ImagePlatform::LinuxAmd64 => &["--emulation", "amd64"],
    };
    let mut results = Vec::new();
    if references.is_empty() {
        current()?;
    }
    for reference in references {
        let mut command = runtime_command(client.binary, client.home, &["runtime"]).ok()?;
        command
            .current_dir(&client.project.root)
            .args(["cache-image", "--reference", &reference.canonical()])
            .args(platform)
            .arg("--json")
            .args(flags);
        current()?;
        let output = Task::capture_bounded(
            &mut command,
            &[],
            client.signal,
            Duration::from_secs(600),
            16 * 1024,
            16 * 1024,
        )
        .ok()?;
        current()?;
        if !output.status.success() {
            return rate_limited(&output).then_some(Refresh::RateLimited);
        }
        let image: Image = serde_json::from_slice(&output.stdout).ok()?;
        if !image.verified(reference, guest) {
            return None;
        }
        results.push(image);
    }
    Some(Refresh::Complete(results))
}

pub(super) fn supported(cmd: &Invocation) -> bool {
    cmd.path == "pull"
        && cmd.only(&[
            "path",
            "project",
            "json",
            "env",
            "profile",
            "no-interactive",
        ])
        && !cmd
            .value("env")
            .is_some_and(|s| settings::trim(s).is_empty())
}

pub(super) fn run(cmd: &Invocation, client: &Client<'_>) -> Option<io::Result<ExitCode>> {
    let project = client.project;
    let Some(definition) = Definition::read(cmd, project) else {
        // An invalid edit cannot erase an existing Direct mapping.
        let store = Store::open(project, client.home, client.branch, false)?;
        store.run()?;
        return Some(failed(cmd));
    };
    if let Some(refusal) = definition.reject_host_inputs(project, cmd) {
        return Some(refusal);
    }
    if definition.legacy().is_some()
        && crate::saved::direct::settle(project, client.branch)
        && !cmd.flag("json")
    {
        output::diagnostic(super::SETTLED);
    }
    let previous = if absent(&project.dir.join(definition.runs())) {
        None
    } else {
        Some(Store::open(project, client.home, client.branch, false)?)
    };
    // A retained Direct project must stay on this backend even if reviewing
    // an edited build definition fails before we can resolve its bases.
    let retained = previous.as_ref().and_then(Store::run).is_some();
    selected_pull(cmd, client, definition, previous).or_else(|| {
        // An alias or selection changed during preflight. A fallback would
        // resolve the caller's arguments again against the new target.
        (retained || (client.validate)().is_none()).then(|| failed(cmd))
    })
}

pub(super) fn failed(cmd: &Invocation) -> io::Result<ExitCode> {
    output::closed(
        cmd.flag("json"),
        "Native pull could not verify the selected images. Check the project files and registry access before retrying.",
    )
}

fn selected_pull(
    cmd: &Invocation,
    client: &Client<'_>,
    definition: Definition,
    previous: Option<Store>,
) -> Option<io::Result<ExitCode>> {
    let project = client.project;
    let local = definition.local_plan(project)?;
    let host_settings = || crate::native::share::pull(&project.root, definition.name());
    host_settings()?;
    let build = if definition.legacy().is_some() {
        prepare::BuildPlan::inspect(cmd, client, None)?
    } else {
        None
    };
    definition.fresh(client, build.as_ref())?;
    host_settings()?;
    prepare::home(client)?;
    let store = match previous {
        Some(store) => store,
        None => Store::open(project, client.home, client.branch, true)?,
    };
    client.check(&store)?;
    let candidate = client.candidate()?;
    let home = crate::native::selected_cli_home()?;
    // A pull selects the requested profile and overlay independently of a
    // running service. It must never change the running project's selectors.
    let mut launch = prepare::launch(
        cmd,
        client,
        definition.name(),
        definition.config(),
        &home,
        None,
        &candidate,
    )?;
    launch.tag_mode = Some("refresh");
    launch.options.purpose = super::review::Purpose::Pull {
        retained_namespace: store.run().map(|run| run.namespace.as_str()),
    };
    let review = launch.review(client)?;
    if review.input.compose().is_some_and(|s| *s.local != local) {
        return Some(failed(cmd));
    }
    let flags = launch.flags()?;
    if let Some(build) = &build
        && build.check(&review).is_none()
    {
        return Some(failed(cmd));
    }
    let Some(selected) = references(project, &review, &flags) else {
        return if review.input.has_builds() || store.run().is_some() {
            Some(failed(cmd))
        } else {
            None
        };
    };
    if store.run().is_none() {
        let mut lock = store.acquire_for(client.signal)?;
        let check = Start {
            launch: &launch,
            client,
            review: &review,
            lock: &lock,
        };
        match check.eligible(&store, &check.proposal(&store, true)?) {
            Some(true) => (),
            Some(false) => return None,
            None => return Some(failed(cmd)),
        }
        lock.release()?;
    }
    // Do not retain the project writer lock during registry I/O. Once the
    // first lookup is attempted, a failure may not transfer or retry.
    let result = refresh(client, &selected, &flags, || {
        client.check(&store)?;
        definition.fresh(client, build.as_ref())?;
        host_settings()?;
        if launch.flags()? != flags
            || launch.review(client)? != review
            || (review.input.has_builds() && references(project, &review, &flags)? != selected)
        {
            return None;
        }
        client.check(&store)?;
        host_settings()
    });
    let json = cmd.flag("json");
    Some(match (interrupted_exit(client.signal), result) {
        (Some(code), _) => Ok(code),
        (None, Some(Refresh::Complete(images))) if json => {
            output::result(serde_json::json!({ "images": images })).map(|()| ExitCode::SUCCESS)
        }
        (None, Some(Refresh::Complete(_))) => Ok(ExitCode::SUCCESS),
        (None, Some(Refresh::RateLimited)) => output::closed(
            json,
            "The registry rate-limited this pull (HTTP 429). Wait before retrying.",
        ),
        (None, None) => failed(cmd),
    })
}
