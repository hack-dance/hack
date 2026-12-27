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
    stop: Option<Box<StopStatus>>,
}

impl<T> Snapshot<T> {
    fn absent() -> Self {
        Self {
            state: State::Absent,
            receipt: None,
            stop: None,
        }
    }
}

// Status keeps the instant of its original observation, including pending.
// A concurrent stop can finish between two Docker reads. Only the matching
// final receipt and release of the same writer can cross that boundary.
#[derive(PartialEq)]
struct StopStatus {
    writer: Option<(Id, Id, [u8; 32])>,
    settled: [u8; 32],
}

impl StopStatus {
    fn accepts_completion(&self, next: &Self) -> bool {
        self.writer.is_some()
            && (next.writer.is_none() || self.writer == next.writer)
            && self.settled == next.settled
    }
}

impl Snapshot {
    pub(crate) fn status_matches(&self, mut next: Self) -> bool {
        if self == &next {
            return true;
        }
        let (Some(start), Some(end)) = (&self.stop, &next.stop) else {
            return false;
        };
        let (State::Generation(prior), State::Generation(latest)) = (&self.state, &mut next.state)
        else {
            return false;
        };
        if !start.accepts_completion(end) || !latest.stopped || latest.pending.is_some() {
            return false;
        }
        // A writer releasing an already completed stop cannot replace the
        // receipt again. Check every other generation field and pinned inode.
        if prior.stopped {
            return self.receipt == next.receipt && prior == latest;
        }
        latest.stopped = false;
        latest.pending.clone_from(&prior.pending);
        prior == latest
    }
}

#[derive(Clone, Copy)]
enum Access<'a> {
    Idle,
    Status,
    Writer(&'a super::Lease),
}

#[derive(Clone, Copy)]
struct Instance<'a> {
    branch: Option<&'a str>,
    signal: &'a AtomicUsize,
    access: Access<'a>,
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
            access: Access::Idle,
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
            access: Access::Idle,
        }),
    )
}

/// Read the service inventory for ps, logs and a stop that keeps all
/// storage. Starting workloads, exec and data removal use a separate decoder.
pub(crate) fn observe_services(
    root: &Path,
    branch: Option<&str>,
    signal: &AtomicUsize,
    status_only: bool,
) -> Option<Snapshot> {
    select::<generation::ServiceRead>(
        root,
        Some(Instance {
            branch,
            signal,
            access: if status_only {
                Access::Status
            } else {
                Access::Idle
            },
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
        identity.load::<T>(&path, instance.access)?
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

// Restrict concurrent reads to a normal down of the published generation.
// The regular decoder still verifies the complete receipt and manifest.
fn settled_receipt(mut row: Value) -> Option<[u8; 32]> {
    if !generation::ServiceRead::supported(&row) || !row["beforeHooks"].is_null() {
        return None;
    }
    let pending = &row["pending"];
    if row["stopped"] == false
        && pending["operation"] == "down"
        && pending.get("recoveryToken").is_none()
    {
        row["pending"] = Value::Null;
        row["stopped"] = true.into();
    } else if row["stopped"] != true || !pending.is_null() {
        return None;
    }
    Some(Sha256::digest(serde_json::to_vec(&row).ok()?).into())
}

impl Location<'_> {
    fn load<T: Decode>(&self, path: &Path, access: Access<'_>) -> Option<Snapshot<T::Record>> {
        let held = [
            Directory::hold(path, true)?,
            Directory::hold(&path.join("generations"), true)?,
            Directory::hold(&path.join("leases"), true)?,
        ];
        let lock = path.join("mutation.lock");
        let recovery = path.join("recovery.lock");
        // Like the TypeScript status reader, ps can lease the generation a
        // stop is draining. Never infer that the service has already stopped.
        let observer = if matches!(access, Access::Status) && !absent(&lock) {
            Some(super::lease::observe_mutation(&lock)?)
        } else {
            None
        };
        let check = || {
            if let Access::Writer(lease) = access {
                return lease.check();
            }
            absent(&recovery).then_some(())?;
            if let Some((dir, owner)) = &observer {
                dir.check()?;
                owner.unchanged()
            } else {
                absent(&lock).then_some(())
            }
        };
        check()?;
        let git = marker(&self.project.path)?;
        let file = path.join("receipt.json");
        let saved = if let Some(record) = Record::read(&file, RECORD_LIMIT) {
            let bytes = record.contents();
            let mut stop = None;
            let state = match serde_json::from_slice::<Value>(bytes) {
                Ok(value) => {
                    let state = self.state::<T>(&value, &git, path, &held[2])?;
                    if matches!(access, Access::Status) && matches!(state, State::Generation(_)) {
                        stop = settled_receipt(value).map(|settled| {
                            let writer = observer.as_ref().map(|(dir, owner)| {
                                (
                                    dir.id.clone(),
                                    Id::from(owner.observed()),
                                    Sha256::digest(owner.contents()).into(),
                                )
                            });
                            Box::new(StopStatus { writer, settled })
                        });
                    }
                    state
                }
                Err(_) => State::Invalid,
            };
            let receipt = Some((Id::from(record.observed()), Sha256::digest(bytes).into()));
            record.unchanged()?;
            Snapshot {
                state,
                receipt,
                stop,
            }
        } else {
            Snapshot {
                stop: None,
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
        check()?;
        if observer.is_some() && saved.stop.is_none() {
            return None;
        }
        (marker(&self.project.path)? == git).then_some(saved)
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

#[test]
fn concurrent_status_accepts_release_but_not_a_replacement_writer_or_other_receipt() {
    let status = |writer: Option<u8>, value| StopStatus {
        writer: writer.map(|x| (Id { dev: 1, ino: 2 }, Id { dev: 1, ino: 3 }, [x; 32])),
        settled: [value; 32],
    };
    let start = status(Some(1), 2);
    let released = status(None, 2);
    assert!(start.accepts_completion(&start));
    assert!(start.accepts_completion(&released));
    assert!(!start.accepts_completion(&status(Some(3), 2)));
    assert!(!start.accepts_completion(&status(None, 3)));
    assert!(!released.accepts_completion(&start));
}

#[test]
fn concurrent_status_only_observes_a_normal_stop_of_the_current_generation() {
    let row = json!({
        "version": 4, "stopped": false, "beforeHooks": null,
        "current":{"generationId":"one"},
        "pending":{"operation":"down","generationId":"one"}
    });
    let digest = settled_receipt(row.clone()).unwrap();
    let mut done = row.clone();
    done["pending"] = Value::Null;
    done["stopped"] = true.into();
    assert_eq!(settled_receipt(done.clone()), Some(digest));
    done["current"]["generationId"] = "two".into();
    assert_ne!(settled_receipt(done), Some(digest));
    for (field, value) in [
        ("version", json!(3)),
        ("stopped", json!(true)),
        ("beforeHooks", json!({"phase":"down-before"})),
        ("current", Value::Null),
        ("pending", Value::Null),
        (
            "pending",
            json!({"operation":"restart","generationId":"one"}),
        ),
        ("pending", json!({"operation":"down","generationId":"two"})),
        (
            "pending",
            json!({"operation":"down","generationId":"one","recoveryToken":"claim"}),
        ),
    ] {
        let mut changed = row.clone();
        changed[field] = value;
        assert!(settled_receipt(changed).is_none());
    }
}
