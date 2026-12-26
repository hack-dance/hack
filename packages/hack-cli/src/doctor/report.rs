//! Timed machine records share the check metadata exported by the CLI spec.
//! Repair decisions never come from the display message or its suggested argv.
mod terminal;
use super::*;
use std::{io::Write, sync::LazyLock};
pub(super) use terminal::Progress;

const GROUPS: [&str; 8] = [
    "Dependencies",
    "Global runtime & agents",
    "Browser access",
    "Resolver & DNS",
    "Project & env",
    "Dev performance",
    "Sessions",
    "Other checks",
];

static METADATA: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../doctor.json")).expect("doctor metadata")
});

#[derive(Default)]
pub(super) struct Audit {
    rows: Vec<Value>,
    success: usize,
    warnings: usize,
    errors: usize,
}

impl Audit {
    pub(super) fn record(
        &mut self,
        id: &str,
        start: Instant,
        status: &str,
        detail: impl AsRef<str>,
    ) -> &mut Value {
        let mut value = METADATA
            .get(id)
            .or_else(|| {
                METADATA
                    .as_object()?
                    .iter()
                    .find_map(|(key, val)| id.starts_with(key.strip_suffix('*')?).then_some(val))
            })
            .cloned()
            .expect("closed doctor check ID");
        match status {
            "ok" => self.success += 1,
            "warn" => self.warnings += 1,
            "error" => self.errors += 1,
            _ => unreachable!(),
        }
        value["id"] = json!(id);
        value["status"] = json!(status);
        value["detail"] = json!(detail.as_ref());
        value["durationMs"] = json!(start.elapsed().as_millis());
        self.rows.push(value);
        self.rows.last_mut().expect("record just appended")
    }

    pub(super) fn installation(&mut self, id: &str, warn: bool, detail: &str) {
        self.record(id, Instant::now(), if warn { "warn" } else { "ok" }, detail);
        if let Some(last) = self.rows.last_mut() {
            last["durationMs"] = json!(0)
        }
    }

    /// The last mixed check covered only this machine.
    pub(super) fn machine_scope(&mut self) {
        if let Some(last) = self.rows.last_mut() {
            last["scope"] = json!("machine");
        }
    }

    pub(super) fn observe(&mut self, id: &str, check: impl FnOnce() -> (bool, String)) {
        let started = Instant::now();
        let (ok, detail) = check();
        self.record(id, started, if ok { "ok" } else { "warn" }, detail);
    }

    fn summary(&self) -> Vec<String> {
        if self
            .rows
            .first()
            .and_then(|r| r["id"].as_str())
            .is_some_and(|s| s.starts_with("install-"))
        {
            return vec![self.install_summary()];
        }
        self.groups(false)
    }

    fn groups(&self, detailed: bool) -> Vec<String> {
        let mut lines = Vec::new();
        for group in GROUPS {
            let members = self
                .rows
                .iter()
                .filter(|row| row["id"] != "native temporary aliases")
                .filter(|row| category(row["id"].as_str().unwrap_or_default()) == group)
                .collect::<Vec<_>>();
            if members.is_empty() {
                continue;
            }
            let issues = members
                .iter()
                .filter(|r| {
                    r["status"] != "ok" && (!detailed || r["detail"] != "Not found (optional)")
                })
                .filter_map(|r| {
                    let id = r["id"].as_str()?;
                    Some(if detailed {
                        format!("{id}: {}", r["detail"].as_str().unwrap_or_default())
                    } else {
                        id.to_owned()
                    })
                })
                .collect::<Vec<_>>();
            if issues.is_empty() {
                lines.push(format!("{group}: ok"));
            } else {
                let status = if (!detailed || group != "Other checks")
                    && members.iter().any(|r| r["status"] == "error")
                {
                    "error"
                } else {
                    "warn"
                };
                let description = if detailed && issues.len() > 2 {
                    format!("{}; +{} more", issues[..2].join("; "), issues.len() - 2)
                } else {
                    issues.join(if detailed { "; " } else { ", " })
                };
                lines.push(format!("{group}: {status} - {description}"));
            }
        }
        if let Some(aliases) = self
            .rows
            .iter()
            .find(|row| row["id"] == "native temporary aliases")
        {
            lines.push(aliases["detail"].as_str().unwrap_or_default().to_owned());
        }
        lines
    }

    pub(super) fn native(
        mut self,
        source: &str,
        machine: bool,
        json: bool,
    ) -> io::Result<ExitCode> {
        let engine = "native";
        let summary = self.groups(true);
        let schema = if machine {
            for row in &mut self.rows {
                row["scope"] = json!("machine");
            }
            json!("hack.doctor.machine.v1")
        } else {
            json!(1)
        };
        if json {
            let mut report = json!({"schema":schema,"engine":engine,"engine_source":source,"checks":self.rows,
                "counts":{"ok":self.success,"warn":self.warnings,"error":self.errors},"summary":summary});
            if source == "default"
                && !settings::pending_candidate()
                && standard::identity().is_some()
            {
                report["engine_reason"] = json!(standard::selection_reason().unwrap_or("eligible"));
            }
            output::result(report)?;
        } else {
            self.render(engine, source, &summary)?;
        }
        Ok(if self.errors > 0 {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        })
    }

    fn install_summary(&self) -> String {
        let mut issues = self.rows.iter().filter(|r| r["status"] != "ok");
        let details = issues
            .by_ref()
            .take(2)
            .map(|r| {
                format!(
                    "{}: {}",
                    r["id"].as_str().unwrap_or_default(),
                    r["detail"].as_str().unwrap_or_default()
                )
            })
            .collect::<Vec<_>>();
        if details.is_empty() {
            return "Other checks: ok".into();
        }
        let count = issues.count();
        let more = if count > 0 {
            format!("; +{count} more")
        } else {
            String::new()
        };
        format!("Other checks: warn - {}{more}", details.join("; "))
    }

    pub(super) fn json(&self, engine: &str, source: &str, fix: Option<Value>) -> io::Result<()> {
        let summary = self.summary();
        let mut data = json!({
            "engine":engine,"engine_source":source,"schema":1,
            "checks":self.rows,"summary":summary,
            "counts":{"ok":self.success,"warn":self.warnings,"error":self.errors}
        });
        if source == "default"
            && let Some(reason) = standard::selection_reason()
        {
            data["engine_reason"] = json!(reason);
        }
        if let Some(fix) = fix {
            data["fix"] = fix;
        }
        output::result(data)
    }

    fn render(&self, engine: &str, source: &str, summary: &[String]) -> io::Result<()> {
        let name = if engine == "native" {
            "Native (preview)"
        } else {
            "Compose"
        };
        let mut out = io::stdout().lock();
        writeln!(out, "Engine: {name} ({source})")?;
        for row in &self.rows {
            writeln!(
                out,
                "{:<5} {}  {}",
                row["status"].as_str().unwrap_or_default(),
                row["id"].as_str().unwrap_or_default(),
                row["detail"].as_str().unwrap_or_default()
            )?;
        }
        writeln!(out, "\nDoctor summary")?;
        for line in summary {
            writeln!(out, "  {line}")?;
        }
        Ok(())
    }

    pub(super) fn emit(
        &self,
        source: &str,
        json: bool,
        fix: Option<Value>,
    ) -> io::Result<ExitCode> {
        if json {
            self.json("compose", source, fix)?;
        } else {
            self.render("compose", source, &self.summary())?;
        }
        Ok(if self.errors > 0 {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        })
    }
}

fn category(id: &str) -> &'static str {
    match id {
        "hack binaries" | "bun" | "docker" | "docker compose" | "tmux (sessions)" | "mutagen" => {
            "Dependencies"
        }
        _ if id.ends_with(" (optional)") => "Dependencies",
        "daemon"
        | "daemon service"
        | "global files"
        | "mcp config"
        | "docker daemon"
        | "gateway config"
        | "gateway tokens"
        | "grafana"
        | "proxy ports"
        | "proxy network"
        | "caddy local ca"
        | "host tls trust"
        | "host ca bundle"
        | "native runtime setup"
        | "native https owner"
        | "native root trust"
        | "native pool idle"
        | "native start capacity"
        | "superseded caddy roots" => "Global runtime & agents",
        _ if id.starts_with("network:") => "Global runtime & agents",
        "browser local network" => "Browser access",
        "DEV_HOST" | "native hack.local route" | "coredns forwarding" | "linux dns route" => {
            "Resolver & DNS"
        }
        _ if id.starts_with("dns:")
            || id.starts_with("resolver:")
            || id.starts_with("dnsmasq:")
            || id.starts_with("dnsmasq.conf:") =>
        {
            "Resolver & DNS"
        }
        "project"
        | "runtime hygiene"
        | "lifecycle hygiene"
        | "compose networks"
        | "env mode"
        | "env materialization"
        | "env overlay warnings"
        | "worktree keys"
        | "worktree instances"
        | "generated files"
        | "hack gitignore"
        | "env override coverage"
        | "env freshness" => "Project & env",
        "emulated services"
        | "polling watchers"
        | "shared volume architectures"
        | "dev image tags"
        | "shared source installs" => "Dev performance",
        "sessions mux" => "Sessions",
        _ => "Other checks",
    }
}
