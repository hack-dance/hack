//! Exercise the CLI's real plan and wire contract against the paired runtime
//! library. Check and enroll use its real filesystem ownership logic but
//! never resolve a VM, pull images or claim any listening ports.
use super::super::{Request, Scope};
use super::*;
use crate::saved::direct::tests::{fixture, sample};
use hack_runtime_core::provider::{direct_project, direct_vmm};

#[path = "../../../../tests/common/direct_examples.rs"]
mod examples;
use examples::{MULTI, WEB};

enum Example {
    /// Registry images only, with a published port and no shares.
    Images,
    Web,
    Prebuilt,
    Local,
}
fn project_case(case: Example) {
    let images = matches!(case, Example::Prebuilt | Example::Local);
    let source = if images { MULTI } else { WEB };
    let (_base, project, home) = fixture();
    if matches!(case, Example::Images) {
        examples::images_only(&project.root);
    } else {
        examples::copy(source, &project.root, images);
    }
    if images {
        assert_eq!(super::super::input::supported(&project), Some(false));
        assert!(!project.dir.join(".internal/native-runs").exists());
        if matches!(case, Example::Prebuilt) {
            examples::use_prebuilt_api(&project.root);
        }
    }

    let local = matches!(case, Example::Local);
    assert_eq!(super::super::input::supported(&project), Some(!local));
    let compose = super::super::Compose::read(&project, &project.root).unwrap();
    let candidate = Candidate::discover_installed(&home).unwrap();
    let store = Store::open(&project, &home, None, true).unwrap();
    let lock = store.acquire().unwrap();
    let options = Options {
        purpose: super::super::review::Purpose::Launch,
        project: &project,
        settings_home: home.parent().unwrap(),
        name: &compose.name,
        branch: None,
        overlay: None,
        profiles: None,
        https: None,
        metadata: true,
    };
    let signal = std::sync::atomic::AtomicUsize::new(0);
    let reviewed = options
        .review(&candidate, &signal)
        .expect("existing project should admit a public plan");
    let expected = match case {
        Example::Images => 2,
        Example::Web => 3,
        Example::Prebuilt | Example::Local => 6,
    };
    assert_eq!(reviewed.input.services.len(), expected);
    let mut run = sample(&store);
    run.plan_id = reviewed.id.clone();
    let doc = Document::publish(&home, &reviewed).unwrap();
    let name = doc.dir.path().join("compose.json");
    let mut call = Request {
        scope: Scope {
            project: &project.root,
            namespace: &reviewed.namespace,
            branch: None,
            owner: &run.owner,
            run: &run.run,
        },
        boot: None,
        timeout_ms: 30_000,
        details: Payload {
            input: Input::new(&name, &reviewed, true).unwrap(),
        },
    };
    if local {
        let builds = call.details.input.builds.take().expect("selected build");
        assert_eq!(builds.keys().collect::<Vec<_>>(), ["api"]);
        // A clean, offline home lacks the pinned worker archive. An old
        // runtime must be able to decode and reject this same probe too.
        let mut bytes = serde_json::to_vec(&call).unwrap();
        let request = direct_project::Request::read(&bytes[..], "check").unwrap();
        bytes.fill(0);
        let reply = direct_project::dispatch(
            &candidate,
            "check",
            &request,
            &reviewed.input.compose().unwrap().normalized,
            &ImagePolicy::from_flags(&[]).unwrap(),
        )
        .expect("pure builder probe");
        let BuildProbe {
            eligible,
            oci_builds,
        } = serde_json::from_value(reply).unwrap();
        assert!(!eligible && !oci_builds);
        assert!(store.run().is_none());
        assert!(!home.join(".hack-local/pool").exists());
        doc.check().unwrap();
        return;
    }
    assert!(call.details.input.builds.is_none());
    call.timeout_ms = 600_000;
    let mut bytes = serde_json::to_vec(&call).unwrap();
    assert!(direct_project::Request::read(&bytes[..], "up").is_ok());
    assert!(direct_project::Request::read(&bytes[..], "restart").is_err());
    assert!(direct_project::Request::read(&bytes[..], "check").is_err());
    bytes.fill(0);
    call.timeout_ms = 30_000;
    let mut bytes = serde_json::to_vec(&call).unwrap();
    let request = direct_project::Request::read(&bytes[..], "check").unwrap();
    bytes.fill(0);
    let policy = ImagePolicy::from_flags(&[]).unwrap();
    let dispatch = |action: &str| {
        direct_project::dispatch(
            &candidate,
            action,
            &request,
            &reviewed.input.compose().unwrap().normalized,
            &policy,
        )
    };
    // Shares are qualified only where the pool also runs. Elsewhere the real
    // dispatcher must refuse this project before it records any ownership.
    let guest = direct_vmm::host::guest_platform().is_ok();
    let admitted = guest && (matches!(case, Example::Images) || super::super::host::pool());
    assert_eq!(
        dispatch("check").expect("runtime eligibility")["eligible"],
        admitted
    );
    if !admitted {
        assert!(dispatch("enroll").is_err());
        assert!(!home.join(".hack-local/direct").exists());
        return;
    }
    assert_eq!(
        dispatch("enroll").expect("new enrollment")["enrolled"],
        true
    );
    assert!(
        dispatch("check").is_err(),
        "existing data must not be reclassified as new"
    );
    assert_eq!(
        dispatch("enroll").expect("same reservation")["enrolled"],
        true
    );
    lock.check().unwrap();
    doc.check().unwrap();
    assert!(!home.join(".hack-local/pool").exists());
}

#[test]
fn runtime_enrolls_registry_images_without_shares_on_every_direct_host() {
    project_case(Example::Images);
}
#[test]
fn runtime_accepts_the_unmodified_web_postgres_example() {
    project_case(Example::Web);
}
#[test]
fn runtime_accepts_six_image_services_without_a_dockerfile_build() {
    project_case(Example::Prebuilt);
}

#[test]
fn runtime_receives_a_pure_probe_for_the_original_six_service_fixture() {
    project_case(Example::Local);
}
