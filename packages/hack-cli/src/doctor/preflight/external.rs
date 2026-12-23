//! Read-only preflight for an explicitly selected runtime. The linked
//! planner describes the bundled executable only. A separate installation
//! must check the original file and its normalized form itself.
use super::{Review, Setup};
use crate::{
    native::{
        self,
        inventory::Runtime,
        preflight::runtime::{Input, RuntimeFinding},
    },
    process::uuid,
    project::Project,
    saved::Directory,
};
use hack_runtime_core::provider::setup::InstallationState as State;
use serde_json::Value;
use std::{env, fs, os::unix::fs::DirBuilderExt, path::Path, time::Duration};

const TIMEOUT: Duration = Duration::from_secs(30);

pub(super) fn inspect(
    runtime: &Runtime,
    exe: &Path,
    project: &Project,
    input: &Input,
    digest: &str,
    unchanged: impl Fn() -> bool,
) -> (Setup, Review, Vec<RuntimeFinding>) {
    let unavailable = || {
        (Setup{state:State::Unavailable, installation_state:None,code:"native_setup_unavailable",
        fix:"Native runtime installation could not be inspected; update the selected candidate and check access to its home.".to_owned()}, Review::Setup, Vec::new())
    };
    let Some(status) = runtime.setup_status(&project.root) else {
        return unavailable();
    };
    let state = status.state;
    let Some(fix) = native::setup_guidance(exe, state) else {
        return unavailable();
    };
    let setup = Setup {
        state,
        installation_state: Some(status.installation),
        code: state.code(),
        fix,
    };
    if !matches!(
        state,
        State::Ready | State::PartialResumable | State::NotSetUp | State::UpgradeAvailable
    ) {
        return (setup, Review::Setup, Vec::new());
    }
    let (review, findings) = plan(runtime, project, input, digest, &unchanged)
        .unwrap_or((Review::Unavailable, Vec::new()));
    if state != State::Ready && matches!(review, Review::Unavailable | Review::NoStart) {
        return (setup, Review::Setup, Vec::new());
    }
    (setup, review, findings)
}

fn plan(
    runtime: &Runtime,
    project: &Project,
    input: &Input,
    digest: &str,
    unchanged: &impl Fn() -> bool,
) -> Option<(Review, Vec<RuntimeFinding>)> {
    let mut args = vec![
        "project",
        "plan",
        "--project",
        project.root.to_str()?,
        "--file",
        input.file.to_str()?,
    ];
    for profile in &input.profiles {
        args.extend(["--profile", profile.as_str()]);
    }
    unchanged().then_some(())?;
    args.push("--json");
    let original = runtime.read(&args, Some(&project.root), TIMEOUT)?;
    args.pop();
    let namespace = original["plan"]["namespace"].as_str()?;
    if namespace.len() != 64
        || !namespace
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        || !unchanged()
    {
        return None;
    }
    let scratch = Normalized::new()?;
    let dir = &scratch.0;
    let path = dir.path().join("compose.json");
    let bytes = serde_json::to_vec(&input.doc).ok()?;
    let file = dir.publish_bytes("compose.json", &bytes, 8 * 1024 * 1024, "compose.pending")?;
    let reply = path.to_str().and_then(|path| {
        args.extend([
            "--normalized-file",
            path,
            "--expect-original",
            digest,
            "--expect-namespace",
            namespace,
        ]);
        for name in &input.managed {
            args.extend(["--start-managed-service", name]);
        }
        args.push("--json");
        file.unchanged()?;
        runtime.read(&args, Some(&project.root), TIMEOUT)
    });
    let stable = dir.check().is_some() && file.unchanged().is_some();
    if dir.names(c"compose.json", file.observed()) {
        dir.unlink(c"compose.json");
    }
    if !stable || !unchanged() {
        return None;
    }
    findings(input, &reply?)
}

// Remove only the private directory we created. A replacement file or
// additional content cannot be swept up by recursive cleanup.
struct Normalized(Directory);
impl Normalized {
    fn new() -> Option<Self> {
        let path = env::temp_dir()
            .canonicalize()
            .ok()?
            .join(format!("hack-native-preflight-{}", uuid().ok()?));
        fs::DirBuilder::new().mode(0o700).create(&path).ok()?;
        Directory::hold(&path, true).map(Self)
    }
}
impl Drop for Normalized {
    fn drop(&mut self) {
        if self.0.check().is_some() {
            let _ = fs::remove_dir(self.0.path());
        }
    }
}

fn findings(input: &Input, reply: &Value) -> Option<(Review, Vec<RuntimeFinding>)> {
    let plan = &reply["plan"];
    plan.as_object()?;
    let mut issues = Vec::new();
    for item in plan["diagnostics"].as_array()? {
        if item["code"] != "privileged_service" || item["severity"] != "error" {
            return None;
        }
        let service = item["field"].as_str()?.strip_prefix("services.")?;
        if !input.doc["services"].as_object()?.contains_key(service) {
            return None;
        }
        issues.push(RuntimeFinding::Privileged {
            service: service.to_string(),
            field: format!("services.{service}.privileged"),
        });
    }
    let Some(refusals) = reply["start_refusals"].as_array() else {
        return Some((Review::NoStart, issues));
    };
    if (plan["enrollment_compatible"] != true && issues.is_empty())
        || refusals
            .iter()
            .any(|r| r["code"] != "graph_incompatible" || issues.is_empty())
    {
        return None;
    }
    input.restart_notices(&mut issues, |name| {
        plan["services"][name]["active"].as_bool()
    })?;
    Some((Review::Completed, issues))
}
