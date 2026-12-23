//! A container listing identifies members. Only a matching inspect result
//! can assert current health, start time or exit status. Project state and
//! the legacy count of running services are deliberately separate.
use super::{Checkout, Runtime};
use crate::compose::inventory::Container;
use serde::Serialize;
use std::collections::{BTreeSet, HashSet};

#[derive(Clone, Copy, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(in crate::projects) enum State {
    #[default]
    Unknown,
    Running,
    Starting,
    Stopping,
    Stopped,
    Degraded,
    Failed,
}
use State::*;

fn aggregate(states: impl IntoIterator<Item = State>) -> State {
    let mut iter = states.into_iter();
    let Some(first) = iter.next() else {
        return Unknown;
    };
    let mut result = first;
    for state in iter {
        result = match (result, state) {
            (Unknown, _) | (_, Unknown) => return Unknown,
            (a, b) if a == b => a,
            (Running | Degraded, _) | (_, Running | Degraded) => Degraded,
            (Failed, _) | (_, Failed) => Failed,
            (Stopping, _) | (_, Stopping) => Stopping,
            _ => Starting,
        }
    }
    result
}

#[derive(Clone, Copy, PartialEq)]
pub(in crate::projects) enum Role {
    Started,
    Healthy,
    Completed,
}
#[derive(Clone, PartialEq, Default)]
pub(in crate::projects) struct Definition {
    pub role: Option<Role>,
    pub profiled: bool,
    pub dependencies: Vec<String>,
}

pub(in crate::projects) fn definitions(
    yaml: &serde_yaml_ng::Mapping,
) -> Option<indexmap::IndexMap<String, Definition>> {
    let mut defs = indexmap::IndexMap::new();
    let mut roles = Vec::new();
    for (key, service) in yaml {
        let key = key.as_str()?;
        let mut def = Definition::default();
        if service.is_mapping() {
            let healthy = service.get("healthcheck").is_some_and(|hc| {
                hc.is_mapping()
                    && hc.get("disable").and_then(|d| d.as_bool()) != Some(true)
                    && !hc
                        .get("test")
                        .and_then(|t| t.as_sequence())
                        .is_some_and(|a| a.len() == 1 && a[0].as_str() == Some("NONE"))
            });
            def.role = Some(if healthy {
                Role::Healthy
            } else {
                Role::Started
            });
            def.profiled = service
                .get("profiles")
                .and_then(|p| p.as_sequence())
                .is_some_and(|items| {
                    items
                        .iter()
                        .any(|v| v.as_str().is_some_and(|s| !s.is_empty()))
                });
            if let Some(deps) = service.get("depends_on") {
                if let Some(items) = deps.as_sequence() {
                    def.dependencies
                        .extend(items.iter().filter_map(|v| v.as_str().map(String::from)));
                } else if let Some(items) = deps.as_mapping() {
                    for (name, entry) in items {
                        let name = name.as_str()?;
                        if entry.get("required").and_then(|v| v.as_bool()) != Some(false) {
                            def.dependencies.push(name.into())
                        }
                        match entry.get("condition").and_then(|v| v.as_str()) {
                            Some("service_completed_successfully") => {
                                roles.push((name, Role::Completed))
                            }
                            Some("service_healthy") => roles.push((name, Role::Healthy)),
                            _ => (),
                        }
                    }
                }
            }
        }
        defs.insert(key.to_string(), def);
    }
    for (name, role) in roles {
        if let Some(d) = defs.get_mut(name)
            && d.role.is_some()
            && d.role != Some(Role::Completed)
        {
            d.role = Some(role)
        }
    }
    Some(defs)
}

#[derive(Serialize)]
pub(in crate::projects) struct Service<'a> {
    name: &'a str,
    state: State,
    ready: Option<bool>,
    completed: Option<bool>,
    health: Option<&'a str>,
    exit_code: Option<i64>,
    started_at: Option<&'a str>,
}

fn time(text: &str) -> Option<i128> {
    if text.starts_with("0001-") {
        return None;
    }
    Some(
        time::OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339)
            .ok()?
            .unix_timestamp_nanos()
            .div_euclid(1_000_000),
    )
}

fn earliest<'a>(values: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    values
        .filter_map(|s| Some((time(s)?, s)))
        .min_by_key(|(t, _)| *t)
        .map(|(_, s)| s)
}

pub(super) struct Member<'a> {
    pub state: &'a str,
    pub health: Option<&'a str>,
    pub exit: Option<i64>,
    pub started: Option<&'a str>,
}

impl<'a> Member<'a> {
    pub fn read(container: &'a Container) -> Self {
        let base = &container.base;
        let listed = base["State"].as_str().unwrap_or_default();
        let inspect = &container.detail["State"];
        let health = inspect["Health"]["Status"]
            .as_str()
            .filter(|h| matches!(*h, "healthy" | "starting" | "unhealthy"));
        if inspect["Status"].as_str() != Some(listed)
            || (listed == "running"
                && health.is_none()
                && (!inspect["Health"].is_null()
                    || matches!(
                        base["HealthStatus"].as_str(),
                        Some("unhealthy" | "starting")
                    )))
        {
            return Self {
                state: if listed == "running" {
                    "unknown"
                } else {
                    listed
                },
                health: None,
                exit: None,
                started: None,
            };
        }
        Self {
            state: listed,
            health,
            exit: inspect["ExitCode"].as_i64().filter(|x| {
                x.unsigned_abs() <= 9_007_199_254_740_991 && matches!(listed, "exited" | "dead")
            }),
            started: inspect["StartedAt"].as_str().filter(|v| time(v).is_some()),
        }
    }
    fn state(&self) -> State {
        match self.state {
            "running" => match self.health {
                Some("unhealthy") => Degraded,
                Some("starting") => Starting,
                _ => Running,
            },
            "restarting" | "starting" => Starting,
            "stopping" => Stopping,
            "dead" | "failed" => Failed,
            "exited" => match self.exit {
                None => Unknown,
                Some(0) => Stopped,
                _ => Failed,
            },
            "stopped" | "absent" | "created" => Stopped,
            _ => Unknown,
        }
    }
    fn ready(&self, role: Role) -> Option<bool> {
        let state = self.state();
        if state == Unknown {
            return None;
        }
        Some(match role {
            Role::Completed => {
                state == Stopped && matches!(self.state, "exited" | "stopped") && self.exit? == 0
            }
            Role::Healthy => self.state == "running" && self.health? == "healthy",
            Role::Started => state == Running,
        })
    }
}
fn same<T: Copy + PartialEq>(mut values: impl Iterator<Item = Option<T>>) -> Option<T> {
    let v = values.next()??;
    values.all(|item| item == Some(v)).then_some(v)
}
fn ready(members: &[Member], role: Role) -> Option<bool> {
    let mut result = Some(true);
    for item in members {
        match item.ready(role) {
            Some(false) => return Some(false),
            None => result = None,
            _ => (),
        }
    }
    result
}
fn service<'a>(
    name: &'a str,
    role: Option<Role>,
    members: &[Member<'a>],
    available: bool,
) -> Service<'a> {
    if !available || members.is_empty() {
        return Service {
            name,
            state: if available { Stopped } else { Unknown },
            ready: available.then_some(false),
            completed: available.then_some(false),
            health: None,
            exit_code: None,
            started_at: None,
        };
    }
    let mixed = members.iter().any(|m| m.state == "running")
        && members
            .iter()
            .any(|m| matches!(m.state, "exited" | "dead" | "stopped" | "absent"));
    let ready = role.and_then(|role| ready(members, role));
    Service {
        name,
        state: if mixed {
            Degraded
        } else {
            aggregate(members.iter().map(Member::state))
        },
        ready,
        completed: if role == Some(Role::Completed) {
            ready
        } else {
            None
        },
        health: same(members.iter().map(|m| m.health)),
        exit_code: same(members.iter().map(|m| m.exit)),
        started_at: earliest(members.iter().filter_map(|m| m.started)),
    }
}

pub(in crate::projects) struct Summary<'a> {
    pub state: State,
    pub started: Option<&'a str>,
    pub services: Vec<Service<'a>>,
}

pub(in crate::projects) fn observe<'a>(
    info: &'a Checkout,
    runtime: Option<&'a Runtime>,
    available: bool,
) -> Summary<'a> {
    let mut names: BTreeSet<_> = info.services.iter().flatten().map(String::as_str).collect();
    let mut needed = HashSet::new();
    let mut pending = names
        .iter()
        .copied()
        .filter(|name| info.defs.get(*name).is_none_or(|def| !def.profiled))
        .collect::<Vec<_>>();
    if let Some(runtime) = runtime.filter(|_| available) {
        for name in runtime.services.keys() {
            names.insert(name);
            pending.push(name)
        }
    }
    while let Some(name) = pending.pop() {
        if needed.insert(name)
            && let Some(d) = info.defs.get(name)
        {
            pending.extend(d.dependencies.iter().map(String::as_str));
        }
    }
    let services = names
        .into_iter()
        .map(|name| {
            let members = runtime
                .and_then(|p| p.services.get(name))
                .map(|containers| containers.iter().map(Member::read).collect::<Vec<_>>())
                .unwrap_or_default();
            service(
                name,
                info.defs.get(name).and_then(|d| d.role),
                &members,
                available,
            )
        })
        .collect::<Vec<_>>();
    let mut active = services
        .iter()
        .filter(|s| needed.contains(s.name) && s.completed != Some(true))
        .map(|s| s.state)
        .peekable();
    let state = if !available || services.is_empty() {
        Unknown
    } else if active.peek().is_none() {
        Stopped
    } else {
        aggregate(active)
    };
    Summary {
        state,
        started: earliest(services.iter().filter_map(|s| s.started_at)),
        services,
    }
}

pub(in crate::projects) fn direct(
    observation: &crate::native::direct::listing::Observation,
) -> (Summary<'_>, Option<&'static str>) {
    use crate::native::direct::listing::Observation;
    let mut services = Vec::new();
    let (state, reason) = match observation {
        Observation::Unavailable => (Unknown, Some("observation-unavailable")),
        Observation::NotStarted => (Stopped, None),
        Observation::Pending => (Starting, None),
        Observation::Degraded => (Degraded, Some("native-runtime-degraded")),
        Observation::Observed(items) => {
            for item in items {
                let member = Member {
                    state: &item.state,
                    health: None,
                    exit: item.exit_code.map(i64::from),
                    started: None,
                };
                let role = if item.completed {
                    Role::Completed
                } else {
                    Role::Started
                };
                services.push(service(&item.service, Some(role), &[member], true));
            }
            let mut active = services
                .iter()
                .filter(|s| s.completed != Some(true))
                .map(|s| s.state)
                .peekable();
            let state = if !services.is_empty() && active.peek().is_none() {
                Stopped
            } else {
                aggregate(active)
            };
            (state, None)
        }
    };
    (
        Summary {
            state,
            started: None,
            services,
        },
        reason,
    )
}

#[cfg(test)]
mod native_tests {
    use super::*;
    use crate::native::direct::listing::{Item, Observation};
    #[test]
    fn observations_distinguish_a_completed_dependency_from_a_stopped_project() {
        let setup = || Item {
            service: "setup".into(),
            state: "exited".into(),
            exit_code: Some(0),
            completed: true,
        };
        let observation = Observation::Observed(vec![
            setup(),
            Item {
                service: "web".into(),
                state: "running".into(),
                exit_code: None,
                completed: false,
            },
        ]);
        let (s, reason) = direct(&observation);
        assert!(s.state == Running && reason.is_none());
        assert_eq!(s.services[0].completed, Some(true));
        assert_eq!(s.services[1].ready, Some(true));
        assert_eq!(s.services[1].completed, None);
        assert!(direct(&Observation::Observed(vec![setup()])).0.state == Stopped);
        for (input, state, reason) in [
            (Observation::NotStarted, Stopped, None),
            (Observation::Pending, Starting, None),
            (
                Observation::Unavailable,
                Unknown,
                Some("observation-unavailable"),
            ),
            (
                Observation::Degraded,
                Degraded,
                Some("native-runtime-degraded"),
            ),
        ] {
            let (summary, actual) = direct(&input);
            assert!(summary.state == state && summary.services.is_empty());
            assert_eq!(actual, reason);
        }
    }
}
