//! Direct Caddy leases. A frontend belongs to one native home and host
//! boot. A route belongs to one project run, worker and vsock Unix socket.
//! Never forward a request to a TCP port that another process might reuse.
use super::{
    Candidate, CandidateError, DirectVmmRuntime, Enrollment, Phase, changed, hex, invalid,
    ownership::Owner, stack::Status, state,
};
use crate::provider::{
    admission::opening::{Host, System},
    direct_vmm::project_stack_dir,
    identity::{self, ProcessIdentity},
    publication,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Claim {
    namespace: String,
    run: String,
    token: String,
    plan: String,
    boot: String,
    service: String,
    guest_port: u16,
    vsock_port: u32,
    dev: u64,
    ino: u64,
    worker: ProcessIdentity,
}

type Claims = BTreeMap<String, Claim>;

fn root(candidate: &Candidate) -> PathBuf {
    candidate.state_root.join("direct/routes")
}

pub(super) fn vacant(candidate: &Candidate) -> Result<bool, CandidateError> {
    Ok(load(candidate)?.is_empty())
}

fn load(candidate: &Candidate) -> Result<Claims, CandidateError> {
    let dir = root(candidate);
    state::check_private_directory(&dir)?;
    if dir.join("state.pending").try_exists().map_err(state::io)? {
        return Err(changed());
    }
    let claims: Claims = state::read(&dir.join("state.json"))?;
    if claims.len() > 256 {
        return Err(changed());
    }
    Ok(claims)
}

fn update(
    candidate: &Candidate,
    edit: impl FnOnce(&mut Claims) -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    let dir = root(candidate);
    let lock = state::Lock::acquire(&dir)?;
    let path = dir.join("state.json");
    let mut claims = if path.try_exists().map_err(state::io)? {
        load(candidate)?
    } else {
        Claims::new()
    };
    edit(&mut claims)?;
    if claims.len() > 256 {
        return Err(changed());
    }
    lock.verify_path(&dir)?;
    state::write(&path, &claims)
}

fn socket(
    candidate: &Candidate,
    token: &str,
    port: u32,
) -> Result<(PathBuf, fs::Metadata), CandidateError> {
    if !hex(token, 32) || port == 0 {
        return Err(changed());
    }
    let dir = project_stack_dir(candidate, &format!("d{}", &token[..16]))?;
    state::check_private_directory(&dir)?;
    let sockets = hack_vm_protocol::stack_sockets::directory(&dir).map_err(state::io)?;
    if sockets != dir {
        state::check_private_directory(&sockets)?;
    }
    let path = sockets.join(format!("f{port}.sock"));
    let meta = path.symlink_metadata().map_err(state::io)?;
    if !meta.file_type().is_socket()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.nlink() != 1
    {
        return Err(changed());
    }
    Ok((path, meta))
}

pub(super) fn prepare(
    candidate: &Candidate,
    project: &Enrollment,
    runtime: &DirectVmmRuntime,
    status: &Status,
) -> Result<Claims, CandidateError> {
    let owner = &project.owner;
    let mut claims = Claims::new();
    if !owner.https || owner.routes.is_empty() {
        return Ok(claims);
    }
    if !status.ready() {
        return Err(changed());
    }
    let worker = identity::observe(status.worker_pid.ok_or_else(changed)?)?;
    if worker.executable != runtime.vmm().binary().canonicalize().map_err(state::io)?
        || worker.uid != unsafe { libc::geteuid() }
    {
        return Err(changed());
    }
    for route in &owner.routes {
        let hostname = publication::normalize_hostname(&route.hostname)?;
        let forward = status
            .forwards
            .iter()
            .find(|p| p.service_id == route.service && p.guest_port == route.target)
            .ok_or_else(changed)?;
        let (path, meta) = socket(candidate, &owner.token, forward.vsock_port)?;
        if path != forward.host_socket_path || hostname != route.hostname {
            return Err(changed());
        }
        let claim = Claim {
            namespace: owner.namespace.clone(),
            token: owner.token.clone(),
            run: owner.run.clone().ok_or_else(changed)?,
            plan: owner.plan.clone().ok_or_else(changed)?,
            boot: owner.boot.clone().ok_or_else(changed)?,
            service: route.service.clone(),
            guest_port: route.target,
            vsock_port: forward.vsock_port,
            dev: meta.dev(),
            ino: meta.ino(),
            worker: worker.clone(),
        };
        if claims.insert(hostname, claim).is_some() {
            return Err(changed());
        }
    }
    Ok(claims)
}

pub(super) fn publish(
    candidate: &Candidate,
    project: &Enrollment,
    proposed: Claims,
) -> Result<(), CandidateError> {
    if proposed.is_empty() {
        return Ok(());
    }
    update(candidate, |claims| {
        for (name, claim) in proposed {
            if claim.namespace != project.owner.namespace
                || claims.get(&name).is_some_and(|old| old != &claim)
            {
                return Err(CandidateError::new(
                    "direct_hostname_claimed",
                    "A different native project already owns a requested hostname.",
                ));
            }
            claims.insert(name, claim);
        }
        Ok(())
    })
}

pub(super) fn withdraw(candidate: &Candidate, project: &Enrollment) -> Result<(), CandidateError> {
    if !project.owner.https || project.owner.routes.is_empty() {
        return Ok(());
    }
    update(candidate, |claims| {
        claims.retain(|_, claim| {
            !(claim.namespace == project.owner.namespace
                && claim.token == project.owner.token
                && Some(&claim.run) == project.owner.run.as_ref())
        });
        Ok(())
    })
}

fn owner(candidate: &Candidate, namespace: &str) -> Result<Owner, CandidateError> {
    if !hex(namespace, 64) {
        return Err(invalid());
    }
    let home = candidate.state_root.join("direct/projects").join(namespace);
    state::check_private_directory(&home)?;
    if home.join("owner.pending").try_exists().map_err(state::io)? {
        return Err(changed());
    }
    let owner: Owner = state::read(&home.join("owner.json"))?;
    if owner.namespace != namespace {
        return Err(changed());
    }
    Ok(owner)
}

fn owned_route<'a>(record: &'a Owner, name: &str, claim: &Claim) -> Option<&'a super::plan::Route> {
    if !record.https
        || record.phase != Phase::Running
        || record.token != claim.token
        || record.run.as_ref() != Some(&claim.run)
        || record.boot.as_ref() != Some(&claim.boot)
        || record.plan.as_ref() != Some(&claim.plan)
    {
        return None;
    }
    record.routes.iter().find(|route| {
        route.hostname == name && route.service == claim.service && route.target == claim.guest_port
    })
}

pub(in crate::provider) fn local_routes(
    candidate: &Candidate,
) -> Result<crate::provider::hostname_authority::aliases::Aliases, CandidateError> {
    let mut names = crate::provider::hostname_authority::aliases::Aliases::default();
    // An older authority may still be serving other projects. Its strict
    // shared Claim schema cannot accept even an optional additional field.
    let claims = load(candidate)?;
    let mut records = BTreeMap::new();
    for (host, claim) in &claims {
        let route = records
            .entry(&claim.namespace)
            .or_insert_with(|| owner(candidate, &claim.namespace).ok())
            .as_ref()
            .and_then(|record| owned_route(record, host, claim));
        names.add(
            host.clone(),
            route.map(|r| r.service.as_str()),
            &claim.run,
            route.and_then(|r| r.project_host.as_deref()),
        );
    }
    Ok(names)
}

pub(crate) fn lookup(candidate: &Candidate, value: &str) -> Result<Value, CandidateError> {
    let name = publication::normalize_hostname(value)?;
    let claims = load(candidate)?;
    let claim = claims.get(&name).ok_or_else(changed)?;
    let record = owner(candidate, &claim.namespace)?;
    let (path, meta) = socket(candidate, &claim.token, claim.vsock_port)?;
    if owned_route(&record, &name, claim).is_none()
        || identity::observe(claim.worker.pid)? != claim.worker
        || (meta.dev(), meta.ino()) != (claim.dev, claim.ino)
        || load(candidate)?.get(&name) != Some(claim)
    {
        return Err(changed());
    }
    Ok(
        json!({"endpoint":path,"hostname":name,"run":claim.run,"service":claim.service,"boot":claim.boot}),
    )
}

#[test]
fn previous_authorities_can_read_new_shared_claims() {
    #[derive(Deserialize, Serialize)]
    #[serde(deny_unknown_fields)]
    struct LegacyClaim {
        namespace: String,
        run: String,
        token: String,
        plan: String,
        boot: String,
        service: String,
        guest_port: u16,
        vsock_port: u32,
        dev: u64,
        ino: u64,
        worker: ProcessIdentity,
    }
    let claim = Claim {
        namespace: "a".repeat(64),
        run: "b".repeat(32),
        token: "c".repeat(32),
        plan: "d".repeat(64),
        boot: "boot".into(),
        service: "web".into(),
        guest_port: 8080,
        vsock_port: 6000,
        dev: 1,
        ino: 2,
        worker: ProcessIdentity {
            pid: 42,
            start_micros: 1,
            uid: 1,
            executable: "worker".into(),
            linux_boot_id: None,
            linux_pid_ns_ino: None,
            linux_pidfs_ino: None,
        },
    };
    let current = Claims::from([("web.shop.hack.local".into(), claim)]);
    let previous: BTreeMap<String, LegacyClaim> =
        serde_json::from_slice(&serde_json::to_vec(&current).unwrap()).unwrap();
    assert_eq!(
        serde_json::to_value(previous).unwrap(),
        serde_json::to_value(current).unwrap()
    );
}

pub(crate) fn binding(candidate: &Candidate) -> Result<(String, String), CandidateError> {
    let home = candidate.state_root.join("direct");
    state::check_private_directory(&home)?;
    let metadata = home.symlink_metadata().map_err(state::io)?;
    let id = format!(
        "hack-direct-https-v1:{}:{}:{}",
        metadata.uid(),
        metadata.dev(),
        metadata.ino()
    );
    let digest = format!("{:x}", crate::Hex(Sha256::digest(id)));
    Ok((
        digest[..32].to_owned(),
        System.boot_session().ok_or_else(changed)?,
    ))
}

pub(crate) fn authority_socket(candidate: &Candidate) -> Result<PathBuf, CandidateError> {
    let (token, _) = binding(candidate)?;
    let temp = if cfg!(target_os = "macos") {
        Path::new("/private/tmp")
    } else {
        Path::new("/tmp")
    };
    Ok(temp
        .join(format!("hkd-{}-{token}", unsafe { libc::geteuid() }))
        .join("route.sock"))
}

pub fn https(candidate: &Candidate, args: &[&str]) -> Result<Value, CandidateError> {
    let (group, host) = binding(candidate)?;
    match args {
        ["binding", "--json"] => Ok(json!({"owner":group,"bootId":host})),
        ["inspect", "--json"] => {
            let path = authority_socket(candidate)?;
            let inspected = if path
                .parent()
                .ok_or_else(invalid)?
                .try_exists()
                .map_err(state::io)?
            {
                crate::provider::hostname_authority::ownership::inspect(candidate, &path)?
            } else {
                json!({"present":false})
            };
            Ok(json!({"socket":path,"authority":inspected,"automatic_start":false}))
        }
        ["claims", token, boot, "--json"] if *token == group && *boot == host => Ok(
            json!({"scope":"durable-ownership-only","claims": load(candidate)?.into_keys().collect::<Vec<_>>()}),
        ),
        [
            "verify",
            phase,
            token,
            boot,
            namespace,
            attempt,
            run,
            plan,
            "--json",
        ] if *token == group && *boot == host => {
            let record = owner(candidate, namespace)?;
            if record.token != *attempt
                || record.run.as_deref() != Some(*run)
                || record.plan.as_deref() != Some(*plan)
            {
                return Err(changed());
            }
            match *phase {
                "acquire" if record.phase == Phase::Running && !record.routes.is_empty() => {
                    for route in &record.routes {
                        let value = lookup(candidate, &route.hostname)?;
                        if value["run"] != *run || value["service"] != route.service {
                            return Err(changed());
                        }
                    }
                }
                "release"
                    if record.phase == Phase::Idle
                        && !load(candidate)?
                            .values()
                            .any(|claim| claim.run == *run || claim.namespace == *namespace) => {}
                _ => return Err(changed()),
            }
            Ok(json!({"verified":true}))
        }
        _ => Err(invalid()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn managed_home_requires_the_current_stacks_private_forward_socket() {
        let root = crate::private_test_root(
            &std::env::temp_dir().canonicalize().unwrap(),
            "direct-route",
        );
        let home = root.join("versions/5.0.0-next.1/native-home");
        state::private_directory(&home).unwrap();
        let candidate = Candidate::discover(&home).unwrap();
        let token = state::scratch_id().unwrap();
        let stack = project_stack_dir(&candidate, &format!("d{}", &token[..16])).unwrap();
        state::private_directory(&stack).unwrap();
        let dir = hack_vm_protocol::stack_sockets::prepare(&stack).unwrap();
        assert_ne!(dir, stack);
        let path = dir.join("f6000.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (address, meta) = socket(&candidate, &token, 6000).unwrap();
        assert_eq!(address, path);
        assert_eq!(meta.ino(), path.symlink_metadata().unwrap().ino());
        assert!(socket(&candidate, &token, 6001).is_err());
        drop(listener);
        fs::remove_file(&path).unwrap();
        fs::remove_dir(&dir).unwrap();
        assert!(socket(&candidate, &token, 6000).is_err());
        assert!(!dir.exists(), "routing must not create the directory");
        fs::remove_dir_all(root).unwrap();
    }
}
