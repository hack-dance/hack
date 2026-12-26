//! Enrich a verified per-project VM observation with local registry data.
//! Service status remains available when the editable Compose file or an
//! image receipt is missing. Neither read needs to connect to a pool.
use super::{
    super::{Client, Compose, Invocation, input, prepare},
    Report,
};
use crate::{
    compose::NativeIdentity,
    config::routes::Endpoint,
    output,
    projects::NativeSummary,
    routes::{Lookups, Ready},
};
use hack_runtime_core::{Candidate, provider::image_ensure};
use serde_json::Value;
use std::{collections::HashSet, io, sync::atomic::AtomicUsize};

fn image_tags(candidate: &Candidate, doc: &serde_yaml_ng::Value) -> Option<Vec<Value>> {
    let references = doc
        .get("services")?
        .as_mapping()?
        .values()
        .filter_map(|s| s.get("image")?.as_str());
    tags(candidate, references)
}

fn tags<'a>(candidate: &Candidate, images: impl Iterator<Item = &'a str>) -> Option<Vec<Value>> {
    let mut seen = HashSet::new();
    let references = images
        .filter(|s| {
            (1..=512).contains(&s.len())
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._:/-".contains(&b))
                && !crate::config::images::content_id(s)
                && seen.insert(*s)
        })
        .collect::<Vec<_>>();
    image_ensure::tag_status(candidate, &references)
        .ok()?
        .into_iter()
        .map(|tag| serde_json::to_value(tag).ok())
        .collect()
}

impl Report {
    pub(in crate::native::direct) fn before_start(
        client: &Client<'_>,
        store: Option<&super::super::Store>,
        cmd: &Invocation,
    ) -> Option<Self> {
        super::super::state::vacant(client, store, |before| {
            let mut report = Self::empty(before, None);
            report.supplement(client, cmd, None)?;
            Some(report)
        })
    }

    pub(in crate::native::direct) fn supplement(
        &mut self,
        client: &Client<'_>,
        cmd: &Invocation,
        run: Option<&super::Run>,
    ) -> Option<()> {
        let project = client.project;
        let status = cmd.path == "status";
        let mut selected = None;
        if cfg!(direct_authored)
            && crate::inputs::Authored::selected_path(project, project.origin(cmd)).is_some()
        {
            self.authored_tags(client, cmd, run);
            if let Some(site) = self.authored_endpoint(client, cmd, run) {
                self.add_authored_site(&site);
                selected = Some(site);
            }
        } else if let Some((_, mut yaml)) = input::document(project) {
            if cmd.flag("json") || cmd.flag("wide") {
                self.tags = client
                    .candidate()
                    .and_then(|c| image_tags(&c, &yaml))
                    .unwrap_or_default();
            }
            if (status || !cmd.flag("json"))
                && let Some(compose) = Compose::read(project, project.origin(cmd))
            {
                self.compose_sites(client, run, &compose, &mut yaml);
            }
        }
        if status {
            // Only ps requests per-service readiness. Both commands retain
            // overall readiness, including a completed dependency.
            for item in &mut self.items {
                item.readiness = None;
            }
            let config = super::super::definition::settings(project, project.origin(cmd))?;
            self.summary = Some(NativeSummary::read(project, &config, || {
                self.routes(client.signal)
            })?);
        }
        if let Some(site) = selected {
            // Name resolution can outlive the lease. Check the selected input
            // and the listener again before publishing either JSON view.
            if self.authored_endpoint(client, cmd, run).as_ref() != Some(&site) {
                return None;
            }
            let row = self
                .items
                .iter_mut()
                .find(|item| item.service == site.service)?;
            row.address = Some(site.url);
        }
        Some(())
    }

    fn compose_sites(
        &mut self,
        client: &Client<'_>,
        run: Option<&super::Run>,
        compose: &Compose,
        yaml: &mut serde_yaml_ng::Value,
    ) {
        // Without a Direct receipt the configured site can be shown as
        // stopped. A retained run must prove this boot still owns the route.
        if run.is_some_and(|r| {
            r.direct.phase != super::super::Phase::Running
                || r.direct.boot.is_none()
                || self.status != "observed"
        }) {
            self.sites.clear();
            return;
        }
        let project = client.project;
        let identity = NativeIdentity {
            project,
            settings: &compose.settings,
            name: &compose.name,
            branch: client.branch,
            https: prepare::https_port(project, client.home, compose).flatten(),
        };
        let mut sites = identity.status_sites(yaml).unwrap_or_default();
        if run.is_some() && !sites.is_empty() {
            // Check the shared listener once even for sites with many aliases.
            let live = run.zip(identity.https).and_then(|(run, port)| {
                crate::native::https::DirectRoutes::observed(
                    &project.root,
                    &compose.name,
                    &client.candidate()?,
                    run,
                    port,
                )?;
                Some(port)
            });
            sites.retain(|site| {
                live.is_some_and(|port| super::compose_binding(&self.routes, site, port))
            });
        }
        self.sites = sites;
    }

    /// A registry row has no trusted endpoint of its own. Reuse the exact
    /// observation behind the service rows and the same lease checks as ps.
    pub(in crate::native::direct) fn registered_routes(
        &mut self,
        client: &Client<'_>,
        run: &super::Run,
    ) -> Option<Vec<Ready>> {
        if self.status != "observed" || self.phase.is_none() {
            return Some(Vec::new());
        }
        let project = client.project;
        if super::super::definition::authored(&super::super::definition::settings(
            project,
            &project.root,
        )?) {
            let endpoint = || {
                crate::config::routes::registered_endpoint(
                    project,
                    client.signal,
                    &run.profiles,
                    run.effective_env_name.clone(),
                )
            };
            let site = endpoint()?;
            if !self.authored_live(client, run, &site) {
                return Some(Vec::new());
            }
            self.add_authored_site(&site);
            let routes = self.routes(client.signal)?;
            return (endpoint()? == site && self.authored_live(client, run, &site))
                .then_some(routes);
        }
        let (digest, mut yaml) = input::document(project)?;
        let compose = Compose::read(project, &project.root)?;
        self.compose_sites(client, Some(run), &compose, &mut yaml);
        let routes = self.routes(client.signal)?;
        (input::document(project)?.0 == digest).then_some(routes)
    }

    fn authored_tags(&mut self, client: &Client<'_>, cmd: &Invocation, run: Option<&super::Run>) {
        let profiles = run.map_or(&[][..], |run| &run.profiles);
        let overlay = run.map(|run| run.effective_env_name.clone());
        if (cmd.flag("json") || cmd.flag("wide"))
            && let Some(graph) = crate::config::GraphPlan::for_start(
                client.project,
                client.branch,
                profiles,
                overlay,
                client.signal,
            )
            && let Some(c) = client.candidate()
        {
            let plan = &graph.plan;
            let images = plan
                .services
                .values()
                .chain(plan.jobs.values())
                .filter_map(|s| s.image.as_deref());
            let current = tags(&c, images).unwrap_or_default();
            if graph.check(client.signal).is_some() {
                self.tags = current;
            }
        }
    }

    fn authored_live(&self, client: &Client<'_>, run: &super::Run, site: &Endpoint) -> bool {
        self.status == "observed"
            && run.direct.phase == super::super::Phase::Running
            && run.direct.boot.is_some()
            && site.root == client.project.root
            && self
                .items
                .iter()
                .any(|item| item.service == site.service && item.state == "running")
            && super::published(&self.routes, site, client, run)
    }

    fn authored_endpoint(
        &self,
        client: &Client<'_>,
        cmd: &Invocation,
        run: Option<&super::Run>,
    ) -> Option<Endpoint> {
        let run = run?;
        if self.routes.is_empty() || self.status != "observed" {
            return None;
        }
        let site = crate::config::routes::selected_endpoint(
            cmd,
            client.signal,
            &run.profiles,
            Some(run.effective_env_name.clone()),
        )?
        .ok()?;
        self.authored_live(client, run, &site).then_some(site)
    }

    fn add_authored_site(&mut self, site: &Endpoint) {
        self.sites.push(crate::compose::NativeSite {
            url: site.url.clone(),
            service: Some(site.service.clone()),
            dev: site.dev.clone(),
            upstream: Some(crate::compose::ports::Upstream::http(site.target)),
            notice: None,
            local: None,
        });
    }

    fn routes(&self, signal: &AtomicUsize) -> Option<Vec<Ready>> {
        let mut lookups = Lookups::default();
        let mut seen = HashSet::new();
        self.sites
            .iter()
            .filter(|site| seen.insert(&site.url))
            .map(|site| lookups.inspect(self.site(site), signal))
            .collect()
    }

    pub(super) fn status_view(&self, out: &mut dyn io::Write) -> io::Result<()> {
        let Some(summary) = &self.summary else {
            return Err(io::ErrorKind::InvalidData.into());
        };
        summary.header(out)?;
        self.state_notice(out)?;
        NativeSummary::services(
            out,
            self.items.iter().map(|item| {
                [
                    &*item.service,
                    item.container.as_deref().unwrap_or_default(),
                    &*item.state,
                    item.health.as_deref().unwrap_or_default(),
                ]
            }),
        )?;
        if !self.ports.is_empty() {
            let mut rows = vec![vec![
                "NATIVE SERVICE".into(),
                "PUBLISHED PORT".into(),
                "STATE".into(),
            ]];
            for p in &self.ports {
                rows.push(vec![
                    p.service.clone(),
                    format!("127.0.0.1:{}", p.port),
                    p.state.into(),
                ]);
            }
            output::table_to(
                out,
                &rows,
                &format!("{} published port(s)", self.ports.len()),
            )?;
        }
        self.freshness(out)?;
        summary.footer(out)
    }

    pub(super) fn render_tags(&self, out: &mut dyn io::Write) -> io::Result<()> {
        let mut rows = vec![vec![
            "IMAGE TAG".into(),
            "RESOLVED DIGEST".into(),
            "IMAGE ID".into(),
            "PLATFORM".into(),
            "RESOLVED AT".into(),
        ]];
        for tag in &self.tags {
            for item in tag["selections"].as_array().into_iter().flatten() {
                let when = item["resolved_at_unix_seconds"]
                    .as_i64()
                    .or_else(|| tag["resolved_at_unix_seconds"].as_i64())
                    .and_then(|s| time::OffsetDateTime::from_unix_timestamp(s).ok())
                    .map(output::timestamp)
                    .unwrap_or_default();
                rows.push(vec![
                    tag["reference"].as_str().unwrap_or_default().to_owned(),
                    item["source_digest"]
                        .as_str()
                        .or_else(|| tag["source_digest"].as_str())
                        .unwrap_or_default()
                        .to_owned(),
                    item["image_id"].as_str().unwrap_or_default().to_owned(),
                    item["platform"].as_str().unwrap_or_default().to_owned(),
                    when,
                ]);
            }
        }
        if rows.len() > 1 {
            output::table_to(
                out,
                &rows,
                &format!("{} image selection(s)", rows.len() - 1),
            )?;
        }
        Ok(())
    }
}
