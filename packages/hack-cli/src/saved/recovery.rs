//! Distinguish the authored pool's recovery journal from a Direct VM owner.
//! This only selects the existing handler. It must re-admit every record
//! and lock before inspecting the runtime, retiring files or starting work.
use super::*;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    scope: String,
    record: Value,
}

fn matches_file(identity: &Value, file: &Record) -> bool {
    identity["dev"] == file.before.dev()
        && identity["ino"] == file.before.ino()
        && identity["sha256"] == format!("{:x}", Hex(Sha256::digest(file.contents())))
}

pub(crate) fn pool(
    project: &Project,
    home: &Path,
    branch: Option<&str>,
    prefix: &Path,
    starting: bool,
) -> Option<()> {
    let intent = prefix.with_extension("json.recovery.json");
    let ready = prefix.with_extension("json");
    let lock = prefix.with_extension("lock");
    if absent(&intent) {
        return (!starting && absent(&ready) && absent(&lock)).then_some(());
    }
    let journal = Record::read(&intent, RECORD_LIMIT)?;
    let Journal { scope, record } = serde_json::from_slice(journal.contents()).ok()?;
    // The pool binds the intent to the serialized identity, including the
    // original directory inodes. The Ready envelope uses that identity directly.
    let dirs = [
        Directory::hold(&project.root, false)?,
        Directory::hold(&project.dir, false)?,
        Directory::hold(home, true)?,
    ];
    let expected = Scope {
        project_root: project.root.clone(),
        project_dir: project.dir.clone(),
        native_home: home.into(),
        branch: serde_json::to_value(branch).ok()?,
        directories: dirs.each_ref().map(|d| d.id.clone()),
    };
    if scope != serde_json::to_string(&expected).ok()?
        || record["kind"] != "native-authored-project-recovery"
        || !matches!(record["version"].as_u64(), Some(1..=3))
        || !absent(&prefix.with_extension("json.recovery.json.pending"))
    {
        return None;
    }
    if starting {
        // Only startup may archive committed history (recoveryCompleted
        // in native-authored-project-recovery.ts). Never replay an attempt.
        if record["phase"] != "complete"
            || record["lease_releasing"] != true
            || record["mutation_releasing"] != true
            || record.get("next_lease") != Some(&Value::Null)
            || record.get("next_mutation") != Some(&Value::Null)
            || !absent(&ready)
            || !absent(&lock)
            || !absent(&prefix.with_extension("start.json"))
        {
            return None;
        }
    } else {
        if !absent(&ready) {
            let file = Record::read(&ready, RECORD_LIMIT)?;
            let run: Stored<Ready> = serde_json::from_slice(file.contents()).ok()?;
            if run.record.version != 2
                || run.record.kind != "native-authored-project-run"
                || serde_json::to_string(&run.scope).ok()? != scope
                || !matches_file(&record["ready"]["identity"], &file)
            {
                return None;
            }
            file.unchanged()?;
        }
        if !absent(&lock) {
            let held = Directory::hold(&lock, true)?;
            let matches = |claim: &Value| {
                claim["directory"]["dev"] == held.id.dev && claim["directory"]["ino"] == held.id.ino
            };
            let path = lock.join("owner");
            if absent(&path) {
                // Release removes the owner before the directory. Only a
                // recorded release can explain this exact empty directory.
                if record["mutation_releasing"] != true
                    || !matches(&record["mutation"])
                    || std::fs::read_dir(&lock).ok()?.next().is_some()
                {
                    return None;
                }
            } else {
                let owner = Record::read(&path, 1024)?;
                if !["mutation", "next_mutation"].iter().any(|key| {
                    let claim = &record[*key];
                    matches(claim) && matches_file(&claim["file"], &owner)
                }) {
                    return None;
                }
                owner.unchanged()?;
            }
            held.check()?;
        }
    }
    for dir in dirs {
        dir.check()?;
    }
    journal.unchanged()
}
