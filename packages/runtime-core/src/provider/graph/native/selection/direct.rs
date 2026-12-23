//! A direct launch keeps the same parent and branch admission through
//! private compilation and boot. A pure preview cannot acquire this pin.
use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Owner {
    version: u8,
    uid: u32,
    pid: u32,
    token: String,
    birth: String,
    boot_id: String,
}

#[derive(PartialEq, Eq)]
pub(super) struct Pin {
    root: Identity,
    admission: Identity,
    operation: Identity,
    owner: Document,
}

fn private(path: &Path, uid: u32) -> Result<Identity, CandidateError> {
    let id = directory(path)?;
    let metadata = fs::symlink_metadata(path).map_err(|_| refused())?;
    if Identity::of(&metadata) != id || metadata.uid() != uid || metadata.mode() & 0o777 != 0o700 {
        return Err(refused());
    }
    Ok(id)
}

impl Pin {
    pub(super) fn capture(root: &Path, branch: Option<&str>) -> Result<Self, CandidateError> {
        // SAFETY: neither call takes a pointer or mutates the process.
        let (uid, parent) = unsafe { (libc::getuid(), libc::getppid()) };
        if parent <= 1 {
            return Err(refused());
        }
        let path = root.join(".hack/.internal/native-authored-runs");
        let key = format!(
            "{:x}",
            crate::Hex(Sha256::digest(
                serde_json::to_vec(&branch).map_err(|_| refused())?
            ))
        );
        let dir = path.join(format!("{key}.admission.lock"));
        let operation = path.join(format!("{key}.restart.lock.operation"));
        let root = private(&path, uid)?;
        let admission = private(&dir, uid)?;
        let operation = private(&operation, uid)?;
        if optional_metadata(&path.join(format!("{key}.admission.recovery")))?.is_some() {
            return Err(refused());
        }
        let file = dir.join("owner");
        let meta = fs::symlink_metadata(&file).map_err(|_| refused())?;
        if meta.uid() != uid || meta.mode() & 0o777 != 0o600 || meta.len() > 8192 {
            return Err(refused());
        }
        let (owner, text) = document(&file, true)?;
        let owner = owner.ok_or_else(refused)?;
        if owner.content != Content::of(&meta) {
            return Err(refused());
        }
        let holder: Owner =
            serde_json::from_str(&text.ok_or_else(refused)?).map_err(|_| refused())?;
        if holder.version != 1
            || holder.uid != uid
            || holder.pid != parent as u32
            || !super::super::hex(&holder.token, 32)
            || holder.birth.is_empty()
            || holder.boot_id.is_empty()
        {
            return Err(refused());
        }
        Ok(Self {
            root,
            admission,
            operation,
            owner,
        })
    }
}

pub(in crate::provider) struct DirectRun<'a> {
    pub run: &'a str,
    pub plan: &'a str,
    pub owner: &'a str,
    pub namespace: &'a str,
    pub boot: Option<&'a str>,
}

/// A preflight has no right to run the guest. For launch or in-place
/// restart, the frontend must have committed its process receipt after
/// supervising every selected host process, under the held branch lease.
pub(super) struct Ready {
    path: PathBuf,
    record: Document,
}

impl Ready {
    pub(super) fn capture(
        candidate: &Candidate,
        root: &Path,
        branch: Option<&str>,
        expected: DirectRun<'_>,
    ) -> Result<Self, CandidateError> {
        let key = format!(
            "{:x}",
            crate::Hex(Sha256::digest(
                serde_json::to_vec(&branch).map_err(|_| refused())?
            ))
        );
        let path = root
            .join(".hack/.internal/native-authored-runs")
            .join(format!("{key}.json"));
        let meta = fs::symlink_metadata(&path).map_err(|_| refused())?;
        if meta.uid() != unsafe { libc::getuid() }
            || meta.mode() & 0o7777 != 0o600
            || meta.len() > 8192
            || meta.nlink() != 1
        {
            return Err(refused());
        }
        let (record, text) = document(&path, true)?;
        let record = record.ok_or_else(refused)?;
        let doc: serde_json::Value =
            serde_json::from_str(&text.ok_or_else(refused)?).map_err(|_| refused())?;
        let scope = &doc["scope"];
        let run = &doc["run"];
        let phase = if expected.boot.is_some() {
            "running"
        } else {
            "starting"
        };
        if record.content != Content::of(&meta)
            || doc["version"] != 1
            || scope["authored"] != true
            || scope["projectRoot"].as_str() != Some(root.to_str().ok_or_else(refused)?)
            || scope["projectDir"].as_str()
                != Some(root.join(".hack").to_str().ok_or_else(refused)?)
            || scope["nativeHome"].as_str()
                != Some(candidate.checkout.to_str().ok_or_else(refused)?)
            || scope.get("branch") != Some(&serde_json::json!(branch))
            || run["run"] != expected.run
            || run["owner"] != expected.owner
            || run["namespace"] != expected.namespace
            || run["planId"] != expected.plan
            || run["direct"]["phase"] != phase
            || run["direct"].get("boot") != Some(&serde_json::json!(expected.boot))
            || run["hostProcesses"]["state"] != "ready"
            || !run["hostProcesses"]["receipt"]
                .as_str()
                .is_some_and(|s| super::super::hex(s, 64))
        {
            return Err(refused());
        }
        Ok(Self { path, record })
    }

    pub(super) fn check(&self) -> Result<(), CandidateError> {
        if document(&self.path, true)?.0.as_ref() != Some(&self.record) {
            return Err(refused());
        }
        Ok(())
    }
}
