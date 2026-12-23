//! A helper belongs to this run only after a full Docker ID was
//! returned or recovered by its private nonce. No create is replayed.
use super::super::run::Model;
use super::{engine::Reply, record::Receipt, watch::Watch, *};

pub(super) struct Session<'a> {
    pub client: &'a EngineClient<'a>,
    pub model: &'a Model,
    pub purpose: &'static str,
    pub step: Duration,
    pub watch: Watch,
    receipt: Receipt,
    pub created: HashSet<String>,
    live: Vec<String>,
    attempted: HashSet<String>,
}
impl Reply {
    pub(super) fn require(
        self,
        label: &str,
        action: &str,
        timeout: Duration,
        note: &str,
    ) -> Answer<String> {
        let ms = timeout.as_millis();
        match self.code{
          0=>Ok(self.out),
          124=>Err(Failure::new("E_DOCKER_UNAVAILABLE",format!("The backup helper did not {action} volume {label} within {ms} ms, so it was stopped; {note} Raise the bound with HACK_DATA_STEP_TIMEOUT_MS=<ms> for a large or slow volume.")).detail(json!({"reason":"step_timeout","timeoutMs":ms}))),
          130|143=>Err(Failure::new("E_CANCELLED",format!("Interrupted while the backup helper was working on volume {label}; {note}"))),
          _ if self.unreachable()=>Err(self.read_error("docker run")),
          code=>Err(Failure::new("E_UNEXPECTED",format!("The backup helper failed to {action} volume {label} (exit {code}); {note} The helper image is {}; check that Docker can run it.",protocol().image)))
       }
    }
    fn missing(&self) -> bool {
        let err = self.err.to_ascii_lowercase();
        self.code == 1 && (err.contains("no such container") || err.contains("no such object"))
    }
}
impl EngineClient<'_> {
    pub(super) fn step(&self, args: &[&str], timeout: Duration) -> Answer<Reply> {
        let mut docker = self.docker().transport().ok_or_else(Failure::changed)?;
        self.capture(docker.args(args), self.scope.signal, timeout)
    }
    // An interrupt cancels the foreground copy, not teardown. Use the
    // original Docker transport and only ever address a full known ID.
    fn cleanup_call(&self, args: &[&str]) -> Answer<Reply> {
        let mut docker = self.docker().transport().ok_or_else(Failure::changed)?;
        self.capture(docker.args(args), &AtomicUsize::new(0), self.timeout)
    }
}

impl<'a> Session<'a> {
    pub fn with<T>(
        client: &'a EngineClient<'a>,
        model: &'a Model,
        purpose: &'static str,
        step: Duration,
        now: &str,
        work: impl FnOnce(&mut Self) -> Answer<T>,
    ) -> Answer<T> {
        let receipt = Receipt::begin(client, purpose, now)?;
        let watch = match Watch::open(client, receipt.run.nonce.clone()) {
            Ok(watch) => watch,
            Err(failure) => {
                receipt.retire()?;
                return Err(failure);
            }
        };
        let mut session = Self {
            client,
            model,
            purpose,
            step,
            watch,
            receipt,
            created: HashSet::new(),
            live: Vec::new(),
            attempted: HashSet::new(),
        };
        let result = session.marker("start").and_then(|_| work(&mut session));
        let cleanup = session.release_all();
        if let Err(e) = cleanup {
            return Err(session.describe(result.err().unwrap_or(e)));
        }
        if !session.receipt.run.unresolved_creates.is_empty() {
            return Err(session.describe(result.err().unwrap_or_else(Failure::changed)));
        }
        let deleted = session.receipt.retire();
        let output = result?;
        deleted?;
        Ok(output)
    }
    pub fn settled(&self) -> bool {
        self.receipt.run.unresolved_creates.is_empty()
    }
    pub fn live_count(&self) -> usize {
        self.live.len()
    }
    pub fn incomplete(&self) -> &'static str {
        if self.purpose == "export" {
            "the backup was not published"
        } else {
            "the restore is not marked complete"
        }
    }
    pub fn current(&self) -> Answer<()> {
        self.client.current()?;
        self.receipt.current()?;
        let scope = &self.client.scope;
        self.model
            .current(scope.cmd, scope.signal)
            .ok_or_else(Failure::changed)
    }
    fn describe(&self, mut failure: Failure) -> Failure {
        let nonce = &self.receipt.run.nonce;
        let command = selection_line(self.client, Some(nonce));
        if self.client.scope.signal.load(Ordering::Acquire) != 0 {
            output::diagnostic(&format!("Helper cleanup is unconfirmed. Run `{command}`."));
        }
        let cleanup = if !self.receipt.run.unresolved_creates.is_empty() {
            let label = format!("{}={nonce}", cleanup::LABEL);
            failure.message.push_str(&format!(" A helper container may have been created without Hack learning its ID, so it was not removed and may hold a volume. Remove it with `{command}` (it finds containers by their label {label}, on the engine this command used)."));
            json!({"container":null,"removed":false,"outcome":"unknown","label":label,"hackCommand":command})
        } else if let Some(id) = self.live.first() {
            failure.message.push_str(&format!(" The helper container {id} could not be confirmed removed and may still hold the volume; remove it with `{command}`."));
            json!({"container":id,"removed":false,"hackCommand":command})
        } else {
            return failure;
        };
        let mut detail = match failure.detail.take() {
            Some(Detail::Data(v)) if v.is_object() => v,
            _ => json!({}),
        };
        detail["cleanup"] = cleanup;
        failure.detail(detail)
    }
    pub fn release(&mut self, id: &str) -> Answer<()> {
        if !self.live.iter().any(|x| x == id) || !self.attempted.insert(id.to_owned()) {
            return Err(Failure::changed());
        }
        for attempt in 0..10 {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(200));
            }
            self.client.cleanup_call(&["rm", "--force", id])?;
            let after =
                self.client
                    .cleanup_call(&["container", "inspect", "--format", "{{.Id}}", id])?;
            if after.missing() {
                self.live.retain(|x| x != id);
                return Ok(());
            }
        }
        Err(Failure::new(
            "E_UNEXPECTED",
            "The data command could not confirm helper cleanup.",
        ))
    }
    pub fn release_all(&mut self) -> Answer<()> {
        let mut result = Ok(());
        for id in self.live.clone() {
            if let Err(e) = self.release(&id) {
                result = Err(e);
            }
        }
        result
    }
    fn register(&mut self, id: String) -> Answer<()> {
        if !hex(&id, 64) || !self.created.insert(id.clone()) {
            return Err(Failure::changed());
        }
        self.live.push(id);
        Ok(())
    }
    fn reconcile(&mut self, name: &str, reply: Option<&Reply>) -> Answer<bool> {
        let timed_out = reply.is_none_or(|r| matches!(r.code, 124 | 130 | 143));
        let nonce = &self.receipt.run.nonce;
        let mut absent = false;
        for n in 0..if timed_out { 5 } else { 1 } {
            if n > 0 {
                std::thread::sleep(Duration::from_millis(400));
            }
            let found = self.client.cleanup_call(&[
                "container",
                "inspect",
                "--format",
                r#"{{.Id}} {{index .Config.Labels "io.hack.data-backup.nonce"}}"#,
                name,
            ]);
            absent = found.as_ref().is_ok_and(Reply::missing);
            if let Ok(result) = found
                && result.code == 0
                && let Some((id, tag)) = settings::trim(&result.out).split_once(' ')
                && hex(id, 64)
                && hex(tag, 32)
            {
                if tag == nonce {
                    self.register(id.into())?;
                }
                return Ok(true);
            }
        }
        if reply.is_some_and(|r| {
            r.code != 0
                && r.err
                    .lines()
                    .any(|s| s.starts_with("Error response from daemon:"))
        }) {
            return Ok(true);
        }
        if !timed_out {
            return Ok(absent);
        }
        std::thread::sleep(Duration::from_secs(2));
        if let Some(id) = self.watch.landed(name) {
            self.register(id)?;
            return Ok(true);
        }
        let label = format!("label={}={nonce}", cleanup::LABEL);
        let filter = format!("name=^{name}$");
        if let Ok(list) = self.client.cleanup_call(&[
            "ps",
            "--all",
            "--quiet",
            "--no-trunc",
            "--filter",
            &label,
            "--filter",
            &filter,
        ]) && list.code == 0
            && let Some(id) = list.out.lines().map(settings::trim).find(|s| hex(s, 64))
        {
            self.register(id.into())?;
            return Ok(true);
        }
        Ok(false)
    }
    pub fn create(&mut self, suffix: &str, args: &[&str]) -> Answer<String> {
        self.current()?;
        let name = format!("hack-data-{}-{}{suffix}", self.purpose, random_hex::<12>()?);
        let label = format!("{}={}", cleanup::LABEL, self.receipt.run.nonce);
        let purpose = format!("io.hack.data-backup={}", self.purpose);
        let mut command = vec![
            "create",
            "--name",
            &name,
            "--label",
            &label,
            "--network",
            "none",
            "--log-driver",
            "none",
            "--pull",
            "missing",
            "--read-only",
            "--security-opt",
            "no-new-privileges",
            "--label",
            &purpose,
        ];
        if suffix == "-verify" {
            command.insert(5, "--interactive");
        }
        command.extend_from_slice(args);
        self.receipt.track(self.client, Some(&name))?;
        let result = self.client.step(&command, self.step);
        let printed = result
            .as_ref()
            .ok()
            .filter(|r| r.code == 0)
            .map(|r| settings::trim(&r.out))
            .filter(|id| hex(id, 64));
        if let Some(id) = printed {
            self.register(id.into())?;
            self.receipt.track(self.client, None)?;
            return Ok(id.into());
        }
        if self.reconcile(&name, result.as_ref().ok())? {
            self.receipt.track(self.client, None)?;
        }
        let reply = result?;
        if reply.code != 0 {
            let error = reply.err.to_ascii_lowercase();
            if suffix == "-ref"
                && (error.contains("missing required option: device")
                    || error.contains("missing required option: \"device\"")
                    || error.contains("no such volume"))
                || suffix.is_empty()
                    && (error.contains("bind source path does not exist")
                        || error.contains("no such file or directory"))
            {
                return Err(Failure::new(
                    "E_VOLUME_MISSING",
                    "Docker could not find the selected volume.",
                ));
            }
            if matches!(suffix, "-start" | "-end") {
                reply.require(
                    &format!("{} marker", &suffix[1..]),
                    "create",
                    self.step,
                    "nothing was changed.",
                )?;
            } else {
                return Err(reply.read_error("docker create"));
            }
        }
        Err(Failure::new(
            "E_UNEXPECTED",
            "docker create did not print a container ID, so Hack cannot track the helper container; nothing was changed.",
        ))
    }
    pub fn tracked<T>(
        &mut self,
        suffix: &str,
        args: &[&str],
        work: impl FnOnce(&mut Self, &str) -> Answer<T>,
    ) -> Answer<T> {
        let id = self.create(suffix, args)?;
        let result = work(self, &id);
        let released = self.release(&id);
        let output = result?;
        released?;
        Ok(output)
    }
}
