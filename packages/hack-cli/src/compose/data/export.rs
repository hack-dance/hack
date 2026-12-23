//! Claim a private partial directory, hold each named volume against
//! deletion, and publish only after both Docker and archive witnesses agree.
use super::{
    archive::{self, Manifest, Tree, Volume},
    helpers::Session,
    reach::Target,
    volumes::{self, Owned, Plan},
    *,
};
use std::{
    ffi::CString,
    fs::{self, File},
    os::unix::fs::DirBuilderExt,
    path::Path,
};

#[derive(Serialize)]
pub(super) struct Export {
    backup: PathBuf,
    manifest: Manifest,
    schema: &'static str,
}
impl Export {
    fn new(backup: PathBuf, manifest: Manifest) -> Self {
        Self {
            backup,
            manifest,
            schema: "hack.data-export.v1",
        }
    }
    /// Report the manifest as `manifest.json` records it. Serialize the types
    /// directly: a `json!` value would sort every key.
    fn document(&self) -> impl Serialize {
        output::success_document(self)
    }
    pub fn show(&self, machine: bool) -> io::Result<ExitCode> {
        if machine {
            output::json(self.document())?;
        } else {
            let n = self.manifest.volumes.len();
            let mut lines = vec![if n == 0 {
                "No owned volume data to back up.".into()
            } else {
                format!("Backed up {n} volume{}:", if n == 1 { "" } else { "s" })
            }];
            for v in &self.manifest.volumes {
                lines.push(format!(
                    "  {}  {}  {}{}",
                    v.key,
                    crate::disk::bytes(v.tar_bytes),
                    entries(v.entries),
                    sockets(v.excluded_sockets)
                ));
            }
            if !self.manifest.skipped.is_empty() {
                lines.push("Skipped:".into());
            }
            for v in &self.manifest.skipped {
                let why = match v.reason.as_str() {
                    "external" => "external, not managed by this project",
                    "foreign" => "labels name another project, not read",
                    _ => "not created yet, nothing to back up",
                };
                lines.push(format!("  {}  {why}", v.key));
            }
            lines.push(format!("Backup: {}", self.backup.display()));
            output::text(&lines.join("\n"))?;
        }
        Ok(ExitCode::SUCCESS)
    }
}
fn conflict(path: &Path) -> Failure {
    Failure::new(
        "E_PATH_CONFLICT",
        format!(
            "{} already exists; Hack never writes into or replaces an existing backup. Retry to use a new timestamp, or choose another --out.",
            path.display()
        ),
    )
}
fn storage() -> Failure {
    Failure::new(
        "E_UNEXPECTED",
        "Hack could not write the backup. Check available disk space and permissions. The backup was not published.",
    )
}
struct Partial {
    parent: Directory,
    dir: Directory,
    sync: Vec<File>,
    path: PathBuf,
    backup: PathBuf,
    final_name: CString,
    temporary: CString,
    files: Vec<(CString, RecordStamp)>,
}
#[derive(PartialEq)]
struct RecordStamp(u64, u64, u64, i64, i64, i64, i64);
fn stamp(file: &File) -> Answer<RecordStamp> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata().map_err(|_| storage())?;
    Ok(RecordStamp(
        m.dev(),
        m.ino(),
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec(),
    ))
}
impl Partial {
    fn claim(path: &Path, now: &str, auto: bool) -> Answer<Self> {
        let mut created = Vec::new();
        let mut probe = path;
        while crate::inputs::absent(probe) {
            probe = probe.parent().ok_or_else(storage)?;
            created.push(probe.to_owned());
        }
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(path)
            .map_err(|_| storage())?;
        let sync = created
            .iter()
            .map(|path| File::open(path).map_err(|_| storage()))
            .collect::<Answer<Vec<_>>>()?;
        let canonical = path.canonicalize().map_err(|_| storage())?;
        let parent = Directory::hold(&canonical, false).ok_or_else(storage)?;
        let stamp = format!(
            "{}Z",
            now.split('.')
                .next()
                .ok_or_else(storage)?
                .replace(['-', ':'], "")
        );
        for i in 1..=if auto { 100 } else { 1 } {
            let base = if i == 1 {
                stamp.clone()
            } else {
                format!("{stamp}-{i}")
            };
            let name = format!("{base}.partial");
            let backup = path.join(&base);
            let partial = path.join(&name);
            if !crate::inputs::absent(&backup) {
                if auto {
                    continue;
                }
                return Err(conflict(&backup));
            }
            let temporary = CString::new(name.as_str()).map_err(|_| storage())?;
            let final_name = CString::new(base).map_err(|_| storage())?;
            match parent.create_child(&temporary) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    if auto {
                        continue;
                    }
                    return Err(conflict(&partial));
                }
                Err(_) => return Err(storage()),
            }
            let dir = Directory::hold(&canonical.join(&name), true).ok_or_else(storage)?;
            if !crate::inputs::absent(&backup) {
                return Err(conflict(&backup));
            }
            return Ok(Self {
                parent,
                dir,
                sync,
                path: partial,
                backup,
                final_name,
                temporary,
                files: vec![],
            });
        }
        Err(Failure::new(
            "E_PATH_CONFLICT",
            format!(
                "{} and its next 99 names already exist; Hack never writes into or replaces an existing backup. Retry in a second, or choose another --out.",
                path.join(stamp).display()
            ),
        ))
    }
    fn note(&self) -> String {
        format!(
            "the backup was not published; the incomplete copy is in {}, which you can delete.",
            self.path.display()
        )
    }
    fn copy(&mut self, session: &mut Session, v: &Owned) -> Answer<Volume> {
        let key = &v.key;
        let identity = &v.identity;
        let note = format!(
            "no backup was published; the incomplete copy is in {}.",
            self.path.display()
        );
        let file = format!("{key}.tar");
        let name = CString::new(file.as_str()).map_err(|_| storage())?;
        let changed = || {
            volumes::changed(
                key,
                format!(
                    "The volume for {key} was removed, replaced or relabeled after it was validated, so it was not read and nothing was created; {note}"
                ),
            )
        };
        let wait = session.step;
        session.hold(key,identity,true,changed,|held|{
          let before=held.digest(&note)?;
          self.dir.check().ok_or_else(storage)?;
          let mut tar=self.dir.file(&name,libc::O_RDWR|libc::O_CREAT|libc::O_EXCL).map_err(|_|storage())?;
          let (tar_bytes,tar_sha256)=held.tar(&mut tar,&note)?;
          let saved=stamp(&tar)?;
          let after=held.digest(&note)?;
          held.unchanged("while it was being copied",&note)?;
          if before.digest!=after.digest||before.entries!=after.entries{
             return Err(Failure::new("E_PROJECT_RUNNING",format!("The volume for {key} changed while it was being copied (its tree digest before and after the copy differ), so the copy is not consistent; {note} Make sure nothing writes to the project's volumes, then retry.")).detail(json!({"key":key,"reason":"source_changed"})));
          }
          let reader=self.dir.file(&name,libc::O_RDONLY).map_err(|_|storage())?;
          if stamp(&reader)?!=saved||saved.2!=tar_bytes{return Err(storage());}
          let text=held.input(&["bun","-e",&protocol().archive],reader.try_clone().map_err(|_|storage())?)?.require(key,"verify the archive of",wait,&note)?;
          let copied=Tree::read(&text,key,&note)?;
          if copied.digest!=before.digest||copied.entries!=before.entries||stamp(&reader)?!=saved{
              return Err(Failure::new("E_UNEXPECTED",format!("The archive of volume {key} does not hold the tree that was copied (the archive digest differs from the source digest), so it was not published; {note} Check the disk the backup is written to, then retry.")).detail(json!({"key":key,"reason":"archive_mismatch"})));
          }
          self.files.push((name,saved));
          Ok(Volume{key:key.clone(),name_sha256:archive::hash(&identity.name),driver:identity.driver.clone(),labels_sha256:archive::Labels{
              project:archive::hash(identity.labels[volumes::PROJECT].as_str().ok_or_else(Failure::changed)?),
              volume:archive::hash(key)
          },file,tar_bytes,tar_sha256,entries:before.entries,excluded_sockets:before.excluded_sockets,content_digest:before.digest})
       })
    }
    fn publish(self, session: &Session, owned: &[Owned], manifest: Manifest) -> Answer<Export> {
        let mut bytes = serde_json::to_vec_pretty(&manifest).map_err(|_| storage())?;
        bytes.push(b'\n');
        self.dir
            .publish_secret(c"manifest.json", &bytes, true, || Ok(()))
            .and_then(|_| self.dir.sync())
            .map_err(|_| storage())?;
        let note = self.note();
        for v in owned {
            v.identity
                .check(session.client, &v.key, "after it was copied", &note)?;
        }
        session.current()?;
        for (name, saved) in &self.files {
            let file = self.dir.file(name, libc::O_RDONLY).map_err(|_| storage())?;
            if stamp(&file)? != *saved {
                return Err(storage());
            }
        }
        let written = self
            .dir
            .file(c"manifest.json", libc::O_RDONLY)
            .map_err(|_| storage())?;
        let mut stored = Vec::new();
        use std::io::Read;
        written
            .take(1 + bytes.len() as u64)
            .read_to_end(&mut stored)
            .map_err(|_| storage())?;
        if stored != bytes {
            return Err(storage());
        }
        self.dir.check().ok_or_else(storage)?;
        self.parent
            .move_exclusive(&self.temporary, &self.parent, &self.final_name)
            .map_err(|e| {
                if e.kind() == io::ErrorKind::AlreadyExists {
                    conflict(&self.backup)
                } else {
                    storage()
                }
            })?;
        if self.parent.sync().is_err() || self.sync.iter().any(|v| v.sync_all().is_err()) {
            return Err(Failure::new("E_UNEXPECTED",format!("The backup at {} is complete but its durability could not be confirmed: the rename that published it could not be flushed to disk. Check the file system, then use the backup or export again.",self.backup.display())).detail(json!({"backup":self.backup,"published":true,"durable":false})));
        }
        Ok(Export::new(self.backup, manifest))
    }
}

pub(super) fn run(
    session: &mut Session,
    plan: &Plan,
    out: Option<PathBuf>,
    now: String,
) -> Answer<Export> {
    let client = session.client;
    let (owned, skipped) = plan.owned(client)?;
    let watched = owned
        .iter()
        .map(|v| Target {
            key: &v.key,
            name: &v.identity.name,
            path: &v.identity.mountpoint,
        })
        .collect::<Vec<_>>();
    session.idle(&plan.project,&watched,"The project is running, so its volumes cannot be copied consistently; nothing was backed up.")?;
    session.current()?;
    let auto = out.is_none();
    let parent = out.unwrap_or_else(|| {
        client
            .scope
            .home
            .join("data-backups")
            .join(client.scope.instance_name())
    });
    let mut partial = Partial::claim(&parent, &now, auto)?;
    let note = partial.note();
    for v in &owned {
        let key = &v.key;
        session.reference(&v.identity.name,||volumes::changed(key,format!("The volume for {key} was removed after it was validated, so it was not read and nothing was created; {note} Make sure nothing removes the project's volumes, then retry.")))?;
    }
    for v in &owned {
        v.identity.check(
            client,
            &v.key,
            "before Hack could take a reference to it",
            &note,
        )?;
    }
    let mut volumes = Vec::new();
    for v in &owned {
        volumes.push(partial.copy(session, v)?);
    }
    session.idle(&plan.project,&watched,&format!("A container started during the export, so the copy may be inconsistent and was not published; the incomplete copy is in {}, which you can delete.",partial.path.display()))?;
    session.finish(&watched, &[], &note)?;
    session.release_all()?;
    let manifest = Manifest {
        schema: archive::SCHEMA.into(),
        project: client.scope.name.clone(),
        branch: client.scope.instance.branch.clone(),
        compose_project_sha256: archive::hash(&plan.project),
        created_at: now,
        hack_version: crate::cli::VERSION.into(),
        helper_image: protocol().image.clone(),
        digest_algorithm: archive::DIGEST.into(),
        volumes,
        skipped,
    };
    partial.publish(session, &owned, manifest)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The key order here is the TypeScript CLI's, for both documents.
    #[test]
    fn the_report_embeds_the_manifest_exactly_as_it_is_stored() {
        let expected = concat!(
            r#"{"schema":"hack.data-backup.v1","project":"demo","branch":null,"#,
            r#""composeProjectSha256":"p","createdAt":"t","hackVersion":"5.0.0","#,
            r#""helperImage":"helper","digestAlgorithm":"hack.tree-digest.v1","#,
            r#""volumes":[{"key":"data","nameSha256":"n","driver":"local","#,
            r#""labelsSha256":{"com.docker.compose.project":"p","com.docker.compose.volume":"v"},"#,
            r#""file":"data.tar","tarBytes":10240,"tarSha256":"s","entries":9,"#,
            r#""excludedSockets":1,"contentDigest":"c"}],"#,
            r#""skipped":[{"key":"other","reason":"foreign"},{"key":"shared","reason":"external"}]}"#,
        );
        let manifest: Manifest = serde_json::from_str(expected).unwrap();
        assert_eq!(serde_json::to_string(&manifest).unwrap(), expected);
        let export = Export::new("/backups/demo".into(), manifest);
        assert_eq!(
            serde_json::to_string(&export.document()).unwrap(),
            format!(
                r#"{{"ok":true,"data":{{"backup":"/backups/demo","manifest":{expected},"schema":"hack.data-export.v1"}}}}"#
            )
        );
    }
}
