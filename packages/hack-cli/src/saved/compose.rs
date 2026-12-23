//! A saved Compose generation belongs to an exact checkout and branch.
//! Never mistake an unreadable receipt, an interrupted hook, or a retained
//! generation for proof that an instance has never been started.
pub(crate) mod build;
mod generation;
pub(crate) mod routing;
pub(crate) use generation::SavedRoutes;
pub(crate) use routing::OpenError;
mod mutation;
pub(crate) mod network;
pub(crate) mod source;
mod volumes;
use super::{Directory, Id, RECORD_LIMIT, Record, absent};
pub(crate) use generation::{Generation, HookPhase};
use hack_runtime_core::Hex;
pub(crate) use mutation::{Launch, Mutation, Slot};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{path::Path, sync::atomic::AtomicUsize};

#[derive(PartialEq)]
pub(crate) enum State<T = Generation> {
    Absent,
    Invalid,
    InvalidRouting,
    MissingReceipt,
    Generation(Box<T>),
    Vacant { project: String, before: bool },
}

// The content digest also pins the private owner identity, which must never
// be copied into the result, logs, or compatibility arguments.
#[derive(PartialEq)]
pub(crate) struct Snapshot<T = Generation> {
    pub state: State<T>,
    receipt: Option<(Id, [u8; 32])>,
}

impl<T> Snapshot<T> {
    fn absent() -> Self {
        Self {
            state: State::Absent,
            receipt: None,
        }
    }
}

#[derive(Clone, Copy)]
struct Instance<'a> {
    branch: Option<&'a str>,
    signal: &'a AtomicUsize,
    writer: Option<&'a super::Lease>,
}

// The lease and checkout checks are the same for all readers. A saved address
// cannot be used as the engine-bound proof needed for a Docker operation.
trait Decode {
    const READ_VOLUMES: bool = false;
    type Record;
    fn select(path: &Path, leases: &Directory, row: &Value) -> Option<State<Self::Record>>;
}

pub(crate) fn inspect_routes(
    root: &Path,
    branch: Option<&str>,
    signal: &AtomicUsize,
) -> Option<Snapshot<SavedRoutes>> {
    select::<SavedRoutes>(
        root,
        Some(Instance {
            branch,
            signal,
            writer: None,
        }),
    )
}

/// Decode saved route evidence. Mutation still requires a writer lease
/// and independent proof of claims and ingress identity.
pub(crate) fn observe(root: &Path, branch: Option<&str>, signal: &AtomicUsize) -> Option<Snapshot> {
    select::<Generation>(
        root,
        Some(Instance {
            branch,
            signal,
            writer: None,
        }),
    )
}

/// Read the service inventory for ps, logs and a stop that keeps all
/// storage. Starting workloads, exec and data removal use a separate decoder.
pub(crate) fn observe_services(
    root: &Path,
    branch: Option<&str>,
    signal: &AtomicUsize,
) -> Option<Snapshot> {
    select::<generation::ServiceRead>(
        root,
        Some(Instance {
            branch,
            signal,
            writer: None,
        }),
    )
}

// Selecting the default engine requires an entirely absent store. A saved
// but vacant instance is not a reason to change the user's engine.
pub fn no_compose_store(root: &Path) -> Option<()> {
    select::<Generation>(root, None).map(|_| ())
}

fn select<T: Decode>(root: &Path, instance: Option<Instance<'_>>) -> Option<Snapshot<T::Record>> {
    let project = Directory::hold(root, false)?;
    let project_dir = root.join(".hack");
    let dir = Directory::hold(&project_dir, false)?;
    let marker = root.join(".git");
    // The default-engine recheck has no selected Compose instance.
    // It still needs the same bidirectional Git proof as inventory.
    let idle_signal = AtomicUsize::new(0);
    let linked = if absent(&marker) || marker.symlink_metadata().ok()?.is_dir() {
        None
    } else {
        let signal = instance.as_ref().map_or(&idle_signal, |i| i.signal);
        if !marker.symlink_metadata().ok()?.is_file() {
            return None;
        }
        let checkout = crate::worktree::linked(root, signal)??;
        if !absent(
            &checkout
                .primary
                .join(".hack/.internal/legacy-compose-adoption-v1"),
        ) {
            return None;
        }
        Some((checkout, signal))
    };
    let mut snapshot = Snapshot::absent();
    let internal = project_dir.join(".internal");
    if absent(&internal) {
        absent(&internal).then_some(())?;
    } else {
        let held = Directory::hold(&internal, false)?;
        let adoption = internal.join("legacy-compose-adoption-v1");
        absent(&adoption).then_some(())?;
        let store = internal.join("native-compose");
        if !absent(&store) {
            let primary = linked
                .as_ref()
                .map_or(root, |(work, _)| work.primary.as_path());
            snapshot = read_instance::<T>(&store, &project, &dir, primary, instance?)?;
        }
        absent(&adoption).then_some(())?;
        held.check()?;
    }
    if let Some((checkout, signal)) = linked {
        checkout.unchanged(root, signal).then_some(())?;
        absent(
            &checkout
                .primary
                .join(".hack/.internal/legacy-compose-adoption-v1"),
        )
        .then_some(())?;
    }
    project.check()?;
    dir.check()?;
    Some(snapshot)
}

fn instance_name(project: &Directory, branch: Option<&str>) -> Option<String> {
    const MAX_SAFE_INTEGER: u64 = (1_u64 << 53) - 1;
    let Id { dev, ino } = &project.id;
    if *dev > MAX_SAFE_INTEGER || *ino > MAX_SAFE_INTEGER {
        return None;
    }
    let bytes = serde_json::to_vec(&(project.path.to_str()?, dev, ino, branch)).ok()?;
    Some(format!("{:x}", Hex(Sha256::digest(bytes))))
}
fn read_instance<T: Decode>(
    store: &Path,
    project: &Directory,
    project_dir: &Directory,
    primary: &Path,
    instance: Instance<'_>,
) -> Option<Snapshot<T::Record>> {
    let branch = instance.branch;
    // Match nativeComposeInstanceId in the TypeScript generation store.
    // Its fs.Stat fields are Numbers. A rounded inode could select the
    // wrong directory, so leave those stores with their original reader.
    let name = instance_name(project, branch)?;
    let dir = Directory::hold(store, true)?;
    let ignore = Record::read(&store.join(".gitignore"), 2)?;
    if ignore.contents() != b"*\n" {
        return None;
    }

    let path = store.join(&name);
    let snapshot = if absent(&path) {
        Snapshot::absent()
    } else {
        let identity = Location {
            project,
            project_dir,
            primary,
            branch,
            name: &name,
        };
        identity.load::<T>(&path, instance.writer)?
    };
    ignore.unchanged()?;
    dir.check()?;
    if matches!(snapshot.state, State::Absent) {
        absent(&path).then_some(())?;
    }
    Some(snapshot)
}

struct Location<'a> {
    project: &'a Directory,
    project_dir: &'a Directory,
    primary: &'a Path,
    branch: Option<&'a str>,
    name: &'a str,
}

fn hexadecimal(v: &Value, len: usize) -> bool {
    v.as_str().is_some_and(|s| {
        s.len() == len
            && s.bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    })
}

fn marker(root: &Path) -> Option<Option<Id>> {
    let path = root.join(".git");
    if absent(&path) {
        return Some(None);
    }
    Some(Some(Id::from(&path.symlink_metadata().ok()?)))
}

impl Location<'_> {
    fn load<T: Decode>(
        &self,
        path: &Path,
        writer: Option<&super::Lease>,
    ) -> Option<Snapshot<T::Record>> {
        let held = [
            Directory::hold(path, true)?,
            Directory::hold(&path.join("generations"), true)?,
            Directory::hold(&path.join("leases"), true)?,
        ];
        // A lock owner or interrupted recovery can still be changing the receipt.
        let idle = || {
            if let Some(lease) = writer {
                return lease.check().is_some();
            }
            ["mutation.lock", "recovery.lock"]
                .iter()
                .all(|name| absent(&path.join(name)))
        };
        if !idle() {
            return None;
        }
        let git = marker(&self.project.path)?;
        let file = path.join("receipt.json");
        let saved = if let Some(record) = Record::read(&file, RECORD_LIMIT) {
            let bytes = record.contents();
            let state = match serde_json::from_slice::<Value>(bytes) {
                Ok(value) => self.state::<T>(&value, &git, path, &held[2])?,
                Err(_) => State::Invalid,
            };
            let receipt = Some((Id::from(record.observed()), Sha256::digest(bytes).into()));
            record.unchanged()?;
            Snapshot { state, receipt }
        } else {
            Snapshot {
                state: if absent(&file) {
                    State::MissingReceipt
                } else {
                    State::Invalid
                },
                receipt: None,
            }
        };
        for dir in held {
            dir.check()?;
        }
        (idle() && marker(&self.project.path)? == git).then_some(saved)
    }

    fn state<T: Decode>(
        &self,
        value: &Value,
        git: &Option<Id>,
        path: &Path,
        lease_dir: &Directory,
    ) -> Option<State<T::Record>> {
        let Some(row) = value.as_object() else {
            return Some(State::Invalid);
        };
        let project = format!("hack-nc-{}", &self.name[..32]);
        let owner = &value["identity"]["ownerToken"];
        if !hexadecimal(owner, 32)
            || value["identity"]
                != json!({
                    "checkoutRoot":self.project.path,"repositoryRoot":self.primary,
                    "instance":self.branch,"instanceId":self.name,
                    "composeProject":project,"ownerToken":owner
                })
            || value["checkout"]
                != json!({
                    "dev":self.project.id.dev,"ino":self.project.id.ino,
                    "projectDirectory":self.project_dir.id,"gitMarker":git
                })
        {
            return Some(State::Invalid);
        }
        if !matches!(value["version"].as_u64(), Some(1..=4))
            || !value["stopped"].is_boolean()
            || !row.contains_key("current")
            || !row.contains_key("pending")
        {
            return Some(State::Invalid);
        }

        let wrapped = value["version"] == 4;
        let version = if wrapped {
            let engine = &value["engine"];
            if !hexadecimal(&engine["daemon"], 64)
                || !hexadecimal(&engine["selection"], 64)
                || engine.as_object()?.len() != 2
                || !row.contains_key("beforeHooks")
            {
                return Some(State::Invalid);
            }
            value["stateVersion"].as_u64()?
        } else {
            value["version"].as_u64()?
        };
        let read_storage = T::READ_VOLUMES
            && generation::ServiceRead::supported(value)
            && value["storage"].is_array();
        let fields = match version {
            1 => 6 + usize::from(row.contains_key("beforeHooks")),
            2 if row.contains_key("beforeHooks")
                && (value["storage"] == json!([]) || read_storage) =>
            {
                8
            }
            3 if read_storage && value["storageWitnesses"].is_array() => 9,
            _ => return None,
        };
        if row.len() != fields + if wrapped { 2 } else { 0 } {
            return Some(State::Invalid);
        }
        if !value["current"].is_null() || !value["pending"].is_null() {
            return T::select(path, lease_dir, value);
        }
        let intent = &value["beforeHooks"];
        if !intent.is_null() {
            let token = &intent["token"];
            if !hexadecimal(token, 32) {
                return Some(State::Invalid);
            }
            if intent != &json!({"token":token})
                && intent != &json!({"token":token,"phase":"before"})
            {
                return None;
            }
        }
        Some(State::Vacant {
            project,
            before: !intent.is_null(),
        })
    }
}

/// Report only a proven mode problem on the selected user's own directory.
/// Stop at the first unsafe component. Never follow a link, descend through
/// a rejected parent, read instance contents or repair any permissions.
pub(crate) fn private_mode_problem(
    root: &Path,
    branch: Option<&str>,
) -> Option<(std::path::PathBuf, u32)> {
    use std::os::unix::fs::MetadataExt;
    let project = Directory::hold(root, false)?;
    let project_dir = Directory::hold(&root.join(".hack"), false)?;
    let internal = Directory::hold(&root.join(".hack/.internal"), false)?;
    let store = internal.path.join("native-compose");
    let instance = store.join(instance_name(&project, branch)?);
    let mut parents = vec![project, project_dir, internal];
    for path in [
        store,
        instance.clone(),
        instance.join("generations"),
        instance.join("leases"),
    ] {
        let file = super::open(&path, libc::O_DIRECTORY)?;
        let held = file.metadata().ok()?;
        let named = path.symlink_metadata().ok()?;
        if !named.is_dir()
            || Id::from(&held) != Id::from(&named)
            || held.uid() != unsafe { libc::getuid() }
            || held.mode() != named.mode()
            || path.canonicalize().ok()? != path
        {
            return None;
        }
        let mode = held.mode() & 0o777;
        if mode != 0o700 {
            for parent in parents {
                parent.check()?;
            }
            return Some((path, mode));
        }
        parents.push(Directory::hold(&path, true)?);
    }
    None
}
