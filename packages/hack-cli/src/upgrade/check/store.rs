//! Audit every registered reader of a shared file with the key it actually
//! selects. A valid global key alone does not prove that an override opens it.
use super::{Context, Finding, Status, registry};
use crate::{
    config::BackendPurpose,
    secrets::store::{
        configured_paths,
        inspection::{self, KeyState},
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    os::unix::fs::MetadataExt,
    path::Path,
};

fn global(status: Status, text: impl Into<String>) -> Finding {
    Finding::new("secret-store", status, text)
}

fn same(a: &Path, b: &Path) -> bool {
    a == b
        || matches!((a.metadata(),b.metadata()),(Ok(x),Ok(y)) if x.dev()==y.dev()&&x.ino()==y.ino())
}

pub(super) fn project(ctx: &Context<'_>, root: &str, dir: &Path) -> Option<Finding> {
    let (store, key) = configured_paths(ctx.global, Some(dir), BackendPurpose::FindOpener)??;
    if configured_paths(ctx.global, None, BackendPurpose::FindOpener)
        .flatten()
        .is_some_and(|(global, _)| same(&global, &store))
        || !inspection::uses(ctx.global, dir)
    {
        return None;
    }
    let new = |status, text| Finding::new("project-store", status, text);
    let doctor = |status, text| new(status, text).args(&["doctor", "--path", root]);
    Some(match inspection::inspect(&store,&key,ctx.signal){
        KeyState::Absent=>new(Status::Ok,"Its own secret store file does not exist (nothing stored)."),
        KeyState::Opens{..}=>new(Status::Ok,"Its own secret store opens with the key it selects."),
        KeyState::Unreadable=>doctor(Status::Incomplete,"Its own secret store file cannot be read, so whether its secrets can be read is unknown."),
        KeyState::Uninspected=>doctor(Status::Incomplete,"Its own secret store's key file is missing; the OS keychain may hold the key, but it was not asked (asking can prompt)."),
        KeyState::Refused(msg)=>doctor(Status::Blocker,"Its own secret store's key is refused at runtime (a link, readable by others, or tracked by Git), so its secrets cannot be read or migrated.").action(msg),
        _=>doctor(Status::Blocker,"Its own secret store does not open with the key it selects, so its secrets cannot be read or migrated.").action("Restore the store's key file (or set HACK_SECRETS_FILE_KEY), or retire the store with hack secrets retire-store --path <project root> --allow-unchecked."),
    })
}

#[derive(Default)]
struct Readers {
    unknown: bool,
    opening: BTreeSet<String>,
    failing: BTreeSet<String>,
    uncertain: BTreeSet<String>,
}

fn names(set: &BTreeSet<String>) -> String {
    set.iter().cloned().collect::<Vec<_>>().join(", ")
}

impl Readers {
    fn collect(ctx: &Context<'_>, store: &Path, key: &Path, state: &KeyState) -> Self {
        let mut result = Self::default();
        let Some(list) = registry::read(&ctx.global.with_file_name("projects.json")) else {
            result.unknown = true;
            return result;
        };
        result.unknown = list.rejected > 0;
        let mut cache = BTreeMap::from([(key.to_owned(), state.clone())]);
        for c in list.registered {
            if ctx.expired() {
                result.unknown = true;
                break;
            }
            if !c.dir.is_dir() {
                result.unknown = true;
                continue;
            }
            let Some(location) =
                configured_paths(ctx.global, Some(&c.dir), BackendPurpose::FindOpener)
            else {
                result.unknown = true;
                continue;
            };
            let Some((own, path)) = location else {
                continue;
            };
            if !same(store, &own) || !inspection::uses(ctx.global, &c.dir) {
                continue;
            }
            let status = cache
                .entry(path.clone())
                .or_insert_with(|| inspection::inspect(store, &path, ctx.signal));
            let group = match status {
                KeyState::Opens { .. } => &mut result.opening,
                KeyState::Unreadable | KeyState::Uninspected => &mut result.uncertain,
                _ => &mut result.failing,
            };
            group.insert(c.name);
        }
        result
    }

    fn result(&self, state: KeyState, note: &str) -> Finding {
        let doctor = |status, text: String| global(status, text).args(&["doctor"]);
        let opening = names(&self.opening);
        let failing = names(&self.failing);
        let uncertain = self.unknown || !self.uncertain.is_empty();
        if let KeyState::Opens { env } = state
            && !self.failing.is_empty()
        {
            let source = if env {
                "HACK_SECRETS_FILE_KEY"
            } else {
                "its key file"
            };
            let verb = if self.failing.len() == 1 {
                "selects"
            } else {
                "select"
            };
            return doctor(Status::Blocker,format!("The global secret store opens with {source}, but not with the key {failing} {verb} (their own encryptedFile.keyPath)."))
                .action(format!("Give {failing} the key that opens the store, or remove their own keyPath to use the global key."));
        }
        if self.failing.is_empty() && uncertain {
            let who = if self.uncertain.is_empty() {
                "some registered checkouts could not be checked".into()
            } else {
                format!(
                    "the key of {} could not be established (the OS keychain was not asked, or the key file cannot be read)",
                    names(&self.uncertain)
                )
            };
            return doctor(
                Status::Incomplete,
                format!(
                    "Whether every project that reads the global secret store can open it is unknown: {who}."
                ),
            );
        }
        if let KeyState::Opens { env } = state {
            let source = if env {
                "HACK_SECRETS_FILE_KEY from this shell"
            } else {
                "its key file"
            };
            let every = if self.opening.is_empty() {
                String::new()
            } else {
                format!(", and with the key of every project that reads it ({opening})")
            };
            return global(
                Status::Ok,
                format!("The global secret store opens with {source}{every}.{note}"),
            );
        }
        if self.failing.is_empty() && !self.opening.is_empty() {
            return doctor(
                Status::Warn,
                format!(
                    "The global secret store's own key does not open it, but every registered project that reads it ({opening}) opens it with its own key.{note}"
                ),
            );
        }
        if !self.opening.is_empty() || uncertain {
            let end = if self.opening.len() == 1 { "s" } else { "" };
            let suffix = if self.failing.len() == 1 { "" } else { "s" };
            let (others, action) = if self.opening.is_empty() {
                (", and other readers' keys could not be established".into(),"Run doctor (the command above) to establish every reader's key before retiring or replacing the store.".into())
            } else {
                (
                    format!(", though {opening} open{end} it with another key"),
                    format!(
                        "Give {failing} the key that opens the store (the keyPath {opening} use{end}), or HACK_SECRETS_FILE_KEY."
                    ),
                )
            };
            return doctor(Status::Blocker,format!("The global secret store does not open with the key{suffix} of {failing}{others}.")).action(action);
        }
        let (status, used) = if self.failing.is_empty() {
            (Status::Warn, " No registered project reads it.".into())
        } else {
            (Status::Blocker, format!(" Read by: {failing}."))
        };
        match state{
            KeyState::Refused(msg)=>doctor(status,format!("The global secret store's key is refused at runtime (a link, readable by others, or tracked by Git).{used}")).action(msg),
            KeyState::Wrong{env:true}=>global(status,format!("HACK_SECRETS_FILE_KEY in this shell does not open the global secret store.{used}")).action("Unset HACK_SECRETS_FILE_KEY or set it to the store's key, then rerun the upgrade check."),
            _=>{
                let why=if matches!(state,KeyState::Missing){"has no key file (and the keychain fallback is off)"}else{"does not open with its key file"};
                global(status,format!("The global secret store {why}.{used}{note}")).args(&["secrets","retire-store","--allow-unchecked"]).action("Or restore the store's key file (or set HACK_SECRETS_FILE_KEY) instead of retiring it.")
            },
        }
    }
}

pub(super) fn inspect(ctx: &Context<'_>) -> Finding {
    let Some(location) = configured_paths(ctx.global, None, BackendPurpose::FindOpener) else {
        return global(Status::Incomplete,"The global config that selects the secret store cannot be read; the store was not checked.").args(&["doctor"]);
    };
    let Some((store, key)) = location else {
        return global(
            Status::Ok,
            "Secrets use the OS keychain; no file store to check.",
        );
    };
    let n = inspection::retired(&store).len();
    let note = if n == 0 {
        String::new()
    } else {
        format!(" {n} retired store archive(s) are kept beside it.")
    };
    match inspection::inspect(&store,&key,ctx.signal){
        KeyState::Absent=>global(Status::Ok,format!("No global secret store file (nothing is stored in it).{note}")),
        KeyState::Unreadable=>global(Status::Incomplete,"The global secret store file cannot be read, so its state is unknown.").args(&["doctor"]),
        KeyState::Uninspected=>global(Status::Incomplete,"The global secret store's key file is missing; the OS keychain may hold its key, but it was not asked (asking can prompt).").args(&["doctor"]).action("Doctor (the command above) asks the OS keychain and reports whether the key is there."),
        state=>Readers::collect(ctx,&store,&key,&state).result(state,&note),
    }
}
