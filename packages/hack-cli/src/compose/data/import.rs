//! Verify every archive before writing any target. A completed import
//! is checked again, never replayed. Only this backup's unfinished,
//! labelled restore may be replaced.
use super::{
    archive::{self, Backup, Skip, Tree, Volume},
    helpers::Session,
    journal::{Journal, Lock, State},
    reach::Target,
    volumes::{self, Declaration, Identity, Plan},
    *,
};

use volumes::SOURCE;
const COMPLETE: &str =
    "the restore is not marked complete; rerunning hack data import replaces its own copy.";

#[derive(Serialize, Copy, Clone, PartialEq)]
#[serde(rename_all = "kebab-case")]
enum Kind {
    Created,
    Empty,
    ReplacedPartial,
    VerifiedComplete,
}
impl Kind {
    fn text(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Empty => "existing empty volume",
            Self::ReplacedPartial => "replaced an interrupted import",
            Self::VerifiedComplete => "already matches this backup",
        }
    }
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Restored {
    key: String,
    target: Kind,
    outcome: &'static str,
    entries: u64,
    excluded_sockets: u64,
    content_digest: String,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Import {
    schema: &'static str,
    backup: PathBuf,
    backup_id: String,
    source_project: String,
    source_branch: Option<String>,
    project: String,
    branch: Option<String>,
    volumes: Vec<Restored>,
    skipped: Vec<Skip>,
}
impl Import {
    pub fn show(&self, machine: bool) -> io::Result<ExitCode> {
        if machine {
            output::result(self)?;
        } else {
            let n = self
                .volumes
                .iter()
                .filter(|v| v.outcome == "restored")
                .count();
            let path = self.backup.display();
            let heading = if self.volumes.is_empty() {
                format!("Nothing to restore from {path}.")
            } else if n == 0 {
                format!("Nothing to restore: all volumes already match this backup ({path}):")
            } else {
                format!(
                    "Restored {n} volume{} from {path}:",
                    if n == 1 { "" } else { "s" }
                )
            };
            let mut lines = vec![heading];
            for v in &self.volumes {
                lines.push(format!(
                    "  {}  {}  {} verified{}",
                    v.key,
                    v.target.text(),
                    entries(v.entries),
                    sockets(v.excluded_sockets)
                ));
            }
            if !self.skipped.is_empty() {
                lines.push("Skipped:".into());
            }
            for v in &self.skipped {
                let why = if v.reason == "external" {
                    "external here, not managed by this project"
                } else {
                    "no longer declared by this project"
                };
                lines.push(format!("  {}  {why}", v.key));
            }
            output::text(&lines.join("\n"))?;
        }
        Ok(ExitCode::SUCCESS)
    }
}

#[derive(Serialize)]
struct Conflict<'a> {
    key: &'a str,
    reason: &'static str,
}
fn conflicts(all: &[Conflict]) -> Failure {
    let lines=all.iter().map(|v|{
        let key=v.key;
        match v.reason{
          "foreign"=>format!("the volume for {key} exists but its labels name another project or key, so Hack does not touch it"),
          "modified"=>format!("the volume for {key} was restored from this backup earlier but no longer matches it (it changed since)"),
          "unsupported_driver"=>format!("the volume for {key} is declared or created with a driver other than plain `local` or with driver_opts, and hack data import restores into plain local volumes only for now"),
          "changed"=>format!("the volume for {key} appeared or changed while this import prepared it (it is not the empty volume Hack validated or created with this backup's labels), so Hack wrote nothing to it"),
          _=>format!("the volume for {key} already holds data")
        }
    }).collect::<Vec<_>>().join("; ");
    Failure::new("E_DATA_TARGET_CONFLICT",format!("Refused to restore: {lines}. Hack never overwrites or deletes data: move the volume aside (find it with `docker volume ls --filter label=com.docker.compose.volume=<key>`), or back it up first with `hack data export`, then rerun. Nothing was written.")).detail(json!({"conflicts":all}))
}
fn changed(key: &str) -> Failure {
    conflicts(&[Conflict {
        key,
        reason: "changed",
    }])
}

struct Entry<'a> {
    volume: &'a Volume,
    declared: &'a Declaration,
    identity: Option<Identity>,
    journal: Journal,
    kind: Kind,
}
impl Entry<'_> {
    fn watch(&self) -> Target<'_> {
        Target {
            key: &self.volume.key,
            name: &self.declared.name,
            path: self.identity.as_ref().map_or("", |v| v.mountpoint.as_str()),
        }
    }
    fn classify(
        &mut self,
        session: &mut Session,
        plan: &Plan,
        backup: &Backup,
    ) -> Answer<Option<&'static str>> {
        if !self.declared.local {
            return Ok(Some("unsupported_driver"));
        }
        let key = &self.volume.key;
        let existing = session.client.inspect(&self.declared.name)?;
        let Some(v) = existing else {
            if self.identity.is_some() {
                return Err(changed(key));
            }
            return Ok(None);
        };
        if self.identity.as_ref().is_none_or(|old| !v.same(old)) {
            return Err(changed(key));
        }
        if !v.owned_by(&plan.project, key) {
            return Ok(Some("foreign"));
        }
        if !v.plain() {
            return Ok(Some("unsupported_driver"));
        }
        let state = self.journal.state(backup);
        let completed = state == Some(State::Complete);
        let matches = session.hold(
            key,
            &v,
            true,
            || changed(key),
            |held| {
                let value = if completed {
                    held.digest("nothing was changed.")?.matches(self.volume)
                } else {
                    empty(&held)?
                };
                if held
                    .unchanged("while it was being checked", "nothing was changed.")
                    .is_err()
                {
                    return Err(changed(key));
                }
                Ok(value)
            },
        )?;
        if completed {
            if !matches {
                return Ok(Some("modified"));
            }
            self.kind = Kind::VerifiedComplete;
        } else if matches {
            self.kind = Kind::Empty;
        } else if state.is_some() && v.labels[SOURCE] == backup.id {
            self.kind = Kind::ReplacedPartial;
        } else {
            return Ok(Some("not_empty"));
        }
        Ok(None)
    }
    fn create(&mut self, context: &mut Context, version: &str) -> Answer<()> {
        let session = &mut context.session;
        let key = &self.volume.key;
        let name = &self.declared.name;
        let project = &context.plan.project;
        let id = &context.backup.id;
        session.current()?;
        self.journal.current(context.lock)?;
        let reply = session.client.call(&[
            "volume",
            "create",
            "--label",
            &format!("{}={project}", volumes::PROJECT),
            "--label",
            &format!("{}={key}", volumes::VOLUME),
            "--label",
            &format!("com.docker.compose.version={version}"),
            "--label",
            &format!("{SOURCE}={id}"),
            name,
        ])?;
        if reply.code != 0 {
            return Err(reply.read_error("docker volume create"));
        }
        context.created.push(name.clone());
        let v = session
            .client
            .inspect(name)?
            .filter(|v| v.plain() && v.labels[SOURCE] == *id && v.owned_by(project, key))
            .ok_or_else(|| changed(key))?;
        session.reference(name,||volumes::changed(key,format!("The volume for {key} that this import just created was removed before Hack could take a reference to it, so nothing was written. Make sure nothing removes the project's volumes, then retry.")))?;
        v.check(
            session.client,
            key,
            "before Hack could take a reference to it",
            "nothing was written.",
        )?;
        self.identity = Some(v);
        Ok(())
    }
    fn restore(&mut self, context: &mut Context, version: &str) -> Answer<()> {
        if self.kind == Kind::Created {
            self.create(context, version)?;
        }
        let key = &self.volume.key;
        let v = self.identity.as_ref().ok_or_else(|| changed(key))?;
        let journal = &mut self.journal;
        let lock = context.lock;
        let backup = context.backup;
        let recoverable = self.kind != Kind::Empty;
        let note = if recoverable {
            format!(
                "the volume for {key} may hold a partial copy; rerunning hack data import replaces it."
            )
        } else {
            format!(
                "the volume for {key} may hold a partial copy without Hack's import label, so a rerun refuses it: remove that volume once you have checked it, then rerun."
            )
        };
        let step = context.session.step;
        let result = context.session.hold(
            key,
            v,
            false,
            || changed(key),
            |held| {
                if self.kind != Kind::ReplacedPartial && !empty(&held)? {
                    return Err(changed(key));
                }
                held.current()?;
                journal.write(lock, backup, State::Started)?;
                if self.kind == Kind::ReplacedPartial {
                    journal.current(lock)?;
                    held.unchanged("before the partial copy could be replaced", &note)?;
                    held.exec(
                        &["find", "/v", "-mindepth", "1", "-delete"],
                        "clear the earlier partial import in",
                        &note,
                    )?;
                }
                journal.current(lock)?;
                let reply = held.input(
                    &["tar", "--numeric-owner", "-xpf", "-", "-C", "/v"],
                    backup.file(key)?,
                )?;
                if reply.code != 0 {
                    journal.write(lock, backup, State::Failed)?;
                }
                reply.require(key, "restore", step, &note)?;
                held.exec(&["sync", "-f", "/v"], "flush the filesystem holding", &note)?;
                let restored = held.digest(&note)?;
                held.unchanged(
                    "while it was being restored",
                    &format!("the restore is not marked complete; {note}"),
                )?;
                Ok(restored)
            },
        )?;
        if !result.matches(self.volume) {
            journal.write(lock, backup, State::Failed)?;
            let advice = if recoverable {
                "Rerunning hack data import replaces this partial copy."
            } else {
                &note
            };
            return Err(Failure::new("E_UNEXPECTED",format!("The restored tree of the volume for {key} does not match the backup's content digest ({} entries, expected {}); the restore is marked failed and the volume was left as it is. {advice}",result.entries,self.volume.entries)).detail(json!({"key":key,"expected":self.volume.content_digest,"actual":result.digest})));
        }
        Ok(())
    }
    fn report(&self) -> Restored {
        let v = self.volume;
        Restored {
            key: v.key.clone(),
            target: self.kind,
            outcome: if self.kind == Kind::VerifiedComplete {
                "verified"
            } else {
                "restored"
            },
            entries: v.entries,
            excluded_sockets: v.excluded_sockets,
            content_digest: v.content_digest.clone(),
        }
    }
}

fn empty(held: &held::Held) -> Answer<bool> {
    Ok(held
        .exec(
            &["find", "/v", "-mindepth", "1", "-print", "-quit"],
            "inspect",
            "nothing was changed.",
        )?
        .trim()
        .is_empty())
}

struct Context<'a, 'b> {
    session: &'a mut Session<'b>,
    lock: &'a Lock<'a>,
    plan: &'a Plan,
    backup: &'a Backup,
    created: Vec<String>,
}
impl Context<'_, '_> {
    fn verify(&mut self) -> Answer<()> {
        let p = protocol();
        let args = [
            "--env",
            "BUN_RUNTIME_TRANSPILER_CACHE_PATH=0",
            "--entrypoint",
            "bun",
            &p.image,
            "-e",
            &p.archive,
        ];
        let note = "nothing was written to any volume.";
        for v in &self.backup.manifest.volumes {
            let file = self.backup.file(&v.key)?;
            self.session.tracked("-verify",&args,|session,id|{
             let result=session.stream_input(&["start","--attach","--interactive",id],file)?;
             if result.code==3{return Err(Failure::new("E_BACKUP_INVALID",format!("{} is not a readable backup archive. Nothing was written to any volume.",v.file)));}
             let text=result.require(&v.key,"verify the archive of",session.step,note)?;
             if !Tree::read(&text,&v.key,note)?.matches(v){
                 return Err(Failure::new("E_BACKUP_INVALID",format!("{} does not match the tree digest and entry count in manifest.json. Nothing was written to any volume.",v.file)));
             }
             Ok(())
          })?;
        }
        Ok(())
    }
    fn apply(&mut self, entries: &mut [Entry]) -> Answer<Vec<Restored>> {
        let session = &mut self.session;
        let project = &self.plan.project;
        for entry in &mut *entries {
            entry.identity = session.client.inspect(&entry.declared.name)?;
        }
        let observed = entries.iter().map(Entry::watch).collect::<Vec<_>>();
        session.idle(project,&observed,"The project is running, so its volumes cannot be restored safely; nothing was changed.")?;
        for entry in &*entries {
            if let Some(v) = &entry.identity {
                session.reference(&v.name, || changed(&entry.volume.key))?;
            }
        }
        for entry in &*entries {
            if let Some(v) = &entry.identity {
                v.check(
                    session.client,
                    &entry.volume.key,
                    "before Hack could take a reference to it",
                    "nothing was changed.",
                )
                .map_err(|_| changed(&entry.volume.key))?;
            }
        }
        let mut denied = Vec::new();
        for entry in &mut *entries {
            if let Some(reason) = entry.classify(session, self.plan, self.backup)? {
                denied.push(Conflict {
                    key: &entry.volume.key,
                    reason,
                });
            }
        }
        if !denied.is_empty() {
            return Err(conflicts(&denied));
        }
        self.verify()?;
        let version = if entries.iter().any(|e| e.kind == Kind::Created) {
            compose_version(self.session.client)?
        } else {
            String::new()
        };
        for entry in &mut *entries {
            if entry.kind != Kind::VerifiedComplete {
                entry.restore(self, &version)?;
            }
        }
        let watched = entries.iter().map(Entry::watch).collect::<Vec<_>>();
        self.session.idle(project,&watched,"A container started during the import, so the restore is not marked complete; rerunning hack data import after stopping it replaces its own copy.")?;
        self.session.finish(&watched, &self.created, COMPLETE)?;
        for entry in &*entries {
            if let Some(v) = &entry.identity {
                v.check(
                    self.session.client,
                    &entry.volume.key,
                    "after it was restored",
                    COMPLETE,
                )?;
            }
        }
        self.session.release_all()?;
        self.session.current()?;
        for entry in &mut *entries {
            if entry.kind != Kind::VerifiedComplete {
                entry
                    .journal
                    .write(self.lock, self.backup, State::Complete)?;
            }
        }
        Ok(entries.iter().map(Entry::report).collect())
    }
}

fn compose_version(client: &EngineClient) -> Answer<String> {
    let mut result = client.call(&["compose", "version", "--short"])?;
    if result.code == 0 {
        let text = result.out.trim_end();
        let version = text.strip_prefix('v').unwrap_or(text);
        let parts = version.split('.').take(3).collect::<Vec<_>>();
        if parts.len() == 3
            && parts[..2]
                .iter()
                .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            && parts[2].as_bytes().first().is_some_and(u8::is_ascii_digit)
            && version
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".+-".contains(&b))
        {
            return Ok(version.into());
        }
        result.code = 1;
    }
    Err(result.read_error("docker compose version"))
}

pub(super) fn run(
    client: &EngineClient,
    model: &super::super::run::Model,
    step: Duration,
    plan: &Plan,
    backup: Backup,
) -> Answer<Import> {
    let scope = &client.scope;
    let manifest = &backup.manifest;
    let explicit = scope.cmd.value("from-project");
    let origin = &manifest.project;
    if let Some(name) = explicit {
        if name != origin {
            return Err(Failure::new(
                "E_USAGE",
                format!(
                    "--from-project {name} does not match the backup, which is from Hack project {origin}. Nothing was changed."
                ),
            ));
        }
    } else if manifest.compose_project_sha256 != archive::hash(&plan.project) {
        let source = manifest
            .branch
            .as_ref()
            .filter(|s| !s.is_empty())
            .map_or_else(|| origin.clone(), |slug| format!("{origin}--{slug}"));
        return Err(Failure::new(
            "E_USAGE",
            format!(
                "The backup is from {source}, and this instance is {}. To restore it here (into a branch instance or a renamed project), rerun with --from-project {origin}. Nothing was changed.",
                scope.instance_name()
            ),
        ));
    }
    let mut skipped = vec![];
    let mut selected = vec![];
    let mut changed_names = vec![];
    let mut names = HashSet::new();
    for volume in &manifest.volumes {
        let key = &volume.key;
        if let Some(entry) = plan.declared.iter().find(|v| v.key == *key) {
            if explicit.is_none() && volume.name_sha256 != archive::hash(&entry.name) {
                changed_names.push(key.as_str());
            }
            if !names.insert(&entry.name) {
                return Err(changed(key));
            }
            selected.push((volume, entry));
        } else {
            let reason = if plan.external.iter().any(|v| v.key == *key) {
                "external"
            } else {
                "undeclared"
            };
            skipped.push(Skip {
                key: key.clone(),
                reason: reason.into(),
            });
        }
    }
    if !changed_names.is_empty() {
        return Err(Failure::new("E_USAGE",format!("The Docker volume name for {} differs from the one the backup was taken from. To restore under the current name, rerun with --from-project {}. Nothing was changed.",changed_names.join(", "),scope.name)).detail(json!({"keys":changed_names})));
    }
    let volumes = Lock::with(scope, |lock| {
        let mut entries = Vec::new();
        for (volume, declared) in selected {
            let journal = lock.read(&volume.key, &declared.name)?;
            entries.push(Entry {
                volume,
                declared,
                identity: None,
                journal,
                kind: Kind::Created,
            });
        }
        Session::with(client, model, "import", step, &output::now(), |session| {
            let mut context = Context {
                session,
                lock,
                plan,
                backup: &backup,
                created: Vec::new(),
            };
            context.apply(&mut entries)
        })
    })?;
    Ok(Import {
        schema: "hack.data-import.v1",
        backup: backup.path,
        backup_id: backup.id,
        source_project: backup.manifest.project,
        source_branch: backup.manifest.branch,
        project: scope.name.clone(),
        branch: scope.instance.branch.clone(),
        volumes,
        skipped,
    })
}
