//! What a Direct VM on Linux refuses, from the project's files alone. There
//! is no pool to fall back to, so a feature that only the pool runs is a
//! refusal here. The runtime reviews every other service option at start.
use super::*;
use crate::{
    doctor::preflight::{self, Refusal},
    native::{direct::host::admits_settings, https, preflight::admits_build},
};
use hack_runtime_core::provider::direct_vmm::host::direct_platform;
use std::{collections::BTreeSet, env};

const SHOWN: usize = 8;
const FOREIGN: &str = "foreign_platform";
const BUILD: &str = "unsupported_build";
/// Every platform that the runtime's project format can declare.
const PLATFORMS: [&str; 3] = ["linux/arm64", "linux/arm64/v8", "linux/amd64"];
const REST: &str =
    "hack up checks every other option and refuses an unsupported project before it starts a VM.";

/// The feature names that the shared-pool audit already publishes.
const FEATURES: [&str; 4] = ["external_network", "external_volume", BUILD, FOREIGN];

/// Whether the service starts only with a profile. The shell, .env and managed
/// layers can all select profiles, so doctor does not guess which are active.
fn optional(service: &Value) -> bool {
    service["profiles"]
        .as_array()
        .is_some_and(|p| !p.is_empty())
}

/// One refusal, and whether it holds while the service's profile is inactive.
type Rule = (&'static str, &'static str, bool);

/// The runtime validates each declaration. The limits of a Direct VM on Linux
/// apply only to a service that starts.
fn rules(project: &Project, service: &Value) -> Vec<Rule> {
    let filled = |key: &str| match &service[key] {
        Value::Array(list) => !list.is_empty(),
        Value::Object(map) => !map.is_empty(),
        value => !value.is_null(),
    };
    let mut found = Vec::new();
    match &service["platform"] {
        Value::Null => (),
        Value::String(name) if direct_platform(name) => (),
        Value::String(name) if PLATFORMS.contains(&name.as_str()) => found.push((
            FOREIGN,
            "The service asks for a platform that this host's Direct VM does not run.",
            false,
        )),
        _ => found.push((
            FOREIGN,
            "The service's platform is not one that Native accepts.",
            true,
        )),
    }
    if service.get("build").is_some() {
        found.push(if admits_build(project, service) {
            ("basic_build", "The service builds an image.", false)
        } else {
            (
                BUILD,
                "The service's build is not in a form that Native accepts, or its Dockerfile is missing.",
                true,
            )
        });
    }
    if filled("volumes") {
        found.push((
            "service_volumes",
            "The service mounts a volume or a project directory.",
            false,
        ));
    }
    if filled("extra_hosts") {
        found.push(("extra_hosts", "The service declares extra_hosts.", false));
    }
    found
}

fn routed(service: &Value) -> bool {
    ["caddy", "caddy.reverse_proxy"]
        .iter()
        .any(|key| label(&service["labels"], key).is_some())
}

impl Check<'_> {
    /// Each needs the shared pool or the macOS HTTPS owner.
    fn host_features(&self, home: Option<&Path>) -> Vec<Refusal> {
        let mut found = Vec::new();
        let mut add = |code, message: &str| {
            found.push(Refusal {
                code,
                service: None,
                message: message.into(),
            })
        };
        if !crate::inputs::absent(&self.project.dir.join("native"))
            || [
                "HACK_NATIVE_ADAPTATION",
                "HACK_NATIVE_DEPENDENCIES",
                "HACK_NATIVE_INTERNAL_HOSTS",
            ]
            .iter()
            .any(|key| env::var_os(key).is_some())
        {
            add(
                "native_adaptation",
                "The project uses .hack/native or a HACK_NATIVE_ADAPTATION, HACK_NATIVE_DEPENDENCIES or HACK_NATIVE_INTERNAL_HOSTS setting.",
            );
        }
        let Some(home) = home else {
            return found;
        };
        let root = &self.project.root;
        // An unusable home is already an error in the setup check.
        let Some(routes) = https::select(root, Some(&self.name), || Some(home.into())) else {
            return found;
        };
        if !matches!(routes, https::Https::Absent) {
            add(
                "native_https",
                "Hack's HTTPS routes are configured for this project, or their settings are not valid.",
            );
        }
        if !admits_settings(root, &self.name, home) {
            add(
                "native_settings",
                "A native setting is invalid or requires the shared pool. Check allowed hosts, host dependencies and cloud credentials.",
            );
        }
        found
    }

    /// Project-wide rules from the static overview, for a project whose
    /// environment inputs stopped the shared file checks.
    fn shared_features(&self) -> impl Iterator<Item = Refusal> {
        [
            (
                self.info.external,
                "external_network",
                "The Compose file uses an external network.",
            ),
            (
                self.info.volume,
                "external_volume",
                "The Compose file uses an external volume.",
            ),
        ]
        .into_iter()
        .filter(|(present, ..)| *present)
        .map(|(_, code, message)| Refusal {
            code,
            service: None,
            message: message.into(),
        })
    }
}

fn describe(items: &[Refusal]) -> String {
    let mut text = items
        .iter()
        .take(SHOWN)
        .map(|item| match &item.service {
            Some(name) => format!("service {name}: {}", item.message),
            None => item.message.clone(),
        })
        .collect::<Vec<_>>()
        .join(" ");
    if items.len() > SHOWN {
        text.push_str(&format!(" (+{} more)", items.len() - SHOWN));
    }
    text
}

pub(in crate::doctor::machine) fn review(
    audit: &mut Audit,
    project: &Project,
    check: Option<&Check<'_>>,
    home: Option<&Path>,
) {
    const ID: &str = "compose backend features";
    let start = Instant::now();
    // Private or external inputs can stop the shared file checks. The rules
    // below still apply, but the review is then incomplete.
    let shared = preflight::refusals(project);
    let complete = check.is_some() && shared.is_some();
    let (mut always, mut unnamed) = shared.unwrap_or_default();
    // These describe the pool. The rules below replace them when the project
    // can be read, and otherwise the review only says that it is incomplete.
    always.retain(|item| {
        !matches!(
            item.code,
            FOREIGN | BUILD | "unsupported_build_form" | "extra_hosts_without_dependencies"
        )
    });
    let mut profiled = Vec::new();
    let mut routes = 0;
    if let Some(check) = check {
        let services = check.doc["services"]
            .as_object()
            .expect("validated services");
        if env::var_os("HACK_NATIVE_BUILDS").is_some_and(|v| v == "0") {
            // The shared checks count each build again without a name.
            let builds = services.values().filter(|s| s.get("build").is_some());
            unnamed = unnamed.saturating_sub(builds.count());
        }
        if !complete {
            always.extend(check.shared_features());
        }
        for (name, service) in services {
            routes += usize::from(routed(service));
            for (code, message, declared) in rules(project, service) {
                let list = if optional(service) && !declared {
                    &mut profiled
                } else {
                    &mut always
                };
                list.push(Refusal {
                    code,
                    service: Some(name.clone()),
                    message: message.into(),
                });
            }
        }
        always.extend(check.host_features(home));
    } else if let Err(reason) = crate::native::boot::PoolBoot::read() {
        // Invalid boot settings can stop the file review before it starts.
        // Report the parser's fixed guidance without echoing the value.
        always.push(Refusal {
            code: "native_settings_invalid",
            service: None,
            message: reason.into(),
        });
    }
    let codes = always.iter().map(|item| item.code).collect::<BTreeSet<_>>();
    let (known, other): (Vec<_>, Vec<_>) =
        codes.into_iter().partition(|code| FEATURES.contains(code));
    let mut report = json!({"features":known,"reviewed":complete});
    if !other.is_empty() {
        report["nativeUpRefusals"] = json!(other);
    }
    let mut text = Vec::new();
    if !always.is_empty() {
        text.push(format!(
            "A Direct VM on Linux refuses this project. {}",
            describe(&always)
        ));
    }
    if unnamed > 0 {
        text.push(format!(
            "The file checks found {unnamed} more problem(s) that they cannot name."
        ));
    }
    if text.is_empty() && complete && profiled.is_empty() {
        text.push("These file checks found nothing that a Direct VM on Linux refuses.".into());
    } else if !text.is_empty() && check.is_some() {
        // Another engine would not repair a file that cannot be read.
        text.push("To use Docker instead, run with HACK_RUNTIME_BACKEND=compose.".into());
    }
    if !complete {
        text.push("This review is incomplete: doctor could not check all of the project's files, environment inputs or Native settings.".into());
    }
    if routes > 0 {
        text.push(format!(
            "{routes} service(s) declare Hack routes, which Linux does not serve for a Direct VM; use a published port."
        ));
    }
    if !profiled.is_empty() {
        text.push(format!(
            "Refused when a profile starts it: {}",
            describe(&profiled)
        ));
        report["profiled"] = json!(
            profiled
                .iter()
                .map(|item| json!({"service":item.service,"feature":item.code}))
                .collect::<Vec<_>>()
        );
    }
    text.push(REST.into());
    let clean = always.is_empty() && profiled.is_empty() && unnamed == 0 && routes == 0 && complete;
    audit.record(ID, start, if clean { "ok" } else { "warn" }, text.join(" "))["composeBackend"] =
        report;
    if let Some(check) = check {
        check.origins(audit, false);
    }
}
