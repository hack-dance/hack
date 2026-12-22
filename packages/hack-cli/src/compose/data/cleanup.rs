//! Never address a container by name. A name is evidence about a
//! previous create only when both the nonce and its removal are proven.
use super::{record::Receipt, *};

pub(super) const LABEL: &str = "io.hack.data-backup.nonce";

#[derive(Serialize)]
pub(super) struct Report {
    nonce: String,
    label: String,
    listed: Vec<String>,
    removed: Vec<String>,
    unconfirmed: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    schema: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    outcome: Option<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty", rename = "unresolvedCreates")]
    unresolved: Vec<String>,
}
fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}
fn short(ids: &[String]) -> String {
    ids.iter()
        .map(|id| &id[..12])
        .collect::<Vec<_>>()
        .join(", ")
}
impl Report {
    pub fn show(mut self, machine: bool) -> io::Result<ExitCode> {
        if machine {
            self.schema = Some("hack.data-cleanup.v1");
            output::result(self)?;
        } else if self.listed.is_empty() {
            output::text(&format!(
                "No container is labeled {}; nothing to remove.",
                self.label
            ))?;
        } else {
            let n = self.removed.len();
            output::text(&format!(
                "Removed {n} container{} labeled {}: {}.",
                plural(n),
                self.label,
                short(&self.removed)
            ))?;
        }
        Ok(ExitCode::SUCCESS)
    }
    fn check(mut self, unresolved: &[String]) -> Answer<Self> {
        let n = self.removed.len();
        let m = self.unconfirmed.len();
        let label = &self.label;
        let retry = format!("`hack data cleanup --nonce {}`", self.nonce);
        if !unresolved.is_empty() {
            let removed = if n == 0 {
                String::new()
            } else {
                format!("Removed {n} container{} labeled {label}. ", plural(n))
            };
            let unconfirmed = if m == 0 {
                String::new()
            } else {
                format!(
                    " Hack also could not verify or confirm the removal of {m} labeled container{} ({}).",
                    plural(m),
                    short(&self.unconfirmed)
                )
            };
            let (verb, what) = if unresolved.len() == 1 {
                ("create", "that name")
            } else {
                ("creates", "those names")
            };
            let message = format!(
                "{removed}The {verb} of {} (label {label}) timed out or was interrupted, and no container of {what} with the label has been found. Docker reports no event for a create that fails, so Hack cannot prove the container will not appear later.{unconfirmed} The cleanup record stays until a later {retry} finds and removes the container.",
                unresolved.join(", ")
            );
            self.outcome = Some("unknown");
            self.unresolved = unresolved.to_vec();
            return Err(Failure::new("E_UNEXPECTED", message).cleanup(self));
        }
        if m > 0 {
            let message = format!(
                "Hack could not verify or confirm the removal of {m} container{} labeled {label} ({}); retry the same {retry}.",
                plural(m),
                short(&self.unconfirmed)
            );
            return Err(Failure::new("E_UNEXPECTED", message).cleanup(self));
        }
        Ok(self)
    }
}

pub(super) fn prepare(scope: Scope, nonce: &str) -> Option<Answer<Report>> {
    let (mut receipt, timeout) = match read(&scope, nonce) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let run = &receipt.run;
    let overlay = (!run.env_default).then(|| run.env_name.clone());
    let client = match scope.select(overlay, timeout)? {
        Ok(v) => v,
        Err(failure) => return Some(Err(failure)),
    };
    client.scope.instance.notice();
    Some(clean(&client, &mut receipt))
}
fn read(scope: &Scope, nonce: &str) -> Answer<(Receipt, Duration)> {
    let timeout = deadline("HACK_DATA_COMMAND_TIMEOUT_MS", 120_000, 3_600_000)?;
    deadline("HACK_DATA_STEP_TIMEOUT_MS", 14_400_000, 604_800_000)?;
    let receipt = Receipt::load(&scope.home, nonce)?;
    let run = &receipt.run;
    if run.project != scope.name || run.branch != scope.instance.branch {
        return Err(run.refuse(&format!("it was made for another project or instance than this command selects (pass the same --path, --project or --branch the {} used)",run.command)));
    }
    Ok((receipt, timeout))
}

fn clean(client: &EngineClient, receipt: &mut Receipt) -> Answer<Report> {
    receipt.current()?;
    receipt.run.check(client)?;
    receipt.current()?;
    client.current()?;
    let nonce = receipt.run.nonce.clone();
    let label = format!("{LABEL}={nonce}");
    let rows = client.call(&[
        "ps",
        "--all",
        "--quiet",
        "--no-trunc",
        "--filter",
        &format!("label={label}"),
    ])?;
    if rows.code != 0 {
        return Err(rows.read_error("docker ps"));
    }
    let mut seen = HashSet::new();
    let listed = rows
        .out
        .lines()
        .map(settings::trim)
        .filter(|id| hex(id, 64) && seen.insert(*id))
        .map(str::to_string)
        .collect::<Vec<_>>();
    let mut matching = Vec::new();
    let mut unconfirmed = Vec::new();
    for id in &listed {
        let reply = client.call(&[
            "container",
            "inspect",
            "--format",
            r#"{{index .Config.Labels "io.hack.data-backup.nonce"}} {{.Name}}"#,
            id,
        ])?;
        let mut parts = settings::trim(&reply.out).split(' ');
        if reply.code != 0 {
            unconfirmed.push(id.clone());
        } else if parts.next() == Some(&nonce) {
            let name = parts.next().unwrap_or_default();
            matching.push((id, name.strip_prefix('/').unwrap_or(name).to_owned()));
        }
    }
    let mut removed = Vec::new();
    let mut names = HashSet::new();
    for (id, name) in matching {
        if remove(client, receipt, id)? {
            removed.push(id.clone());
            names.insert(name);
        } else {
            unconfirmed.push(id.clone());
        }
    }
    let unresolved = receipt
        .run
        .unresolved_creates
        .iter()
        .filter(|name| !names.contains(*name))
        .cloned()
        .collect::<Vec<_>>();
    receipt.update(unresolved.clone(), unconfirmed.is_empty(), client)?;
    Report {
        nonce,
        label,
        listed,
        removed,
        unconfirmed,
        schema: None,
        outcome: None,
        unresolved: Vec::new(),
    }
    .check(&unresolved)
}

/// Removal is idempotent only for the same full ID. An empty list or
/// a successful rm cannot establish that the container disappeared.
fn remove(client: &EngineClient, receipt: &Receipt, id: &str) -> Answer<bool> {
    for attempt in 0..10 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(200));
        }
        client.current()?;
        receipt.current()?;
        client.call(&["rm", "--force", id])?;
        let after = client.call(&["container", "inspect", "--format", "{{.Id}}", id])?;
        let err = after.err.to_ascii_lowercase();
        if after.code == 1 && (err.contains("no such container") || err.contains("no such object"))
        {
            return Ok(true);
        }
    }
    Ok(false)
}
