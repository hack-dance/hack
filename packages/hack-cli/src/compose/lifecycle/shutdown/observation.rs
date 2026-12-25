//! Observe the stopped instance independently of the Compose exit status.
//! Entries with no owner are never eligible for direct Docker removal.
use super::*;
use indexmap::IndexSet;
use std::{collections::BTreeSet, path::Path};

pub(in crate::compose::lifecycle) struct Container {
    pub id: String,
    pub name: String,
    pub state: String,
    pub one_off: bool,
    directory: Option<String>,
}

impl Container {
    pub fn decode(text: &str) -> Result<Vec<Self>, Error> {
        let mut ids = BTreeSet::new();
        let invalid = || Error::compose("docker compose ps printed an unexpected entry");
        ownership::rows(text)?
            .into_iter()
            .map(|row| {
                let id = row["ID"].as_str().ok_or_else(invalid)?;
                if id.is_empty()
                    || id.len() > 64
                    || !id.bytes().all(|c| c.is_ascii_hexdigit())
                    || !ids.insert(id.to_owned())
                {
                    return Err(invalid());
                }
                let name = row["Service"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(id);
                if !crate::compose::service_name(name) {
                    return Err(invalid());
                }
                let directory =
                    ownership::label(&row["Labels"], "com.docker.compose.project.working_dir")
                        .filter(|s| !s.is_empty());
                if directory
                    .as_ref()
                    .is_some_and(|s| s.chars().any(char::is_control))
                {
                    return Err(invalid());
                }
                Ok(Self {
                    id: id.into(),
                    name: name.into(),
                    state: row["State"]
                        .as_str()
                        .ok_or_else(invalid)?
                        .to_ascii_lowercase(),
                    one_off: ownership::label(&row["Labels"], "com.docker.compose.oneoff")
                        .is_some_and(|s| s.eq_ignore_ascii_case("true")),
                    directory,
                })
            })
            .collect()
    }
    pub fn owned(&self, scope: &Scope) -> bool {
        !self.one_off
            && self
                .directory
                .as_deref()
                .filter(|s| Path::new(s).is_absolute())
                .and_then(|s| Path::new(s).canonicalize().ok())
                .as_deref()
                == Some(scope.selection.project.dir.as_path())
    }
}

#[derive(Default)]
pub(super) struct Remaining {
    running: Vec<String>,
    unremoved: Vec<String>,
    foreign: Vec<(String, String)>,
    networks: Vec<String>,
    unknown: Option<String>,
    network_error: Option<String>,
    shared_network: bool,
}

impl Remaining {
    pub fn observe(
        scope: &Scope,
        rows: Result<Vec<Container>, String>,
        networks: Result<Vec<String>, String>,
    ) -> Self {
        let mut result = Self::default();
        match networks {
            Ok(names) => result.networks = names,
            Err(reason) => result.network_error = Some(reason),
        }
        let rows = match rows {
            Ok(rows) => rows,
            Err(reason) => {
                result.unknown = Some(reason);
                return result;
            }
        };
        for row in rows {
            if row.one_off {
                result.shared_network = true;
                continue;
            }
            let owned = row.owned(scope);
            let foreign = !owned && row.directory.is_some();
            result.shared_network |= foreign;
            if matches!(row.state.as_str(), "exited" | "created" | "dead") {
                if owned {
                    result.unremoved.push(row.name);
                }
            } else if let Some(path) = row.directory.filter(|_| foreign) {
                result.foreign.push((row.name, path));
            } else {
                result.running.push(row.name);
            }
        }
        result.running.sort_by(|a, b| output::locale_cmp(a, b));
        result.running.dedup();
        result.unremoved.sort();
        result.unremoved.dedup();
        result
    }

    fn foreign(&self) -> Value {
        Value::Array(
            self.foreign
                .iter()
                .map(|(name, dir)| json!({"service":name,"workingDir":dir}))
                .collect(),
        )
    }
    fn dirs(&self) -> String {
        self.foreign
            .iter()
            .map(|(_, dir)| dir.as_str())
            .collect::<IndexSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
            .join(" or ")
    }
    pub fn confirm(self) -> Result<(), Error> {
        let mut parts = vec![];
        let mut detail = json!({"running":self.running,"foreign":self.foreign()});
        let inspect = "run `hack ps --json` to inspect, then `hack down` again";
        if !self.running.is_empty() {
            let kind = if self.running.len() == 1 {
                "a container"
            } else {
                "containers"
            };
            parts.push(format!(
                "{kind} of this instance still running ({}); {inspect}",
                self.running.join(", ")
            ));
        }
        if !self.unremoved.is_empty() {
            detail["unremoved"] = json!(self.unremoved);
            parts.push(format!("stopped containers of this instance still present ({}); run `hack down` again to remove them",self.unremoved.join(", ")));
        }
        if !self.foreign.is_empty() {
            let names = self
                .foreign
                .iter()
                .map(|(s, _)| s.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            parts.push(format!("running containers of the same Compose project started from another checkout ({names}); run `hack down` from {}",self.dirs()));
        }
        if !self.shared_network && !self.networks.is_empty() {
            let kind = if self.networks.len() == 1 {
                "a project network"
            } else {
                "project networks"
            };
            parts.push(format!(
                "{kind} still present ({}); {inspect}",
                self.networks.join(", ")
            ));
            detail["networks"] = json!(self.networks);
        }
        let mut unknown = vec![];
        for (reason, flag, key) in [
            (&self.unknown, "unknown", "reason"),
            (
                &self.network_error,
                "networksUnknown",
                "networksUnknownReason",
            ),
        ] {
            if let Some(reason) = reason {
                detail[flag] = json!(true);
                detail[key] = json!(reason);
                unknown.push(reason.as_str());
            }
        }
        if parts.is_empty() && unknown.is_empty() {
            return Ok(());
        }
        let reasons = unknown.join("; ");
        let message = if parts.is_empty() {
            format!(
                "Could not confirm that this instance stopped: {reasons}. Run `hack ps --json` to inspect, then `hack down` again."
            )
        } else {
            if !unknown.is_empty() {
                parts.push(format!(
                    "remaining state could not be confirmed ({reasons}); {inspect}"
                ));
            }
            format!("docker compose down left {}.", parts.join("; and "))
        };
        Err(Error::Lifecycle {
            code: "E_DOWN_INCOMPLETE",
            message,
            detail,
            exit: 1,
        })
    }
    pub fn retry_failure(&self, exit: i32, timeout: Option<u64>) -> Error {
        let mut detail = json!({"exitCode":exit,"retry":true,"containers":self.running,"networks":self.networks});
        let mut parts = vec![];
        let headline = if let Some(seconds) = timeout {
            detail["timedOut"] = json!(true);
            detail["capMs"] = json!(seconds * 1000);
            format!("docker compose down retry reached its {seconds}s cap before finishing")
        } else {
            format!("docker compose down retry failed (exit {exit})")
        };
        let mut remaining = |kind: &str, items: &[String], reason: &Option<String>| {
            if let Some(why) = reason {
                parts.push(format!("{kind}s could not be checked ({why})"));
                detail[format!("{kind}sUnknownReason")] = json!(why);
            } else if !items.is_empty() {
                parts.push(format!(
                    "{kind}{} still present ({})",
                    if items.len() == 1 { "" } else { "s" },
                    items.join(", ")
                ));
            }
        };
        remaining("container", &self.running, &self.unknown);
        remaining("network", &self.networks, &self.network_error);
        let mut next = "Run ".to_owned();
        if !self.foreign.is_empty() {
            let names = self
                .foreign
                .iter()
                .map(|(name, _)| name.as_str())
                .collect::<IndexSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
                .join(", ");
            let plural = if self.foreign.len() == 1 { "" } else { "s" };
            let index = usize::from(!self.running.is_empty() || self.unknown.is_some());
            parts.insert(
                index,
                format!("container{plural} from another checkout ({names})"),
            );
            detail["foreign"] = self.foreign();
            next.push_str(&format!("`hack down` from {}, then ", self.dirs()));
        }
        if parts.is_empty() {
            parts.push("no containers or project networks remain".into())
        }
        next.push_str("`hack ps --json` to inspect and `hack down` again");
        if timeout.is_some() {
            next.push_str(" (pass `--timeout <seconds>` or set `compose.downTimeoutSeconds` if cleanup needs more time)")
        }
        Error::Lifecycle {
            code: "E_COMPOSE_FAILED",
            message: format!("{headline}; {}. {next}.", parts.join(", ")),
            detail,
            exit,
        }
    }
}
