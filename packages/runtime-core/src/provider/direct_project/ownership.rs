//! A project mapping and a native-home enrollment must agree. A stopped
//! project still owns its volume directories. Never reconstruct an enrollment
//! from the name of a disk, a running VM, or an unclaimed host directory.
use super::{
    Candidate, CandidateError, Scope, hex, invalid,
    plan::{Route, Share, Source},
    state,
};
use crate::provider::direct_vmm::{
    ShareMountSpec, project_stack_dir, stack_plan::CompiledStackService,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct Directory {
    dev: u64,
    ino: u64,
}

impl Directory {
    fn read(path: &Path) -> Result<Self, CandidateError> {
        crate::reject_aliased_state(path)?;
        let metadata = path.symlink_metadata().map_err(state::io)?;
        if !metadata.is_dir() {
            return Err(changed());
        }
        Ok(Self {
            dev: metadata.dev(),
            ino: metadata.ino(),
        })
    }
}

pub(super) fn changed() -> CandidateError {
    CandidateError::new(
        "direct_project_changed",
        "Direct VM ownership, boot or storage changed. Keep the project and native home intact. No other runtime was selected.",
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Idle,
    Starting,
    Running,
    Stopping,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Volume {
    directory: Directory,
    guest: GuestOwner,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GuestOwner {
    uid: u32,
    gid: u32,
}

impl GuestOwner {
    fn unsupported() -> CandidateError {
        CandidateError::new(
            "direct_volume_user",
            "A private direct volume needs a common non-root numeric user. The data was retained.",
        )
    }

    fn parse(user: Option<&str>) -> Result<Self, CandidateError> {
        // Matches hack-vm-agent's WorkloadPrivilegePolicy::default_unprivileged.
        let Some(user) = user else {
            return Ok(Self {
                uid: 65534,
                gid: 65534,
            });
        };
        let parse = |s: &str| {
            s.parse::<u32>()
                .ok()
                .filter(|id| *id != 0 && *id != u32::MAX)
                .ok_or_else(Self::unsupported)
        };
        let (uid, gid) = user.split_once(':').unwrap_or((user, user));
        Ok(Self {
            uid: parse(uid)?,
            gid: parse(gid)?,
        })
    }

    fn for_volume(services: &[CompiledStackService], path: &str) -> Result<Self, CandidateError> {
        let mut selected: Option<Self> = None;
        for service in services
            .iter()
            .filter(|s| s.mounts.iter().any(|m| m.source == path))
        {
            let owner = Self::parse(service.user.as_deref())?;
            if selected.is_some_and(|old| old.uid != owner.uid) {
                return Err(Self::unsupported());
            }
            selected = Some(owner);
        }
        selected.ok_or_else(invalid)
    }

    // The pinned macOS VirtioFS server reads this virtual owner. Host ownership
    // and 0700 permissions stay intact. Only initialize a new private volume,
    // never a bind mount, an existing directory or an enrolled volume.
    #[cfg(target_os = "macos")]
    fn initialize(self, path: &Path, created: &Directory) -> Result<(), CandidateError> {
        use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)
            .map_err(state::io)?;
        let meta = file.metadata().map_err(state::io)?;
        if meta.ino() != created.ino
            || meta.dev() != created.dev
            || meta.uid() != unsafe { libc::geteuid() }
            || meta.mode() & 0o777 != 0o700
        {
            return Err(changed());
        }
        let value = format!("{}:{}:0700", self.uid, self.gid);
        // SAFETY: the verified directory fd and immutable value remain live
        // for the entire call. XATTR_CREATE cannot overwrite an existing tag.
        let result = unsafe {
            libc::fsetxattr(
                file.as_raw_fd(),
                c"user.containers.override_stat".as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
                libc::XATTR_CREATE,
            )
        };
        if result != 0 {
            return Err(state::io(std::io::Error::last_os_error()));
        }
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    fn initialize(self, path: &Path, created: &Directory) -> Result<(), CandidateError> {
        if Directory::read(path)? != *created {
            return Err(changed());
        }
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Owner {
    version: u8,
    pub(super) namespace: String,
    pub(super) token: String,
    pub(super) run: Option<String>,
    project: Directory,
    stack: Directory,
    volumes: BTreeMap<String, Volume>,
    pub phase: Phase,
    pub boot: Option<String>,
    pub plan: Option<String>,
    pub execution: Option<String>,
    #[serde(default)]
    pub https: bool,
    pub services: Vec<String>,
    pub completed: Vec<String>,
    pub routes: Vec<Route>,
    pub exposed: BTreeMap<String, Vec<u16>>,
    pub published: BTreeMap<String, Vec<u16>>,
}

impl Owner {
    pub(super) fn retained_volumes(&self, root: &Path) -> Result<Vec<String>, CandidateError> {
        if self.volumes.len() > 64 {
            return Err(changed());
        }
        self.volumes
            .iter()
            .map(|(name, volume)| {
                let key = format!("volume-{:x}", crate::Hex(Sha256::digest(name.as_bytes())));
                if Directory::read(&root.join(&key))? != volume.directory {
                    return Err(changed());
                }
                Ok(key)
            })
            .collect()
    }
}

pub struct Enrollment {
    _lease: state::Lock,
    pub(super) root: PathBuf,
    stack: PathBuf,
    pub owner: Owner,
    pub id: String,
}

pub(super) fn inventory_owner(
    candidate: &Candidate,
    root: &Path,
) -> Result<(Owner, PathBuf), CandidateError> {
    state::check_private_directory(root)?;
    let owner: Owner = state::read(&root.join("owner.json"))?;
    if owner.version != 1
        || !hex(&owner.token, 32)
        || root.file_name() != Some(owner.namespace.as_ref())
        || root.join("owner.pending").try_exists().map_err(state::io)?
        || (owner.phase == Phase::Idle && owner.boot.is_some())
    {
        return Err(changed());
    }
    let stack = project_stack_dir(candidate, &format!("d{}", &owner.token[..16]))?;
    if owner.stack != Directory::read(&stack)? {
        return Err(changed());
    }
    Ok((owner, stack))
}

fn project_root(candidate: &Candidate, scope: &Scope) -> Result<PathBuf, CandidateError> {
    let plan = candidate.plan_with_branch(&scope.project, scope.branch.as_deref())?;
    if plan.namespace != scope.namespace
        || plan.source != scope.project
        || !hex(&scope.owner, 32)
        || !hex(&scope.run, 32)
    {
        return Err(invalid());
    }
    Ok(candidate
        .state_root
        .join("direct/projects")
        .join(plan.namespace))
}

pub fn exists(candidate: &Candidate, scope: &Scope) -> Result<bool, CandidateError> {
    let path = project_root(candidate, scope)?;
    crate::reject_aliased_state(&path)?;
    path.try_exists().map_err(state::io)
}

fn private_child(path: &Path) -> Result<Directory, CandidateError> {
    fs::DirBuilder::new()
        .mode(0o700)
        .create(path)
        .map_err(state::io)?;
    state::check_private_directory(path)?;
    Directory::read(path)
}

pub(super) enum Access {
    Create,
    Existing,
    Observe(Duration),
}

impl Access {
    pub(super) fn for_action(action: &str, timeout_ms: u64) -> Self {
        match action {
            "ps" | "logs" => Self::Observe(Duration::from_millis(timeout_ms.min(1000))),
            _ => Self::Existing,
        }
    }
}

impl Enrollment {
    pub(super) fn open(
        candidate: &Candidate,
        scope: &Scope,
        access: Access,
    ) -> Result<Self, CandidateError> {
        let root = project_root(candidate, scope)?;
        let id = format!("d{}", &scope.owner[..16]);
        let stack = project_stack_dir(candidate, &id)?;
        let receipt = root.join("owner.json");
        let project = Directory::read(&scope.project)?;
        let lease = match access {
            Access::Create => {
                state::private_directory(root.parent().ok_or_else(invalid)?)?;
                private_child(&root)?;
                state::Lock::acquire(&root)?
            }
            Access::Existing => state::Lock::acquire_existing(&root)?,
            Access::Observe(wait) => {
                // A follow and a status refresh can overlap. Wait only for the
                // lease, then revalidate both paths before reading the owner.
                let lease = state::Lock::acquire_existing_waiting(&root, wait)?;
                lease.verify_path(&root)?;
                if project_root(candidate, scope)? != root
                    || Directory::read(&scope.project)? != project
                {
                    return Err(changed());
                }
                lease
            }
        };
        let owner = if matches!(access, Access::Create) {
            state::private_directory(stack.parent().ok_or_else(invalid)?)?;
            let owner = Owner {
                version: 1,
                namespace: scope.namespace.clone(),
                token: scope.owner.clone(),
                run: None,
                project,
                stack: private_child(&stack)?,
                volumes: BTreeMap::new(),
                phase: Phase::Idle,
                boot: None,
                plan: None,
                execution: None,
                https: false,
                services: vec![],
                completed: vec![],
                routes: vec![],
                exposed: BTreeMap::new(),
                published: BTreeMap::new(),
            };
            state::write(&receipt, &owner)?;
            owner
        } else {
            state::check_private_directory(&stack)?;
            let owner: Owner = state::read(&receipt)?;
            if owner.version != 1
                || owner.token != scope.owner
                || owner.namespace != scope.namespace
                || owner.project != project
                || owner.stack != Directory::read(&stack)?
                || owner.volumes.len() > 64
                || (owner.phase == Phase::Running && owner.boot.is_none())
                || (owner.phase == Phase::Idle && owner.boot.is_some())
            {
                return Err(changed());
            }
            owner
        };
        Ok(Self {
            _lease: lease,
            root,
            stack,
            owner,
            id,
        })
    }

    pub fn save(&self) -> Result<(), CandidateError> {
        self._lease.verify_path(&self.root)?;
        if self.owner.stack != Directory::read(&self.stack)? {
            return Err(changed());
        }
        state::write(&self.root.join("owner.json"), &self.owner)
    }

    /// The digest is a filename only. Authorization also requires the exact
    /// directory identity the host created before the first boot.
    fn volume(
        &mut self,
        name: &str,
        guest: GuestOwner,
        create: bool,
    ) -> Result<PathBuf, CandidateError> {
        let key = format!("{:x}", crate::Hex(Sha256::digest(name.as_bytes())));
        let path = self.root.join(format!("volume-{key}"));
        match self.owner.volumes.get(name) {
            Some(expected)
                if Directory::read(&path)? == expected.directory
                    && guest.uid == expected.guest.uid => {}
            Some(_) => return Err(changed()),
            None if create && self.owner.volumes.len() < 64 => {
                let directory = private_child(&path)?;
                guest.initialize(&path, &directory)?;
                self.owner
                    .volumes
                    .insert(name.to_owned(), Volume { directory, guest });
                self.save()?;
            }
            None => return Err(changed()),
        }
        Ok(path)
    }

    /// `watched` is the project directory when guest watchers should see host edits. Only
    /// binds are watched, read-only ones too: the host can still edit those. The guest is
    /// the only writer of a named volume.
    pub fn shares(
        &mut self,
        shares: &[Share],
        services: &[CompiledStackService],
        create: bool,
        watched: Option<&Path>,
    ) -> Result<Vec<ShareMountSpec>, CandidateError> {
        let watched = watched
            .map(|root| root.to_str().ok_or_else(invalid))
            .transpose()?;
        let mut result = Vec::new();
        for (index, share) in shares.iter().enumerate() {
            let guest_path = format!("/mnt/shares/h{index}");
            let path = match &share.source {
                Source::Volume(name) => {
                    self.volume(name, GuestOwner::for_volume(services, &guest_path)?, create)?
                }
                Source::Bind(path) => {
                    Directory::read(path)?;
                    path.clone()
                }
            };
            result.push(ShareMountSpec {
                tag: format!("h{index}"),
                guest_path,
                host_path: path.to_str().ok_or_else(invalid)?.to_owned(),
                read_only: share.readonly,
                hot_reload_root: match &share.source {
                    Source::Bind(_) => watched.map(str::to_owned),
                    Source::Volume(_) => None,
                },
            });
        }
        Ok(result)
    }
}
