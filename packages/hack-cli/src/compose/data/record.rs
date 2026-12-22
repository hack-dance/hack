//! A nonce locates one private receipt. It does not authorize deletion
//! until the project, instance, endpoint digest and daemon all match.
use super::*;
use std::{ffi::CString, path::Path};

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", deny_unknown_fields)]
pub(super) enum Source {
    #[serde(rename = "managed-context")]
    Context { context: String },
    #[serde(rename = "managed-host")]
    Host { overlay: Option<String> },
    #[serde(rename = "caller")]
    Caller,
}
impl Source {
    pub fn description(&self) -> String {
        match self {
            Self::Context { context } => format!("the managed DOCKER_CONTEXT {context}"),
            Self::Host { overlay } => format!(
                "a managed DOCKER_HOST (env {})",
                overlay.as_deref().unwrap_or("base")
            ),
            Self::Caller => "the caller's own Docker settings".into(),
        }
    }
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Run {
    pub version: u8,
    pub nonce: String,
    pub command: String,
    pub project: String,
    pub branch: Option<String>,
    pub env_name: Option<String>,
    pub env_default: bool,
    pub engine: Source,
    pub endpoint_sha256: String,
    pub daemon_id: String,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unresolved_creates: Vec<String>,
}
fn refusal(nonce: &str, why: &str) -> Failure {
    Failure::new("E_DATA_CLEANUP_RECORD",format!("hack data cleanup cannot use the cleanup record for nonce {nonce}: {why}. Nothing was listed or removed, and no engine was contacted.")).detail(json!({"nonce":nonce}))
}
fn parse(bytes: &[u8], nonce: &str) -> Answer<Run> {
    let bad = || refusal(nonce, "the record is unreadable or malformed");
    let mut raw: Value = serde_json::from_slice(bytes).map_err(|_| bad())?;
    let legacy = raw.get("daemonId").is_none();
    if raw.get("branch").is_none()
        || raw.get("envName").is_none()
        || raw["engine"]["kind"] == "managed-host" && raw["engine"].get("overlay").is_none()
    {
        return Err(bad());
    }
    let run: Run = if legacy {
        raw["daemonId"] = json!("-");
        serde_json::from_value(raw)
    } else {
        serde_json::from_slice(bytes)
    }
    .map_err(|_| bad())?;
    if run.version != 1
        || run.nonce != nonce
        || !hex(nonce, 32)
        || !hex(&run.endpoint_sha256, 64)
        || run.daemon_id.is_empty()
        || !matches!(run.command.as_str(), "import" | "export")
    {
        return Err(bad());
    }
    if legacy {
        return Err(refusal(
            nonce,
            "the record holds no Docker engine ID (an older Hack wrote it), so it cannot prove which engine the run used",
        ));
    }
    Ok(run)
}

pub(super) struct Receipt {
    dir: Directory,
    name: CString,
    record: Record,
    pub run: Run,
}
impl Receipt {
    pub fn load(home: &Path, nonce: &str) -> Answer<Self> {
        let path = home.join("data-cleanup");
        let name = format!("{nonce}.json");
        let missing = || {
            refusal(
                nonce,
                "there is no record under $HACK_HOME/data-cleanup/ (a data command writes one before it creates any container, and removes it once they are all removed)",
            )
        };
        let dir = Directory::hold(&path, true).ok_or_else(missing)?;
        let record = Record::read(&path.join(&name), 1024 * 1024).ok_or_else(missing)?;
        let run = parse(record.contents(), nonce)?;
        let name = CString::new(name).map_err(|_| missing())?;
        let result = Self {
            dir,
            name,
            record,
            run,
        };
        result.current()?;
        Ok(result)
    }
    pub fn current(&self) -> Answer<()> {
        self.dir
            .check()
            .and_then(|_| self.record.unchanged())
            .ok_or_else(Failure::changed)
    }
    // A live run can cancel after its final confirmed removal. In that
    // case the original private receipt is the only local state to
    // retire. A manual cleanup also rechecks the selected project.
    pub fn retire(&self) -> Answer<()> {
        self.current()?;
        self.dir.unlink(&self.name);
        if self
            .dir
            .file(&self.name, libc::O_RDONLY | libc::O_NONBLOCK)
            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        {
            return self.dir.sync().map_err(|_| Failure::changed());
        }
        Err(Failure::changed())
    }
    pub fn update(
        &mut self,
        unresolved: Vec<String>,
        confirmed: bool,
        client: &EngineClient,
    ) -> Answer<()> {
        client.current()?;
        self.current()?;
        if confirmed && unresolved.is_empty() {
            return self.retire();
        }
        if unresolved.len() >= self.run.unresolved_creates.len() {
            return Ok(());
        }
        self.run.unresolved_creates = unresolved;
        let mut bytes = serde_json::to_vec_pretty(&self.run).map_err(|_| Failure::changed())?;
        bytes.push(b'\n');
        self.dir
            .publish_secret(&self.name, &bytes, false, || {
                client
                    .current()
                    .and_then(|_| self.current())
                    .map_err(|_| io::ErrorKind::InvalidData.into())
            })
            .and_then(|_| self.dir.sync())
            .map_err(|_| Failure::changed())
    }
}
impl Run {
    pub fn refuse(&self, why: &str) -> Failure {
        refusal(&self.nonce, why)
    }
    pub fn check(&self, client: &EngineClient) -> Answer<()> {
        let command = &self.command;
        let source = client.source(if self.env_default {
            None
        } else {
            self.env_name.as_deref()
        });
        if self.engine != source {
            return Err(self.refuse(&format!("the setting that selects the engine changed since the {command} (it now comes from {}, the record says {})",source.description(),self.engine.description())));
        }
        if client.endpoint()? != self.endpoint_sha256 {
            return Err(self.refuse(&format!("the engine this project's env now selects is not the one the {command} used (its endpoint digest differs)")));
        }
        let daemon = client.call(&["info", "--format", "{{.ID}}"])?;
        if daemon.code != 0 && daemon.unreachable() {
            return Err(daemon.read_error("hack data cleanup"));
        }
        let id = settings::trim(&daemon.out);
        if daemon.code != 0 || id.is_empty() || id.contains('\n') {
            return Err(self.refuse("the Docker engine's ID could not be read (docker info), so the engine this project's env reaches cannot be proven to be the one the run used"));
        }
        if id != self.daemon_id {
            return Err(self.refuse(&format!("the Docker engine this project's env reaches is not the one the {command} used (its daemon ID differs)")));
        }
        Ok(())
    }
}

// A name goes on disk before its request can reach Docker. Only a
// reconciled create may clear the name. Keep the receipt across a signal,
// a partial response, or an unconfirmed remove.
impl Receipt {
    pub fn begin(client: &EngineClient, purpose: &str, now: &str) -> Answer<Self> {
        let daemon = client.call(&["info", "--format", "{{.ID}}"])?;
        if daemon.code != 0 && daemon.unreachable() {
            return Err(daemon.read_error("docker info"));
        }
        let id = settings::trim(&daemon.out);
        if daemon.code != 0 || id.is_empty() || id.contains('\n') {
            return Err(Failure::new("E_DOCKER_UNAVAILABLE","Hack could not read the selected Docker engine's ID (docker info), so it cannot record which engine this run uses; nothing was created. Check `docker info`, then retry.").detail(json!({"reason":"daemon_id_unreadable"})));
        }
        let home = &client.scope.home;
        let env_name = client.overlay.clone();
        let nonce = random_hex::<16>()?;
        let run = Run {
            version: 1,
            nonce: nonce.clone(),
            command: purpose.into(),
            project: client.scope.name.clone(),
            branch: client.scope.instance.branch.clone(),
            env_default: client.implicit,
            engine: client.source(env_name.as_deref()),
            env_name,
            endpoint_sha256: client.endpoint()?,
            daemon_id: id.into(),
            created_at: now.into(),
            unresolved_creates: Vec::new(),
        };
        let mut bytes = serde_json::to_vec_pretty(&run).map_err(|_| Failure::changed())?;
        bytes.push(b'\n');
        client.current()?;
        let root = project::registration::directory(home, true).ok_or_else(Failure::changed)?;
        root.ensure_child(c"data-cleanup")
            .and_then(|_| root.sync())
            .map_err(|_| Failure::changed())?;
        let dir = Directory::hold(&home.join("data-cleanup"), true).ok_or_else(Failure::changed)?;
        let name = CString::new(format!("{nonce}.json")).map_err(|_| Failure::changed())?;
        dir.publish_secret(&name, &bytes, true, || {
            client
                .current()
                .map_err(|_| io::ErrorKind::InvalidData.into())
        })
        .and_then(|_| dir.sync())
        .map_err(|_| Failure::changed())?;
        let result = Self::load(home, &nonce)?;
        if result.record.contents() != bytes {
            return Err(Failure::changed());
        }
        Ok(result)
    }
    pub fn track(&mut self, client: &EngineClient, name: Option<&str>) -> Answer<()> {
        self.current()?;
        let next = name.into_iter().map(str::to_owned).collect::<Vec<_>>();
        if name.is_some() && !self.run.unresolved_creates.is_empty() {
            return Err(Failure::changed());
        }
        self.run.unresolved_creates = next;
        let mut bytes = serde_json::to_vec_pretty(&self.run).map_err(|_| Failure::changed())?;
        bytes.push(b'\n');
        self.dir
            .publish_secret(&self.name, &bytes, false, || {
                client
                    .current()
                    .and_then(|_| self.current())
                    .map_err(|_| io::ErrorKind::InvalidData.into())
            })
            .and_then(|_| self.dir.sync())
            .map_err(|_| Failure::changed())?;
        let next = Self::load(&client.scope.home, &self.run.nonce)?;
        if next.record.contents() != bytes {
            return Err(Failure::changed());
        }
        *self = next;
        Ok(())
    }
}
