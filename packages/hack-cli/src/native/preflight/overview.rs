//! Static project evidence for doctor. Match preflight's inputs and native
//! admission rules without asking for images, secrets, or build files.
use super::*;

pub(crate) struct Overview {
    pub external: bool,
    pub duplicate: bool,
    pub volume: bool,
    pub unsupported: bool,
    pub foreign: bool,
    pub guest: Guest,
    pub disabled_build: bool,
    pub builds: bool,
    pub build_services: usize,
    pub amd64: usize,
    pub prefer_native: usize,
    pub shared: bool,
    pub machine_present: bool,
    pub machine_share: bool,
    pub machine_hosts: bool,
    pub machine_base: bool,
    pub machine_https: bool,
    pub dependencies: bool,
    pub project_adaptation: bool,
    pub unread_files: bool,
}

pub(crate) fn read(project: &Project, name: &str, doc: &Value) -> Option<Overview> {
    let mut policy = machine_policy(&project.root, name)?;
    if policy.invalid_settings || !adapt(&project.dir, doc, &mut policy)? {
        return None;
    }
    let services = doc["services"].as_object()?;
    if services
        .iter()
        .any(|(name, s)| !word(name) || !s.is_object())
    {
        return None;
    }
    let (duplicate, external) = services::networks(doc, &policy);
    let volume = doc["volumes"]
        .as_object()
        .is_some_and(|map| map.values().any(services::external));
    let unsupported = services.values().any(|s| build::feature(s, policy.builds));
    let disabled_build = !policy.builds
        && services
            .values()
            .any(|s| s.get("build").is_some() && !build::feature(s, false));
    let foreign = services
        .iter()
        .any(|(name, s)| services::foreign_platform(name, s, &policy));
    Some(Overview {
        duplicate,
        external,
        volume,
        unsupported,
        disabled_build,
        foreign,
        guest: policy.guest,
        builds: policy.builds,
        build_services: services.values().filter(|s| !s["build"].is_null()).count(),
        amd64: policy.emulated.len() - policy.prefer_native,
        prefer_native: policy.prefer_native,
        shared: policy.shared,
        machine_present: policy.machine_present,
        machine_share: policy.machine_share,
        machine_hosts: policy.machine_hosts,
        machine_base: policy.machine_base,
        machine_https: policy.machine_https,
        dependencies: policy.dependencies,
        project_adaptation: policy.project_adaptation,
        unread_files: policy.unread_files,
    })
}
