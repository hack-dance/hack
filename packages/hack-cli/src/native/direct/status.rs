//! A running VM alone doesn't establish service readiness. Validate the reply
//! against the selected plan and boot before projecting the user-facing rows.
pub(super) const NOT_SET_UP: &str =
    "The native runtime is not set up yet. Run hack native setup, then try again.";
mod overview;
mod ready;
use crate::{
    output,
    saved::direct::{Run, valid_boot},
};
use hack_runtime_core::project::RoutingPlan;
pub(super) use ready::LifecycleReport;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    io,
};

#[derive(Deserialize)]
pub(super) struct Status {
    pub phase: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub boot: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    plan: Option<String>,
    pub running: bool,
    pub graceful: Option<bool>,
    ready: bool,
    pub services: Vec<String>,
    completed: Vec<String>,
    containers: Vec<Container>,
    forwards: Vec<Forward>,
    routes: Vec<Route>,
}
#[derive(Deserialize)]
struct Container {
    id: String,
    pid: u32,
    state: String,
    exit_code: i32,
    #[serde(rename = "memory_current_bytes")]
    _memory: u64,
}
#[derive(Deserialize)]
struct Forward {
    service_id: String,
    guest_port: u16,
    host_port: u16,
    published: bool,
}
#[derive(Clone, Deserialize)]
struct Route {
    service: String,
    hostname: String,
    target: u16,
    port: u16,
}

fn bound(routes: &[Route], site: &crate::config::routes::Endpoint) -> bool {
    let Ok(url) = url::Url::parse(&site.url) else {
        return false;
    };
    routes.iter().any(|route| {
        route.service == site.service
            && route.target == site.target
            && url.host_str() == Some(&route.hostname)
    })
}

fn listener(client: &super::Client<'_>, run: &Run, port: u16) -> Option<()> {
    let project = client.project;
    let config = super::definition::settings(project, &project.root)?;
    let name = if super::definition::authored(&config) {
        config["name"].as_str()?.to_owned()
    } else {
        super::Compose::read(project, &project.root)?.name
    };
    crate::native::https::DirectRoutes::observed(
        &project.root,
        &name,
        &client.candidate()?,
        run,
        port,
    )
}

fn published(
    routes: &[Route],
    site: &crate::config::routes::Endpoint,
    client: &super::Client<'_>,
    run: &Run,
) -> bool {
    bound(routes, site)
        && url::Url::parse(&site.url)
            .ok()
            .and_then(|u| u.port_or_known_default())
            .is_some_and(|port| listener(client, run, port).is_some())
}

pub(super) fn service_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

impl Status {
    pub fn check(&self, run: &Run) -> Option<()> {
        let mut services = HashSet::new();
        let mut processes = HashSet::new();
        let mut completed = HashSet::new();
        let mut ports = HashSet::new();
        let mut forwards = HashSet::new();
        if !matches!(
            self.phase.as_str(),
            "idle" | "starting" | "running" | "stopping"
        ) || self.boot.as_deref().is_some_and(|b| !valid_boot(b))
            || self.plan.as_ref().is_some_and(|s| {
                s.len() != 64
                    || !s
                        .bytes()
                        .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
            })
            || (self.ready
                && (!self.running
                    || (self.boot.is_none()
                        && !(self.phase == "starting"
                            && run.direct.phase == super::Phase::Starting))))
            || (self.phase == "idle" && (self.running || self.boot.is_some()))
            || (self.phase == "running"
                && (self.plan.as_ref() != Some(&run.plan_id) || self.boot.is_none()))
            || (self.phase != "idle" && run.direct.boot.is_some() && run.direct.boot != self.boot)
            || self.services.len() > 32
            || self.forwards.len() > 64
            || self.routes.len() > 256
            || self
                .services
                .iter()
                .any(|s| !service_name(s) || !services.insert(s))
            || self
                .completed
                .iter()
                .any(|s| !services.contains(s) || !completed.insert(s))
            || self.containers.iter().any(|c| {
                !services.contains(&c.id)
                    || !processes.insert(&c.id)
                    || !matches!(c.state.as_str(), "running" | "exited" | "frozen")
            })
            || self.forwards.iter().any(|p| {
                !services.contains(&p.service_id)
                    || p.host_port == 0
                    || p.guest_port == 0
                    || !ports.insert(p.host_port)
                    || !forwards.insert((&p.service_id, p.guest_port))
            })
            || self.routes.iter().any(|r| {
                r.hostname.is_empty()
                    || r.hostname.len() > 253
                    || r.hostname.chars().any(char::is_control)
                    || !self.forwards.iter().any(|p| {
                        p.service_id == r.service
                            && p.host_port == r.port
                            && p.guest_port == r.target
                    })
            })
        {
            return None;
        }
        Some(())
    }

    #[cfg(direct_authored)]
    pub(super) fn owns_alias(&self, site: &crate::config::routes::Endpoint, alias: &str) -> bool {
        self.routes.iter().any(|route| {
            route.service == site.service && route.target == site.target && route.hostname == alias
        })
    }

    #[cfg(direct_authored)]
    pub(super) fn serves(
        &self,
        client: &super::Client<'_>,
        run: &Run,
        site: &crate::config::routes::Endpoint,
    ) -> bool {
        self.running
            && self.phase == "running"
            && self.pid(&site.service).is_some_and(|pid| pid != 0)
            && !self.exited(&site.service)
            && published(&self.routes, site, client, run)
    }

    pub fn routes_match(&self, expected: &BTreeMap<String, RoutingPlan>) -> bool {
        let mut remaining = HashSet::new();
        for (service, route) in expected {
            for hostname in &route.hostnames {
                if !remaining.insert((service, hostname, route.port)) {
                    return false;
                }
            }
        }
        remaining.len() == self.routes.len()
            && self
                .routes
                .iter()
                .all(|r| remaining.remove(&(&r.service, &r.hostname, r.target)))
    }

    fn container(&self, name: &str) -> Option<&Container> {
        self.containers.iter().find(|c| c.id == name)
    }
    pub fn exited(&self, name: &str) -> bool {
        self.container(name).is_some_and(|c| c.state == "exited")
    }
    pub fn pid(&self, name: &str) -> Option<u32> {
        Some(self.container(name)?.pid)
    }
    pub fn ready(&self) -> bool {
        self.ready
            && self.phase == "running"
            && !self.services.is_empty()
            && self.services.iter().all(|s| {
                self.container(s).is_some_and(|c| {
                    if self.completed.contains(s) {
                        c.state == "exited" && c.exit_code == 0
                    } else {
                        c.state == "running"
                    }
                })
            })
    }
    pub fn report(&self, run: &Run) -> Option<Report> {
        if self.phase == "idle" {
            return Some(Report::empty("not_started", None));
        }
        if !self.running {
            return Some(Report::empty("runtime_not_running", Some(run.run.clone())));
        }
        let ready = self.ready();
        let mut result = Report::empty(
            if ready {
                "observed"
            } else {
                "runtime_degraded"
            },
            Some(run.run.clone()),
        );
        result.phase = Some(if ready {
            "ready-observed".into()
        } else {
            self.phase.clone()
        });
        result.readiness = ready.then_some("ready");
        result.routes.clone_from(&self.routes);
        for service in &self.services {
            let container = self.container(service);
            let state = container.map_or("absent", |c| c.state.as_str());
            result.items.push(Row {
                service: service.clone(),
                dashboard_shell: None,
                address: None,
                container: match container {
                    Some(c) => Some(container_id(run, service, c.pid)?),
                    None => None,
                },
                phase: if state == "running" {
                    "running"
                } else {
                    "stopped"
                },
                state: state.into(),
                health: None,
                exit_code: container.and_then(|c| (state == "exited").then_some(c.exit_code)),
                readiness: Some(if self.completed.contains(service) {
                    "completed"
                } else {
                    "started"
                }),
            });
        }
        for forward in self.forwards.iter().filter(|p| p.published) {
            result.ports.push(Port {
                service: forward.service_id.clone(),
                port: forward.host_port,
                target: forward.guest_port,
                state: "observed",
            });
        }
        Some(result)
    }
}

pub(super) fn container_id(run: &Run, id: &str, pid: u32) -> Option<String> {
    let tuple = serde_json::to_vec(&(&run.owner, &run.run, &run.direct.boot, id, pid)).ok()?;
    Some(format!(
        "{:x}",
        hack_runtime_core::Hex(Sha256::digest(tuple))
    ))
}

#[derive(Serialize)]
pub(super) struct Report {
    #[serde(rename = "dashboardDirect", skip_serializing_if = "Option::is_none")]
    pub(super) dashboard: Option<String>,
    backend: &'static str,
    run: Option<String>,
    phase: Option<String>,
    items: Vec<Row>,
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    readiness: Option<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    ports: Vec<Port>,
    #[serde(skip_serializing_if = "Option::is_none")]
    env: Option<Box<crate::compose::EnvironmentReport>>,
    #[serde(rename = "imageTags", skip_serializing_if = "Vec::is_empty")]
    tags: Vec<serde_json::Value>,
    #[serde(skip)]
    routes: Vec<Route>,
    #[serde(skip)]
    sites: Vec<crate::compose::NativeSite>,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    summary: Option<Box<crate::projects::NativeSummary>>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    service: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    address: Option<String>,
    container: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dashboard_shell: Option<String>,
    phase: &'static str,
    state: String,
    health: Option<String>,
    exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    readiness: Option<&'static str>,
}
#[derive(Serialize)]
struct Port {
    service: String,
    port: u16,
    target: u16,
    state: &'static str,
}

impl Report {
    /// Only dashboard status carries the binding used by interactive exec.
    pub(super) fn identify_shells(&mut self) {
        if self.readiness == Some("ready") && self.status == "observed" {
            for row in &mut self.items {
                if row.state == "running" && row.readiness == Some("started") {
                    row.dashboard_shell.clone_from(&row.container);
                }
            }
        }
    }
    pub(super) fn listing(self) -> super::listing::Observation {
        use super::listing::{Item, Observation};
        match self.status {
            "pending" => Observation::Pending,
            "not_started" => Observation::NotStarted,
            "runtime_degraded" => Observation::Degraded,
            "observed" => Observation::Observed(
                self.items
                    .into_iter()
                    .map(|item| Item {
                        service: item.service,
                        state: item.state,
                        completed: item.readiness == Some("completed"),
                        exit_code: item.exit_code,
                    })
                    .collect(),
            ),
            _ => Observation::Unavailable,
        }
    }

    pub fn empty(status: &'static str, run: Option<String>) -> Self {
        Self {
            backend: "native",
            run,
            phase: None,
            items: Vec::new(),
            status,
            readiness: None,
            ports: Vec::new(),
            env: None,
            tags: Vec::new(),
            routes: Vec::new(),
            sites: Vec::new(),
            summary: None,
            dashboard: None,
        }
    }

    pub fn observe(
        &mut self,
        client: &super::Client<'_>,
        store: &super::Store,
        run: &Run,
        cmd: &super::Invocation,
    ) {
        let running = self
            .items
            .iter()
            .filter(|row| row.state == "running")
            .map(|row| row.service.as_str())
            .collect();
        self.env = super::environment::describe(client, store, run, cmd, running).map(Box::new);
    }
    fn state_notice(&self, out: &mut dyn io::Write) -> io::Result<()> {
        if self.status == "pending" {
            return writeln!(
                out,
                "Native project startup is pending: a foreground up is starting, or an interrupted start retained its intent. No current service status is confirmed."
            );
        }
        match self.status {
            "runtime_not_set_up" => writeln!(out, "{NOT_SET_UP}")?,
            "not_started" => writeln!(out, "Native project has not been started.")?,
            "runtime_not_running" => writeln!(
                out,
                "Native runtime is not running; no services are running."
            )?,
            _ => (),
        }
        Ok(())
    }

    fn freshness(&self, out: &mut dyn io::Write) -> io::Result<()> {
        if let Some(env) = &self.env
            && let Some(command) = &env.apply_command
        {
            let (subject, names) = if env.stale_services.is_empty() {
                ("Env sources", &env.modified_sources)
            } else {
                ("Env", &env.stale_services)
            };
            writeln!(
                out,
                "{subject} changed since this instance started ({}). apply with: {command}",
                names.join(", ")
            )?;
        }

        Ok(())
    }
    pub fn render(&self, wide: bool, out: &mut dyn io::Write) -> io::Result<()> {
        if self.summary.is_some() {
            return self.status_view(out);
        }
        self.state_notice(out)?;
        if self.status == "pending" {
            return Ok(());
        }
        let mut rows = vec![vec!["SERVICE".into(), "ADDRESS".into(), "STATE".into()]];
        if wide {
            rows[0].extend(["CONTAINER".into(), "EXIT CODE".into(), "PORTS".into()]);
        }
        for row in &self.items {
            let ports: Vec<_> = self
                .ports
                .iter()
                .filter(|p| p.service == row.service)
                .map(|p| format!("127.0.0.1:{}", p.port))
                .collect();
            let addresses = self
                .sites
                .iter()
                .filter(|s| s.service.as_ref() == Some(&row.service))
                .map(|s| s.url.as_str())
                .chain(ports.iter().map(String::as_str))
                .collect::<Vec<_>>();
            let address = if addresses.is_empty() {
                "no address".into()
            } else {
                addresses.join(", ")
            };
            let state = row
                .exit_code
                .map_or_else(|| row.state.clone(), |code| format!("exited ({code})"));
            let mut cells = vec![row.service.clone(), address, state];
            if wide {
                let observed = ports
                    .iter()
                    .map(|p| format!("{p} (observed)"))
                    .collect::<Vec<_>>()
                    .join(", ");
                cells.extend([
                    row.container.clone().unwrap_or_else(|| "-".into()),
                    row.exit_code.map_or_else(|| "-".into(), |n| n.to_string()),
                    if ports.is_empty() {
                        "-".into()
                    } else {
                        observed
                    },
                ]);
            }
            rows.push(cells);
        }
        let n = self.items.len();
        if n > 0 || self.status != "runtime_degraded" {
            output::table_to(
                out,
                &rows,
                &format!("{n} service{}", if n == 1 { "" } else { "s" }),
            )?;
        }
        if wide {
            self.render_tags(out)?;
        }
        self.freshness(out)?;
        match self.status {
            "not_started" => writeln!(out, "nothing running. try: hack up"),
            "runtime_degraded" => writeln!(
                out,
                "runtime is degraded · retain data and stop with hack down"
            ),
            _ => Ok(()),
        }
    }
}

impl Report {
    pub(super) fn site<'a>(
        &'a self,
        site: &'a crate::compose::NativeSite,
    ) -> crate::routes::Route<'a> {
        let mut running = self.items.iter().filter(|item| item.state == "running");
        let service = site
            .service
            .as_deref()
            .or_else(|| running.next().map(|item| item.service.as_str()));
        let serving =
            match self.status {
                "observed" => Some(self.items.iter().any(|it| {
                    it.state == "running" && service.is_none_or(|name| it.service == name)
                })),
                "not_started" | "runtime_not_running" | "runtime_not_set_up" => Some(false),
                _ => None,
            };
        let direct = if serving == Some(true) {
            url::Url::parse(&site.url).ok().and_then(|url| {
                let ports = self
                    .ports
                    .iter()
                    .filter(|p| p.state == "observed" && Some(p.service.as_str()) == service)
                    .map(|p| ("127.0.0.1".to_owned(), p.port, p.target));
                crate::compose::ports::endpoint(&url, ports, site.upstream.as_ref())
            })
        } else {
            None
        };
        crate::routes::Route {
            url: &site.url,
            service,
            serving,
            direct,
            backend: crate::routes::Backend::Native(&site.dev, None),
        }
    }
}

// Route metadata in an editable Compose file is a request. A running service
// only owns the name if its boot and the selected frontend agree.
fn compose_binding(routes: &[Route], site: &crate::compose::NativeSite, port: u16) -> bool {
    let Ok(url) = url::Url::parse(&site.url) else {
        return false;
    };
    url.scheme() == "https"
        && url.port_or_known_default() == Some(port)
        && routes.iter().any(|route| {
            site.service.as_deref() == Some(&route.service)
                && url.host_str() == Some(&route.hostname)
                && site.upstream.as_ref()
                    == Some(&crate::compose::ports::Upstream::http(route.target))
        })
}

impl Report {
    pub(super) fn open_site<'a>(
        &'a self,
        site: &'a crate::compose::NativeSite,
        client: &super::Client<'_>,
        run: &Run,
    ) -> crate::routes::Route<'a> {
        let mut result = self.site(site);
        // Projects without a proxy can still open the default service.
        if result.serving == Some(true) && (!self.routes.is_empty() || site.upstream.is_some()) {
            let live = url::Url::parse(&site.url)
                .ok()
                .and_then(|url| url.port_or_known_default())
                .is_some_and(|port| {
                    compose_binding(&self.routes, site, port)
                        && listener(client, run, port).is_some()
                });
            if !live {
                result.serving = Some(false);
                result.direct = None;
            } else if let Some(local) = site.local.as_deref()
                && self.routes.iter().any(|route| {
                    route.hostname == local
                        && Some(route.service.as_str()) == site.service.as_deref()
                        && site.upstream.as_ref()
                            == Some(&crate::compose::ports::Upstream::http(route.target))
                })
            {
                result.backend = crate::routes::Backend::Native(&site.dev, Some(local));
            }
        }
        result
    }
}

#[cfg(test)]
mod route_tests {
    use super::*;
    #[test]
    fn compose_host_and_target_must_belong_to_the_observed_listener() {
        use crate::compose::{NativeSite, ports::Upstream};
        let routes = [Route {
            service: "web".into(),
            hostname: "shop.test".into(),
            target: 8080,
            port: 20001,
        }];
        let mut site = NativeSite {
            url: "https://shop.test:9443".into(),
            service: Some("web".into()),
            dev: "shop.test".into(),
            upstream: Some(Upstream::http(8080)),
            notice: None,
            local: None,
        };
        assert!(compose_binding(&routes, &site, 9443));
        assert!(!compose_binding(&routes, &site, 443));
        assert!(!compose_binding(&[], &site, 9443));
        site.upstream = Some(Upstream::http(20001));
        assert!(!compose_binding(&routes, &site, 9443));
        site.upstream = Some(Upstream::http(8080));
        site.service = Some("api".into());
        assert!(!compose_binding(&routes, &site, 9443));
        site.service = Some("web".into());
        site.url = "https://other.test".into();
        assert!(!compose_binding(&routes, &site, 443));
        site.url = "https://shop.test".into();
        assert!(compose_binding(&routes, &site, 443));
    }
    #[test]
    fn live_route_must_serve_the_selected_hostname_and_exact_upstream() {
        let mut site = crate::config::routes::Endpoint {
            root: ".".into(),
            dev: "lab.test".into(),
            service: "web".into(),
            target: 8080,
            url: "https://login.test:9443".into(),
        };
        let actual = [Route {
            service: "web".into(),
            hostname: "login.test".into(),
            target: 8080,
            port: 20001,
        }];
        assert!(bound(&actual, &site));
        assert!(!bound(&[], &site));
        site.target = 20001;
        assert!(!bound(&actual, &site));
        site.target = 8080;
        site.service = "other".into();
        assert!(!bound(&actual, &site));
        site.service = "web".into();
        site.url = "https://lab.test".into();
        assert!(!bound(&actual, &site));
    }
}
