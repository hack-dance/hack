//! Public runtime metadata for every declared workload. Resolution has
//! already selected the effective branch and origins. In particular, a
//! pinned origin must not acquire an instance prefix a second time.
use super::{Hosts, Identity, Routes};
use hack_config_compiler::{
    environment::{EnvMetadata, MAX_RUNTIME_METADATA_VALUE_BYTES},
    model::Plan,
    routing::{self, RoutingResolution},
};
use indexmap::{IndexMap, IndexSet};
use std::collections::BTreeMap;

fn host(origin: &str) -> Option<String> {
    url::Url::parse(origin).ok()?.host_str().map(str::to_owned)
}
fn resolved(routing: &RoutingResolution) -> Option<Hosts> {
    let origin = match &routing.oauth_alias {
        Some(name) => Some(routing.aliases.get(name)?),
        None => routing
            .derived_oauth_alias
            .as_ref()
            .filter(|s| *s == &routing.project_origin),
    };
    Some(Hosts {
        dev: host(&routing.project_origin)?,
        alias: match origin {
            Some(o) => Some(host(o)?),
            None => None,
        },
    })
}

fn generated(plan: &Plan, branch: Option<&str>) -> Hosts {
    let base = plan
        .dev_host
        .clone()
        .unwrap_or_else(|| format!("{}.hack.local", plan.name));
    let alias = plan
        .oauth
        .as_ref()
        .filter(|s| s.enabled == Some(true))
        .and_then(|s| routing::runtime_oauth_alias_host(&base, s.tld.as_deref(), branch));
    let dev = match branch {
        Some(name) => format!("{name}.{base}"),
        None => base,
    };
    Hosts { dev, alias }
}

fn services<'a>(
    metadata: &'a EnvMetadata,
    routing: Option<&RoutingResolution>,
) -> Option<IndexMap<&'a str, Routes>> {
    let mut routes: BTreeMap<&str, IndexSet<String>> = BTreeMap::new();
    if let Some(routing) = routing {
        for route in routing.routes.values() {
            let urls = routes.entry(route.service.as_str()).or_default();
            for origin in std::iter::once(&route.origin).chain(route.aliases.values()) {
                urls.insert(format!("https://{}", host(origin)?));
            }
        }
    }
    Some(
        metadata
            .workloads
            .keys()
            .filter_map(|name| {
                let urls = routes.remove(name.as_str())?;
                Some((name.as_str(), Routes { urls }))
            })
            .collect(),
    )
}

pub(in crate::compose) fn runtime<'a>(
    instance: Option<&'a str>,
    compose_project: &'a str,
) -> impl Fn(&Plan, Option<&RoutingResolution>, &mut EnvMetadata) -> Option<()> + 'a {
    move |plan, routing, metadata| {
        let (branch, hosts) = match routing {
            Some(r) => (r.branch.as_deref(), resolved(r)?),
            None => (instance, generated(plan, instance)),
        };
        let doc = Identity {
            version: 1,
            branch,
            compose_project,
            hosts,
            services: services(metadata, routing)?,
        };
        let public = serde_json::to_string(&doc).ok()?;
        if public.len() > MAX_RUNTIME_METADATA_VALUE_BYTES {
            return None;
        }
        let mut shared = BTreeMap::from([
            (
                "HACK_BRANCH".to_owned(),
                branch.unwrap_or_default().to_owned(),
            ),
            (
                "HACK_COMPOSE_PROJECT".to_owned(),
                compose_project.to_owned(),
            ),
            ("HACK_DEV_HOST".to_owned(), doc.hosts.dev.clone()),
            (
                "HACK_DEV_URL".to_owned(),
                format!("https://{}", doc.hosts.dev),
            ),
            ("HACK_RUNTIME_METADATA".to_owned(), public),
        ]);
        if let Some(alias) = doc.hosts.alias {
            shared.insert("HACK_ALIAS_URL".into(), format!("https://{alias}"));
            shared.insert("HACK_ALIAS_HOST".into(), alias);
        }
        let mut result = BTreeMap::new();
        for name in metadata.workloads.keys() {
            let mut row = shared.clone();
            let list = if let Some(routes) = doc.services.get(name.as_str()) {
                row.insert("HACK_SERVICE_URL".into(), routes.urls.first()?.clone());
                serde_json::to_string(&routes.urls).ok()?
            } else {
                "[]".to_owned()
            };
            row.insert("HACK_SERVICE_URLS".into(), list);
            row.insert("HACK_SERVICE_NAME".into(), name.clone());
            result.insert(name.clone(), row);
        }
        metadata.runtime = Some(result);
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hack_config_compiler::local::{ResolveResult, resolve};
    use serde_json::{Value, json};
    #[test]
    fn compiler_routing_owns_the_branch_and_the_order_of_public_service_urls() {
        let project = json!({
            "schema_version":1,"name":"sample",
            "services":{"web":{"image":"example/web:1"},"jobs":{"image":"example/jobs:1"}},
            "routes":{"origin":"http://sample.test:80",
              "aliases":{"oauth":{"origin":"https://login.test"},"dev":{"domain":"hack.gy"}},
              "oauth_alias":"oauth",
              "http":{"site":{"service":"web","hostname":"project","port":3000}}}
        });
        let request = json!({"request_version":1,"project":project.to_string(),"branch":"feature"});
        let ResolveResult::Success {
            plan,
            routing_resolution: Some(routing),
            ..
        } = resolve(request.to_string().as_bytes(), &[])
        else {
            panic!("compiler must select the fixture")
        };
        let mut metadata:EnvMetadata=serde_json::from_value(json!({"metadata_version":1,"overlay":null,"overlay_exists":true,"workloads":{"web":{},"jobs":{}},"inactive_scopes":[]})).unwrap();
        runtime(Some("instance"), "project")(&plan, Some(&routing), &mut metadata).unwrap();
        let values = metadata.runtime.unwrap();
        let web = &values["web"];
        assert_eq!(web["HACK_DEV_HOST"], "sample.test");
        assert_eq!(web["HACK_BRANCH"], "feature");
        assert_eq!(web["HACK_ALIAS_HOST"], "login.test");
        assert_eq!(web["HACK_SERVICE_URL"], "https://sample.test");
        let urls = json!([
            "https://sample.test",
            "https://feature.sample.hack.gy",
            "https://login.test"
        ]);
        assert_eq!(web["HACK_SERVICE_URLS"], urls.to_string());
        assert_eq!(
            values["jobs"]["HACK_RUNTIME_METADATA"],
            web["HACK_RUNTIME_METADATA"]
        );
        let identity: Value = serde_json::from_str(&web["HACK_RUNTIME_METADATA"]).unwrap();
        assert_eq!(identity["services"], json!({"web":{"urls":urls}}));
        assert_eq!(values["jobs"]["HACK_SERVICE_URLS"], "[]");
        assert!(!values["jobs"].contains_key("HACK_SERVICE_URL"));
    }
}
