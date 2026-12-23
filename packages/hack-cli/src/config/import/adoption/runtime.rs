//! Validate Compose's current service hashes against the original container
//! labels, then read state by immutable ID. Never inspect process environments.
use super::{
    probe::{Probe, exact, id},
    proof::Proof,
    *,
};

pub(super) fn hashes(
    plan: &Plan,
    proof: &Proof,
    signal: &AtomicUsize,
) -> Option<BTreeMap<String, String>> {
    hashes_at(
        plan,
        proof,
        signal,
        &plan.root.join(".hack/docker-compose.yml"),
    )
}
pub(super) fn hashes_at(
    plan: &Plan,
    proof: &Proof,
    signal: &AtomicUsize,
    compose: &Path,
) -> Option<BTreeMap<String, String>> {
    let mut probe = Probe::new(signal).until(plan.deadline);
    let dir = plan.root.join(".hack");
    let text = probe.read(&[
        "compose",
        "--project-name",
        &plan.layout.project,
        "--project-directory",
        dir.to_str()?,
        "--env-file",
        "/dev/null",
        "--profile",
        "*",
        "--file",
        compose.to_str()?,
        "config",
        "--no-env-resolution",
        "--hash",
        "*",
    ])?;
    let mut hashes = BTreeMap::new();
    for line in text.trim().split('\n') {
        let (key, hash) = line.split_once(' ')?;
        if !id(hash)
            || !proof.containers.contains_key(key)
            || hashes.insert(key.to_string(), hash.to_string()).is_some()
        {
            return None;
        }
    }
    if hashes.len() != proof.containers.len() {
        return None;
    }
    let ids = proof
        .containers
        .values()
        .map(|c| c.id.as_str())
        .collect::<Vec<_>>();
    let inspected=probe.inspect(r#"{"id":{{json .Id}},"hash":{{json (index .Config.Labels "com.docker.compose.config-hash")}}}"#,&ids)?;
    for container in proof.containers.values() {
        let row = inspected.get(&container.id)?;
        exact(row, &["id", "hash"])?;
        if row["hash"] != *hashes.get(&container.service)? {
            return None;
        }
    }
    Some(hashes)
}
#[derive(Debug)]
pub(super) struct State {
    pub running: bool,
    pub paused: bool,
    pub status: String,
    pub exit: Option<i64>,
}
pub(super) fn states(proof: &Proof, signal: &AtomicUsize) -> Option<BTreeMap<String, State>> {
    read_states(proof, signal, false, None)
}
pub(super) fn read_states(
    proof: &Proof,
    signal: &AtomicUsize,
    wide: bool,
    deadline: Option<std::time::Instant>,
) -> Option<BTreeMap<String, State>> {
    let mut probe = Probe::new(signal).until(deadline);
    let ids = proof
        .containers
        .values()
        .map(|c| c.id.as_str())
        .collect::<Vec<_>>();
    let format = if wide {
        r#"{"id":{{json .Id}},"running":{{json .State.Running}},"paused":{{json .State.Paused}},"status":{{json .State.Status}},"exitCode":{{json .State.ExitCode}}}"#
    } else {
        r#"{"id":{{json .Id}},"running":{{json .State.Running}},"paused":{{json .State.Paused}},"status":{{json .State.Status}}}"#
    };
    let rows = probe.inspect(format, &ids)?;
    let mut result = BTreeMap::new();
    for (id, row) in rows {
        let exit = if wide {
            exact(&row, &["id", "running", "paused", "status", "exitCode"])?;
            Some(row["exitCode"].as_i64()?)
        } else {
            exact(&row, &["id", "running", "paused", "status"])?;
            None
        };
        let status = row["status"].as_str()?;
        if !matches!(
            status,
            "created" | "running" | "paused" | "restarting" | "removing" | "exited" | "dead"
        ) {
            return None;
        }
        result.insert(
            id,
            State {
                running: row["running"].as_bool()?,
                paused: row["paused"].as_bool()?,
                status: status.to_owned(),
                exit,
            },
        );
    }
    Some(result)
}
